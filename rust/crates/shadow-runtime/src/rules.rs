//! The rules above a table, `#[db.unique(.number)]`, when an app runs.
//!
//! A rule is code of the table that gives a `TableRule`, a value that a library makes: its `plan`
//! says as JSON what to keep, and its `tables` which other tables that takes.
//!
//! ```text
//! { "rule": "unique", "paths": [["number"]] }           no two rows are alike in these fields
//! { "rule": "index", "paths": [["status"], ["due"]] }   rows are found by these without looking at every one
//! { "refused": "why" }                                  the library says that this can't be a rule
//! ```
//!
//! A path leads to a field as in a query ([`crate::plan`]). What a rule means is fixed here, the
//! same on every database and in a test:
//! - `unique`: rows are alike if a query finds them equal in every one of the fields. One with
//!   `None` in any of them is like no other. A write that makes two rows alike fails ([`BROKEN`]).
//!   None of them is labelled `@Secret`: whoever writes a guess would learn whether it is right.
//! - `index` changes no answer, only how long one takes. Tables in memory have no use for it.

use crate::cells::Cell;
use crate::eval::{Defs, Error, Runtime, rt_error, rt_error_with};
use crate::plan::{Col, HASHED, cell, column};
use crate::value::{Value, plain_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use shadow_core::ast::{Def, TableDef};
use std::sync::Arc;

/// The code of the error when a write breaks a rule of its table. Its details say which rule.
pub const BROKEN: &str = "brokenRule";

/// The most fields that a rule is on.
const MOST_FIELDS: usize = 8;

/// A rule that this version knows.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub is: Is,
    /// The fields it is on. Each is a column, or in one.
    pub cols: Vec<Col>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Is {
    Unique,
    Index,
}

impl Rule {
    /// The fields it is on, as code writes them: `number`, `address.city`.
    pub fn fields(&self) -> Vec<String> {
        let name = |c: &Col| match c {
            Col::Field { path, .. } => path.join("."),
            Col::Key => "key".into(),
        };
        self.cols.iter().map(name).collect()
    }

    /// What a row has in its fields. None if one of them is `None`.
    pub(crate) fn cells(&self, row: &Value) -> Option<Vec<Cell>> {
        self.cols.iter().map(|c| Some(cell(&Value::Unit, row, c)).filter(|c| *c != Cell::None)).collect()
    }

    /// A write to `table` broke this rule.
    pub fn broken(&self, table: &str) -> Error {
        broken("unique", table, self.fields())
    }
}

/// A write to `table` broke a rule on these fields. (None: one that the running code doesn't know.)
pub fn broken(rule: &str, table: &str, fields: Vec<String>) -> Error {
    let same = if fields.is_empty() { "like it".into() } else { format!("with the same {}", listed(&fields, "`")) };
    let mut e = rt_error(BROKEN, format!("the table {table} already has a row {same}"));
    e.detail.extend([("rule".into(), json!(rule)), ("table".into(), json!(table)), ("fields".into(), json!(fields))]);
    e
}

/// Which rule a write broke, as `Table.attempt` gives it to code. None for any other error.
pub fn refusal(e: &Error) -> Option<J> {
    (e.code == BROKEN).then(|| json!({ "rule": e.detail.get("rule"), "table": e.detail.get("table"), "fields": e.detail.get("fields") }))
}

/// The error that [`refusal`] gave this of.
pub(crate) fn refused(r: &J) -> Error {
    let text = |k: &str| r[k].as_str().unwrap_or_default();
    let fields = r["fields"].as_array().into_iter().flatten().filter_map(J::as_str).map(str::to_string).collect();
    broken(text("rule"), text("table"), fields)
}

/// What to tell whoever sent what a broken rule stopped: the fields, but not the table or what is
/// in it. None for any other error.
pub fn for_client(e: &Error) -> Option<String> {
    let refusal = refusal(e)?;
    let fields: Vec<&str> = refusal["fields"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
    // `city` says it better than `address.city`, if there is one city.
    let last: Vec<&str> = fields.iter().map(|f| f.rsplit('.').next().unwrap_or(f)).collect();
    let alike = last.iter().enumerate().any(|(i, f)| last[..i].contains(f));
    let fields: Vec<String> = if alike { fields } else { last }.into_iter().map(str::to_string).collect();
    Some(if fields.is_empty() { "there is already one like it".into() } else { format!("there is already one with the same {}", listed(&fields, "")) })
}

/// `number`, `customer and number`, `a, b and c`, each in these quotes.
pub fn listed(names: &[String], quote: &str) -> String {
    let names: Vec<String> = names.iter().map(|n| format!("{quote}{n}{quote}")).collect();
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, before)) => format!("{} and {last}", before.join(", ")),
        None => String::new(),
    }
}

