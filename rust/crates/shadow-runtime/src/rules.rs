//! The rules above a table, `#[db.unique(.number)]`, when an app runs.
//!
//! A rule is code of the table that gives a `TableRule`, a value that a library makes: its `plan`
//! says as JSON what to keep, and its `tables` which other tables that takes.
//!
//! ```text
//! { "rule": "unique", "paths": [["number"]] }           no two rows are alike in these fields
//! { "rule": "index", "paths": [["status"], ["due"]] }   rows are found by these without looking at every one
//! { "rule": "references", "paths": [["customer"]] }     the field has the key of a row in the table of the rule
//! { "refused": "why" }                                  the library says that this can't be a rule
//! ```
//!
//! A path leads to a field as in a query ([`crate::plan`]). What a rule means is fixed here, the
//! same on every database and in a test:
//! - `unique`: rows are alike if a query finds them equal in every one of the fields. One with
//!   `None` in any of them is like no other. A write that makes two rows alike fails ([`BROKEN`]).
//!   None of them is labelled `@Secret`: whoever writes a guess would learn whether it is right.
//! - `index` changes no answer, only how long one takes. Tables in memory have no use for it.
//! - `references`: a write fails if the field has a key that the other table doesn't have. `None` is
//!   no key. A delete of a row fails while others have its key, unless `onDelete` says what happens
//!   to them: `cascade` deletes them as well, `clear` makes the field `None` ([`follow`]). The field
//!   isn't labelled `@Secret` either: a delete that fails says that a row has the key.

use crate::cells::Cell;
use crate::eval::{Defs, Error, Runtime, rt_error, rt_error_with};
use crate::plan::{Col, HASHED, cell, column};
use crate::value::{Value, plain_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use shadow_core::ast::{Def, TableDef};
use shadow_lang::column::ColumnType;
use std::sync::Arc;

/// The code of the error when a write breaks a rule of its table. Its details say which rule.
pub const BROKEN: &str = "brokenRule";

/// What its details call a reference that keeps a row from being deleted. (Any other broken rule is
/// called by its name.)
const IN_USE: &str = "inUse";

/// The most fields that a rule is on.
const MOST_FIELDS: usize = 8;

/// A rule that this version knows.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub is: Is,
    /// The fields it is on. Each is a column, or in one.
    pub cols: Vec<Col>,
    /// Of a reference. It is on one field, a column that holds a number or a text.
    pub to: Option<To>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Is {
    Unique,
    Index,
    References,
}

impl Is {
    pub fn name(self) -> &'static str {
        match self {
            Is::Unique => "unique",
            Is::Index => "index",
            Is::References => "references",
        }
    }
}

/// What a reference leads to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct To {
    /// The table that has the keys, by the name it was made with.
    pub table: String,
    #[serde(default, skip_serializing_if = "OnDelete::is_refuse")]
    pub on_delete: OnDelete,
}

/// What the delete of a row does to those that refer to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnDelete {
    /// They keep it from being deleted.
    #[default]
    Refuse,
    /// They are deleted as well.
    Cascade,
    /// Their field becomes `None`.
    Clear,
}

impl OnDelete {
    fn is_refuse(&self) -> bool {
        *self == OnDelete::Refuse
    }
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
        broken(self.is.name(), table, self.fields())
    }
}

/// A write to `table` broke a rule on these fields. (None: one that the running code doesn't know.)
pub fn broken(rule: &str, table: &str, fields: Vec<String>) -> Error {
    let on = listed(&fields, "`");
    let says = match (rule, fields.is_empty()) {
        ("references", true) => format!("the table {table} can't take a row that refers to one that doesn't exist"),
        ("references", false) => format!("the table {table} can't take a row whose {on} doesn't exist"),
        (IN_USE, true) => format!("the row can't be deleted: a row in the table {table} refers to it"),
        (IN_USE, false) => format!("the row can't be deleted: it is the {on} of a row in the table {table}"),
        (_, true) => format!("the table {table} already has a row like it"),
        (_, false) => format!("the table {table} already has a row with the same {on}"),
    };
    let mut e = rt_error(BROKEN, says);
    e.detail.extend([("rule".into(), json!(rule)), ("table".into(), json!(table)), ("fields".into(), json!(fields))]);
    e
}

/// A row can't be deleted, because one in `table` has its key in these fields.
pub fn in_use(table: &str, fields: Vec<String>) -> Error {
    broken(IN_USE, table, fields)
}

/// Tables that have references to each other, for [`follow`].
pub trait Referring {
    type Reference;
    /// The references to this table, each with what a delete does.
    fn to(&mut self, table: &str) -> Result<Vec<(OnDelete, Self::Reference)>, Error>;
    /// Delete the rows that have one of these keys. Gives the rows for which that matters to others.
    fn delete(&mut self, by: &Self::Reference, keys: &[Cell]) -> Result<Gone, Error>;
    /// Make the field `None` in the rows that have one of these keys.
    fn clear(&mut self, by: &Self::Reference, keys: &[Cell]) -> Result<(), Error>;
    /// Fails if a row still has one of these keys.
    fn check(&mut self, by: &Self::Reference, keys: &[Cell]) -> Result<(), Error>;
}

/// Rows that were deleted: their table, and their keys.
pub type Gone = (String, Vec<Cell>);

