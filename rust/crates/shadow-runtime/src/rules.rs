//! The rules above a table, `#[db.unique(.number)]`, when an app runs.
//!
//! A rule is code of the table that gives a `TableRule`, a value that a library makes: its `plan`
//! says as JSON what to keep, and its `tables` which other tables that takes.

use crate::eval::{Defs, Error, Runtime, rt_error, rt_error_with};
use crate::value::{Value, plain_json};
use shadow_core::ast::Def;
use std::sync::Arc;

/// Refuse a table with a rule that this version can't keep, which a library newer than it may
/// give: an app must not run without one of its rules.
pub fn check_rules(defs: &Arc<dyn Defs>, table: &str) -> Result<(), Error> {
    let d = defs.get(table)?;
    let Def::Table(t) = &*d else { return Err(rt_error("runtime", "expected a table")) };
    if t.rules.is_empty() {
        return Ok(());
    }
    let rules = Runtime::pure(defs.clone()).rules(table, &d).map_err(|e| {
        let e = format!("the rules of the table {} could not be worked out: {}", t.name, e.message());
        rt_error_with("rules", e, &[("table", &t.name)])
    })?;
    match rules.first() {
        Some(rule) => Err(unknown(&t.name, rule)),
        None => Ok(()),
    }
}

fn unknown(table: &str, rule: &Value) -> Error {
    let plan = rule.field("plan").map(plain_json).unwrap_or_default();
    let name = plan["rule"].as_str().map_or_else(|| plan.to_string(), |r| format!("`{r}`"));
    let upgrade = "it may take a newer `shadow`, or an older version of the library that the rule comes from";
    rt_error_with("rules", format!("the table {table} has a rule that this `shadow` doesn't know, {name}: {upgrade}"), &[("table", table)])
}
