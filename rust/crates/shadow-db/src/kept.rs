//! What a table keeps for the way back.
//!
//! A row type can have less room than the one before it: a rollback sends every row through
//! `down`, which drops the fields the older version doesn't know. So whenever a table moves from
//! one row shape to another, the engine also converts each row back, and keeps every field that
//! doesn't come back as it was beside the table, in `_shadow_kept`:
//!
//!   {"title": ["Release notes", ""]}      what the field was, and what the migration gives instead
//!
//! When the table returns to that shape, a field that still is what the migration gives gets its
//! own value again. One that changed meanwhile keeps the change, and a row deleted meanwhile stays
//! deleted, with what was kept of it. A change without a way back (`down`) keeps nothing.
//!
//! Fields can depend on each other: if one version has a `name` and the next a `first` and a
//! `last`, a name changed after a rollback must not end up as the old `first` and a new `last`.
//! So a field is only given back if the row still reads the same in the shape it comes from.
//!
//! The shapes a table left form a tree: each one ([`Left`]) names the next shape on the way to the
//! one held now, and what is kept for it is what that next shape could not give back. So a table
//! three versions back returns through each of them, and code that still runs on another version
//! reads and writes rows whole, through the same steps.

use crate::columns::{Column, Layout, TypeEnv, from_json, to_json};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use shadow_core::ast::Type;
use shadow_core::nested;
use shadow_runtime::eval::Error;
use shadow_runtime::value::{Value, stringify, value_equals};
use std::sync::Arc;

/// A row shape a table left and can come back to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Left {
    pub shape: String,
    #[serde(rename = "type")]
    pub row_type: Type,
    /// The next shape on the way to the one the table is in now.
    pub toward: String,
    /// The migrations from there back to this shape, which say what the kept fields would be without them.
    pub back: Vec<String>,
    /// Its place among the table's shapes, by age ([`crate::engine::Held`]).
    #[serde(default)]
    pub nth: usize,
}

/// Fields to put into a row, each with its column.
pub type Fields<'a> = Vec<(&'a Column, Value)>;

/// What a row holds in one column: a field of it, or the whole row when it is not a record.
fn part<'a>(c: &Column, row: &'a Value) -> Option<&'a Value> {
    match (&c.field, row) {
        (None, v) => Some(v),
        (Some(f), Value::Rec(r)) => r.get(f),
        _ => None,
    }
}

pub fn set_part(c: &Column, row: &mut Value, v: Value) {
    match (&c.field, &mut *row) {
        (None, _) => *row = v,
        (Some(f), Value::Rec(r)) => {
            Arc::make_mut(r).insert(f.clone(), v);
        }
        _ => {}
    }
}

/// The type a column's values have, `Option` included.
fn whole_type(c: &Column) -> Type {
    if c.nullable { Type::Option { a: Box::new(c.ty.clone()) } } else { c.ty.clone() }
}

/// A column's value as JSON that reads back the same, so two of them can be compared: a database
/// may give the keys of a `Json` in another order, or 1.0 for 1.
fn plain(env: &TypeEnv, c: &Column, v: &Value) -> Result<Json, Error> {
    let j = to_json(env, &whole_type(c), v)?;
    Ok(nested::from_str(&stringify(&j)).unwrap_or(j))
}

/// The fields of `row` that `back`, the same row sent to the next shape and back, holds
/// otherwise. None when the way back gives the whole row.
pub fn lost(env: &TypeEnv, l: &Layout, row: &Value, back: &Value) -> Result<Option<String>, Error> {
    let mut out = Map::new();
    for c in &l.columns {
        let (Some(was), Some(is)) = (part(c, row), part(c, back)) else { continue };
        if value_equals(was, is) {
            continue;
        }
        let (was, is) = (plain(env, c, was)?, plain(env, c, is)?);
        if was != is {
            out.insert(c.name.clone(), Json::Array(vec![was, is]));
        }
    }
    Ok((!out.is_empty()).then(|| stringify(&Json::Object(out))))
}

/// What `kept` holds of a row, less what changed since: the fields that `came` (the row by the
/// migrations they were kept by) still has as those give them.
pub fn unchanged<'a>(env: &TypeEnv, l: &'a Layout, kept: &str, came: &Value) -> Result<Fields<'a>, Error> {
    let kept: Map<String, Json> = nested::from_str(kept).unwrap_or_default();
    let mut out = vec![];
    for c in &l.columns {
        let (Some(Json::Array(pair)), Some(now)) = (kept.get(&c.name), part(c, came)) else { continue };
        if let [was, back] = pair.as_slice()
            && plain(env, c, now)? == *back
        {
            out.push((c, from_json(env, &whole_type(c), was)?));
        }
    }
    Ok(out)
}

/// What code on another version left alone in a row it wrote: the fields of `held` that `new`
/// lost on the way, and that code didn't change from what it saw (`seen`).
pub fn untouched<'a>(l: &'a Layout, held: &Value, seen: &Value, new: &Value) -> Fields<'a> {
    let field = |c: &'a Column| {
        let (was, saw, now) = (part(c, held)?, part(c, seen)?, part(c, new)?);
        (value_equals(saw, now) && !value_equals(was, now)).then(|| (c, was.clone()))
    };
    l.columns.iter().filter_map(field).collect()
}

/// Whether each column of `row` holds what it does in `one` or in `other`.
pub fn either(env: &TypeEnv, l: &Layout, row: &Value, one: &Value, other: Option<&Value>) -> Result<bool, Error> {
    let same = |c: &Column, a: &Value, b: Option<&Value>| -> Result<bool, Error> {
        let Some(b) = b.and_then(|b| part(c, b)) else { return Ok(false) };
        Ok(value_equals(a, b) || plain(env, c, a)? == plain(env, c, b)?)
    };
    for c in &l.columns {
        let Some(v) = part(c, row) else { continue };
        if !same(c, v, Some(one))? && !same(c, v, other)? {
            return Ok(false);
        }
    }
    Ok(true)
}