/// Rows are deleted: what the references to them do, and those to rows that go with them. A row that
/// is in the way counts only if it is still there after all that, so it makes no difference which
/// reference comes first.
pub fn follow<T: Referring>(tables: &mut T, gone: Gone) -> Result<(), Error> {
    let (mut todo, mut clear, mut check) = (vec![gone], vec![], vec![]);
    while let Some((table, keys)) = todo.pop() {
        if keys.is_empty() {
            continue;
        }
        let keys: Arc<[Cell]> = keys.into();
        for (on_delete, by) in tables.to(&table)? {
            match on_delete {
                OnDelete::Cascade => todo.push(tables.delete(&by, &keys)?),
                OnDelete::Clear => clear.push((by, keys.clone())),
                OnDelete::Refuse => check.push((by, keys.clone())),
            }
        }
    }
    clear.iter().try_for_each(|(by, keys)| tables.clear(by, keys))?;
    check.iter().try_for_each(|(by, keys)| tables.check(by, keys))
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
    let on = listed(&fields, "");
    Some(match (refusal["rule"].as_str(), fields.is_empty()) {
        (Some("references"), true) => "it refers to something that doesn't exist".into(),
        (Some("references"), false) => format!("there is no such {on}"),
        (Some(IN_USE), _) => "it is still in use".into(),
        (_, true) => "there is already one like it".into(),
        (_, false) => format!("there is already one with the same {on}"),
    })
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
            // A reference to a table has the name that it was made with.
            let tables = rule.field("tables").and_then(Value::as_list).unwrap_or_default();
            let tables: Vec<&str> = tables.iter().filter_map(|t| if let Value::Fn(f) = t { Some(&*f.h) } else { None }).collect();
            let read = read(&plan, &tables, defs.as_ref(), t);
            read.map_err(|e| if e.code == "rules" { bad(format!("the table {} has a rule that {}", t.name, e.message())) } else { e })
        })
        .collect()
}

fn read(plan: &J, tables: &[&str], defs: &dyn Defs, t: &TableDef) -> Result<Rule, Error> {
    let error = |e: String| rt_error("rules", e);
    let bad = |e: String| Err(error(e));
    if let Some(why) = plan["refused"].as_str() {
        return bad(format!("can't be kept: {why}"));
    }
    let unknown = |what: String| {
        error(format!("this `shadow` doesn't know, {what}: it may take a newer `shadow`, or an older version of the library that the rule comes from"))
    };
    let name = plan["rule"].as_str();
    let is = match name {
        Some("unique") => Is::Unique,
        Some("index") => Is::Index,
        Some("references") => Is::References,
        _ => return Err(unknown(name.map_or_else(|| plan.to_string(), |r| format!("`{r}`")))),
    };
    let name = is.name();
    let known = |part: &str| ["rule", "paths", "refused"].contains(&part) || is == Is::References && part == "onDelete";
    if let Some((part, _)) = plan.as_object().into_iter().flatten().find(|(k, v)| !v.is_null() && !known(k)) {
        return Err(unknown(format!("`{name}` with `{part}`")));
    }
    let to = match (is, tables) {
        (Is::References, [table]) => {
            let on_delete = match &plan["onDelete"] {
                J::Null => OnDelete::Refuse,
                does => OnDelete::deserialize(does).map_err(|_| unknown(format!("`{name}` with `onDelete` {does}")))?,
            };
            Some(To { table: table.to_string(), on_delete })
        }
        (Is::References, _) => return bad(format!("can't be kept: `{name}` leads to one table, not {}", tables.len())),
        (_, []) => None,
        _ => return Err(unknown(format!("`{name}` with other tables"))),
    };
    let paths = plan["paths"].as_array().map_or(&[][..], Vec::as_slice);
    let most = if to.is_some() { 1 } else { MOST_FIELDS };
    if paths.is_empty() || paths.len() > most {
        let fields = if most == 1 { "one field".into() } else { format!("1 to {most} fields") };
        return bad(format!("can't be kept: `{name}` is on {fields}, not {}", paths.len()));
    }
    let col = |p: &J| {
        let found = column(p, defs, t).map_err(|e| if e.code == "query" { error(format!("can't be kept: {}", e.message())) } else { e })?;
        match found.col {
            Col::Key => Err(error("can't be kept: the key is one of its own".into())),
            Col::Field { path, .. } if found.secret && is != Is::Index => {
                let why = match is {
                    Is::References => "a delete that fails would say that a row has it: refer to a key that is no secret".into(),
                    _ => format!("a write that fails would say that another row has the same: put it on {HASHED}"),
                };
                Err(error(format!("can't be kept: `.{}` holds `@Secret` data, and {why}", path.join("."))))
            }
            col => Ok(col),
        }
    };
    let cols = paths.iter().map(col).collect::<Result<Vec<_>, _>>()?;
    if let (Some(to), [Col::Field { path, of, .. }]) = (&to, cols.as_slice()) {
        let field = path.join(".");
        if path.len() > 1 {
            return bad(format!("can't be kept: `.{field}` is a part of another field, and `{name}` is on one of the row's own"));
        }
        if !matches!(of.is.inner(), ColumnType::Int | ColumnType::Text) {
            return bad(format!("can't be kept: `.{field}` can't be the key of a table: that is an Int or a Text"));
        }
        if to.on_delete == OnDelete::Clear && !of.nullable {
            return bad(format!("can't be kept: `.{field}` can't be cleared, because it is never `None`"));
        }
    }
    Ok(Rule { is, cols, to })
}
