//! What a column of a database holds for a value ([`ColumnType`]), which is what a query compares.
//! Tables in memory go by it too, so a test answers as a database does.
//!
//! The types of std have the forms that `Encode` writes in Shadowlang, written here again: a
//! database is read a row at a time, and a query answers thousands. `shadow-libs/tests/it/columns.rs`
//! checks that the two agree.

use crate::value::{Fields, Value};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::Value as J;
use shadow_lang::column::{ColumnType, Shell, StdType};
use shadow_lang::stdtext::{Day, instant_ms, instant_text};
use std::sync::Arc;

pub use shadow_lang::stdtext::Dec;

/// A value of a column. Those of one column are in the order of this type: None first, then by
/// value, and text by code point. A constructor is its name, which says nothing of its order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cell {
    None,
    Int(i64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
    Dec(Dec),
}

/// What an opaque value has inside its shell.
pub fn inside<'a>(shell: &Shell, v: &'a Value) -> Option<&'a Value> {
    match (shell, v) {
        (Shell::Field(f), Value::Rec(r)) => r.get(f),
        (Shell::Constructor(n), Value::Ctor(c)) if c.c == *n => c.a.first(),
        _ => None,
    }
}

/// The opaque value around this one.
pub fn around(shell: &Shell, v: Value) -> Value {
    match shell {
        Shell::Field(f) => rec([(&**f, v)]),
        Shell::Constructor(n) => Value::ctor(n, vec![v]),
    }
}

impl Cell {
    /// What a column of type `t` holds for `v`. None if `v` isn't a value of that type.
    pub fn of(t: &ColumnType, v: &Value) -> Option<Cell> {
        Some(match (t, v) {
            (ColumnType::Int, Value::Int(n)) => Cell::Int(*n),
            (ColumnType::Text, Value::Text(s)) => Cell::Text(s.to_string()),
            (ColumnType::Bool, Value::Bool(b)) => Cell::Bool(*b),
            (ColumnType::Bytes, Value::Bytes(b)) => Cell::Bytes(b.to_vec()),
            (ColumnType::Name(all), Value::Ctor(c)) if all.iter().any(|n| **n == *c.c) => Cell::Text(c.c.to_string()),
            (ColumnType::Around(shell, t), v) => Cell::of(t, inside(shell, v)?)?,
            (ColumnType::Std(s), Value::Rec(_)) => std_cell(*s, v)?,
            _ => return None,
        })
    }

    /// The value that a column of type `t` holds this for.
    pub fn value(self, t: &ColumnType) -> Option<Value> {
        Some(match (t, self) {
            (ColumnType::Int, Cell::Int(n)) => Value::Int(n),
            (ColumnType::Text, Cell::Text(s)) => Value::text(s),
            (ColumnType::Bool, Cell::Bool(b)) => Value::Bool(b),
            (ColumnType::Bytes, Cell::Bytes(b)) => Value::Bytes(Arc::new(b)),
            (ColumnType::Name(all), Cell::Text(s)) => Value::ctor(all.iter().find(|n| **n == s)?, vec![]),
            (ColumnType::Around(shell, t), c) => around(shell, c.value(t)?),
            (ColumnType::Std(s), c) => std_value(*s, c)?,
            _ => return None,
        })
    }

    /// The same as JSON: in a query's plan, and in the JSON that a table keeps of a value around it.
    pub fn json(&self) -> J {
        match self {
            Cell::None => J::Null,
            Cell::Int(n) => J::from(*n),
            Cell::Bool(b) => J::Bool(*b),
            Cell::Text(s) => J::String(s.clone()),
            Cell::Bytes(b) => J::String(STANDARD.encode(b)),
            Cell::Dec(d) => J::String(d.to_string()),
        }
    }

    /// What [`Self::json`] wrote for a column of type `t`.
    pub fn read(t: &ColumnType, j: &J) -> Option<Cell> {
        let c = match (t.inner(), j) {
            (ColumnType::Int | ColumnType::Std(StdType::Duration), J::Number(n)) => Cell::Int(n.as_i64()?),
            (ColumnType::Bool, J::Bool(b)) => Cell::Bool(*b),
            (ColumnType::Bytes, J::String(s)) => Cell::Bytes(STANDARD.decode(s).ok()?),
            (ColumnType::Std(StdType::Dec), J::String(s)) => Cell::Dec(s.parse().ok()?),
            (ColumnType::Text | ColumnType::Name(_) | ColumnType::Std(_), J::String(s)) => Cell::Text(s.clone()),
            _ => return None,
        };
        // Not every text is a date, or the name of a constructor.
        let plain = matches!(t.inner(), ColumnType::Text | ColumnType::Int | ColumnType::Bool | ColumnType::Bytes);
        (plain || c.clone().value(t.inner()).is_some()).then_some(c)
    }
}

fn rec<const N: usize>(fields: [(&str, Value); N]) -> Value {
    let mut out = Fields::new();
    for (name, v) in fields {
        out.insert(name.into(), v);
    }
    Value::rec(out)
}

fn std_cell(t: StdType, v: &Value) -> Option<Cell> {
    let int = |f: &str| if let Some(Value::Int(n)) = v.field(f) { Some(*n) } else { None };
    let text = |f: &str| v.field(f)?.as_str();
    let bytes = |f: &str| if let Some(Value::Bytes(b)) = v.field(f) { Some(b.clone()) } else { None };
    Some(match t {
        StdType::Date => Cell::Text(Day { year: int("year")?, month: int("month")?, day: int("day")? }.text()?),
        StdType::Instant => Cell::Text(instant_text(int("ms")?)),
        StdType::Duration => Cell::Int(int("ms")?),
        StdType::Dec => Cell::Dec(Dec::new(int("units")?, int("places")?)?),
        StdType::Digest => Cell::Text(tagged(text("alg")?, &hex::encode(&*bytes("bytes")?))?),
        StdType::PublicKey => Cell::Text(tagged(text("scheme")?, &URL_SAFE_NO_PAD.encode(&*bytes("key")?))?),
    })
}

fn std_value(t: StdType, c: Cell) -> Option<Value> {
    let bytes = |b: Vec<u8>| Value::Bytes(Arc::new(b));
    let v = match (t, &c) {
        (StdType::Date, Cell::Text(s)) => {
            let d = Day::read(s)?;
            rec([("day", Value::Int(d.day)), ("month", Value::Int(d.month)), ("year", Value::Int(d.year))])
        }
        (StdType::Instant, Cell::Text(s)) => rec([("ms", Value::Int(instant_ms(s)?))]),
        (StdType::Duration, Cell::Int(ms)) => rec([("ms", Value::Int(*ms))]),
        (StdType::Dec, Cell::Dec(d)) => {
            let (units, places) = d.units_and_places();
            rec([("places", Value::Int(places)), ("units", Value::Int(units))])
        }
        (StdType::Digest, Cell::Text(s)) => {
            let (alg, x) = s.split_once(':')?;
            rec([("alg", Value::text(alg)), ("bytes", bytes(hex::decode(x).ok()?))])
        }
        (StdType::PublicKey, Cell::Text(s)) => {
            let (scheme, x) = s.split_once(':')?;
            rec([("key", bytes(URL_SAFE_NO_PAD.decode(x).ok()?)), ("scheme", Value::text(scheme))])
        }
        _ => return None,
    };
    // Each has one form only, or two texts would be one value that a query calls two.
    (std_cell(t, &v)? == c).then_some(v)
}

/// `sha256:<hex>`
fn tagged(name: &str, rest: &str) -> Option<String> {
    (!name.contains(':')).then(|| format!("{name}:{rest}"))
}