/// The rules of a table. Fails for one that this version can't keep, which a library newer than it
/// may give: an app must not run without one of its rules.
pub fn rules_of(defs: &Arc<dyn Defs>, table: &str) -> Result<Vec<Rule>, Error> {
    let d = defs.get(table)?;
    let Def::Table(t) = &*d else { return Err(rt_error("runtime", "expected a table")) };
    if t.rules.is_empty() {
        return Ok(vec![]);
    }
    let bad = |e: String| rt_error_with("rules", e, &[("table", &t.name)]);
    let rules =
        Runtime::pure(defs.clone()).rules(table, &d).map_err(|e| bad(format!("the rules of the table {} could not be worked out: {}", t.name, e.message())))?;
    rules
        .iter()
        .map(|rule| {
            let plan = rule.field("plan").map(plain_json).unwrap_or_default();
            read(&plan, defs.as_ref(), t).map_err(|e| if e.code == "rules" { bad(format!("the table {} has a rule that {}", t.name, e.message())) } else { e })
        })
        .collect()
}

fn read(plan: &J, defs: &dyn Defs, t: &TableDef) -> Result<Rule, Error> {
    let error = |e: String| rt_error("rules", e);
    let bad = |e: String| Err(error(e));
    if let Some(why) = plan["refused"].as_str() {
        return bad(format!("can't be kept: {why}"));
    }
    let unknown = |what: String| {
        bad(format!("this `shadow` doesn't know, {what}: it may take a newer `shadow`, or an older version of the library that the rule comes from"))
    };
    let name = plan["rule"].as_str();
    let is = match name {
        Some("unique") => Is::Unique,
        Some("index") => Is::Index,
        _ => return unknown(name.map_or_else(|| plan.to_string(), |r| format!("`{r}`"))),
    };
    let known = ["rule", "paths", "refused"];
    if let Some((part, _)) = plan.as_object().into_iter().flatten().find(|(k, v)| !v.is_null() && !known.contains(&k.as_str())) {
        return unknown(format!("`{}` with `{part}`", name.unwrap_or_default()));
    }
    let paths = plan["paths"].as_array().map_or(&[][..], Vec::as_slice);
    if paths.is_empty() || paths.len() > MOST_FIELDS {
        return bad(format!("can't be kept: `{}` is on 1 to {MOST_FIELDS} fields, not {}", name.unwrap_or_default(), paths.len()));
    }
    let col = |p: &J| {
        let found = column(p, defs, t).map_err(|e| if e.code == "query" { error(format!("can't be kept: {}", e.message())) } else { e })?;
        match found.col {
            Col::Key => Err(error("can't be kept: the key is one of its own".into())),
            Col::Field { path, .. } if found.secret && is == Is::Unique => {
                let path = path.join(".");
                Err(error(format!(
                    "can't be kept: `.{path}` holds `@Secret` data, and a write that fails would say that another row has the same: put it on {HASHED}"
                )))
            }
            col => Ok(col),
        }
    };
    Ok(Rule { is, cols: paths.iter().map(col).collect::<Result<_, _>>()? })
}
