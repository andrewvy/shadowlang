//! Query plans: what `Table.query` takes. A plan is plain JSON that a library
//! (`shadowlang/db`) builds from typed code; it names fields and holds values,
//! never SQL. The runtime checks every plan against the table's row type before
//! anything runs it, so a hand-made or stale plan can't reach a database with
//! nonsense. This module is that check, and the reference answer: the evaluator
//! store-backed tables use, and SQL drivers must agree with (the conformance suite).
//!
//! ```text
//! { "cond":   Cond,                            optional: every row
//!   "order":  [{ "path": ["due"], "desc": true }],   the key is always added last, ascending
//!   "after":  { "values": [..], "key": k },    keyset paging: rows after this position in the order
//!   "limit":  50, "offset": 0 }                optional
//! Cond = { "op": "eq" | "ne" | "lt" | "le" | "gt" | "ge", "path": [f], "value": v }
//!      | { "op": "in", "path": [f], "values": [v, ..] }
//!      | { "op": "contains" | "startsWith", "path": [f], "value": "text" }
//!      | { "op": "and" | "or", "args": [Cond, ..] } | { "op": "not", "args": [Cond] } | { "op": "all" }
//! ```
//!
//! A condition may carry other members (`value`, `values`, `args`) that its op doesn't read:
//! the library writes every condition as one record type.
//! ```text
//! ```
//!
//! The meaning is fixed here, the same on every database:
//! - Values are as `Json.from` writes them: Int, Text and Bool as themselves, `None` as null,
//!   `Some(x)` as x, Bytes as base64 text.
//! - Comparisons follow the type's order: `None` comes before every `Some`, `false` before `true`.
//!   Text is ordered by Unicode code point (UTF-8 byte order), which every database can do.
//! - `contains` and `startsWith` are case-sensitive and take the value literally (no wildcards).
//! - Every condition is true or false, never unknown: `not` of a comparison with `None` is defined.

use crate::eval::{Error, rt_error};
use serde_json::Value as J;
use std::cmp::Ordering;

/// At most this many values in one plan, `isIn` lists included.
pub const MAX_PARAMS: usize = 1000;
/// The largest limit a plan may ask for.
pub const MAX_LIMIT: i64 = 10_000;
/// How deep conditions may nest.
const MAX_DEPTH: usize = 32;

/// How a field's values are kept, for the check: a field a plan may name has one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Text,
    Bool,
    Bytes,
    /// Anything else (records, lists, variants, Json): not queryable yet.
    Other,
}

/// A field as the check sees it: its kind, and whether it is an Option (None allowed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldKind {
    pub kind: Kind,
    pub nullable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextOp {
    Contains,
    StartsWith,
}

/// Which column a condition reads: a record field, or the table key.
#[derive(Clone, Debug, PartialEq)]
pub enum Col {
    Field(String),
    Key,
}

/// A checked condition.
#[derive(Clone, Debug, PartialEq)]
pub enum Cond {
    All,
    Cmp(Col, CmpOp, J),
    In(Col, Vec<J>),
    Text(Col, TextOp, String),
    And(Vec<Cond>),
    Or(Vec<Cond>),
    Not(Box<Cond>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderBy {
    pub col: Col,
    pub desc: bool,
}

/// A checked plan. `order` ends with the key, so the order is total.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub cond: Cond,
    pub order: Vec<OrderBy>,
    pub limit: Option<i64>,
    pub offset: i64,
}

fn bad(msg: impl Into<String>) -> Error {
    rt_error("query", format!("query plan refused: {}", msg.into()))
}

struct Checker<'a> {
    field: &'a dyn Fn(&str) -> Option<FieldKind>,
    key: Kind,
    params: usize,
}

impl Checker<'_> {
    fn col(&self, x: &J) -> Result<(Col, FieldKind), Error> {
        let Some(path) = x.as_array() else { return Err(bad("a path is a list of field names")) };
        let names: Vec<&str> = path.iter().filter_map(|p| p.as_str()).collect();
        if names.len() != path.len() || names.is_empty() {
            return Err(bad("a path is a list of field names"));
        }
        if names == ["$key"] {
            return Ok((Col::Key, FieldKind { kind: self.key, nullable: false }));
        }
        if names.len() > 1 {
            return Err(bad(format!("`.{}` reaches inside a field; queries read top-level fields only for now", names.join("."))));
        }
        match (self.field)(names[0]) {
            Some(fk) if fk.kind != Kind::Other => Ok((Col::Field(names[0].to_string()), fk)),
            Some(_) => {
                Err(bad(format!("`.{}` is not an Int, Text, Bool or Bytes field (or an Option of one), so it can't be compared in a query yet", names[0])))
            }
            None => Err(bad(format!("the table's rows have no field `{}`", names[0]))),
        }
    }

    fn value(&mut self, v: &J, fk: FieldKind, path: &str) -> Result<J, Error> {
        self.params += 1;
        if self.params > MAX_PARAMS {
            return Err(bad(format!("more than {MAX_PARAMS} values in one query")));
        }
        let ok = match (v, fk.kind) {
            (J::Null, _) => fk.nullable,
            (J::Number(n), Kind::Int) => n.as_i64().is_some(),
            (J::String(_), Kind::Text) => true,
            (J::Bool(_), Kind::Bool) => true,
            (J::String(s), Kind::Bytes) => crate::value::from_json(&serde_json::json!({"$": "bytes", "b": s})).is_ok(),
            _ => false,
        };
        if !ok {
            return Err(bad(format!("{} is not a value of the field `{path}`", crate::value::stringify(v))));
        }
        Ok(v.clone())
    }

    fn cond(&mut self, x: &J, depth: usize) -> Result<Cond, Error> {
        if depth > MAX_DEPTH {
            return Err(bad(format!("conditions nest more than {MAX_DEPTH} deep")));
        }
        let op = x.get("op").and_then(|o| o.as_str()).ok_or_else(|| bad("a condition has an `op`"))?;
        let cmp = match op {
            "eq" => Some(CmpOp::Eq),
            "ne" => Some(CmpOp::Ne),
            "lt" => Some(CmpOp::Lt),
            "le" => Some(CmpOp::Le),
            "gt" => Some(CmpOp::Gt),
            "ge" => Some(CmpOp::Ge),
            _ => None,
        };
        let path_text =
            |x: &J| x.get("path").and_then(|p| p.as_array()).map(|p| p.iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join(".")).unwrap_or_default();
        if let Some(c) = cmp {
            let (col, fk) = self.col(x.get("path").unwrap_or(&J::Null))?;
            if fk.kind == Kind::Bytes && !matches!(c, CmpOp::Eq | CmpOp::Ne) {
                return Err(bad(format!("Bytes have no order: `.{}` can only be compared for equality", path_text(x))));
            }
            let v = self.value(x.get("value").unwrap_or(&J::Null), fk, &path_text(x))?;
            return Ok(Cond::Cmp(col, c, v));
        }
        Ok(match op {
            "all" => Cond::All,
            "in" => {
                let (col, fk) = self.col(x.get("path").unwrap_or(&J::Null))?;
                let vs = x.get("values").and_then(|v| v.as_array()).ok_or_else(|| bad("`in` takes a list of values"))?;
                let p = path_text(x);
                Cond::In(col, vs.iter().map(|v| self.value(v, fk, &p)).collect::<Result<_, _>>()?)
            }
            "contains" | "startsWith" => {
                let (col, fk) = self.col(x.get("path").unwrap_or(&J::Null))?;
                if fk.kind != Kind::Text || fk.nullable {
                    return Err(bad(format!("`{op}` reads a Text field, and `.{}` is not one", path_text(x))));
                }
                self.params += 1;
                let Some(v) = x.get("value").and_then(|v| v.as_str()) else { return Err(bad(format!("`{op}` takes text"))) };
                Cond::Text(col, if op == "contains" { TextOp::Contains } else { TextOp::StartsWith }, v.to_string())
            }
            "and" | "or" => {
                let args = x.get("args").and_then(|a| a.as_array()).ok_or_else(|| bad(format!("`{op}` takes a list of conditions")))?;
                let cs = args.iter().map(|a| self.cond(a, depth + 1)).collect::<Result<Vec<_>, _>>()?;
                if op == "and" { Cond::And(cs) } else { Cond::Or(cs) }
            }
            "not" => {
                let arg = x.get("args").and_then(|a| a.as_array()).filter(|a| a.len() == 1).map(|a| &a[0]).ok_or_else(|| bad("`not` takes one condition"))?;
                Cond::Not(Box::new(self.cond(arg, depth + 1)?))
            }
            other => return Err(bad(format!("unknown condition `{other}`"))),
        })
    }
}

/// Check a plan against a table's fields (`field` answers each field's kind, or None when the
/// row has no such field) and key kind. The answer is safe to run: every name exists, every
/// value fits its field, and the limits hold.
pub fn check(plan: &J, field: &dyn Fn(&str) -> Option<FieldKind>, key: Kind) -> Result<Plan, Error> {
    let Some(o) = plan.as_object() else { return Err(bad("a plan is an object")) };
    for k in o.keys() {
        if !matches!(k.as_str(), "cond" | "order" | "after" | "limit" | "offset") {
            return Err(bad(format!("unknown part `{k}`")));
        }
    }
    let mut c = Checker { field, key, params: 0 };
    let mut cond = match o.get("cond") {
        None | Some(J::Null) => Cond::All,
        Some(w) => c.cond(w, 0)?,
    };
    let mut order = vec![];
    let mut kinds = vec![];
    for x in o.get("order").and_then(|x| x.as_array()).map(|v| v.as_slice()).unwrap_or_default() {
        let (col, fk) = c.col(x.get("path").unwrap_or(&J::Null))?;
        if fk.kind == Kind::Bytes {
            return Err(bad("Bytes have no order, so a query can't sort by them"));
        }
        order.push(OrderBy { col, desc: x.get("desc").and_then(|d| d.as_bool()).unwrap_or(false) });
        kinds.push(fk);
    }
    if order.len() > 8 {
        return Err(bad("at most 8 sort fields"));
    }
    order.push(OrderBy { col: Col::Key, desc: false });
    kinds.push(FieldKind { kind: key, nullable: false });
    if let Some(a) = o.get("after").filter(|a| !a.is_null()) {
        let vals = a.get("values").and_then(|v| v.as_array()).ok_or_else(|| bad("`after` has the values of the last row's sort fields"))?;
        if vals.len() + 1 != order.len() {
            return Err(bad("`after` must have one value per sort field"));
        }
        let mut pos = vec![];
        for (i, v) in vals.iter().enumerate() {
            pos.push(c.value(v, kinds[i], "a sort field")?);
        }
        pos.push(c.value(a.get("key").unwrap_or(&J::Null), kinds[kinds.len() - 1], "the key")?);
        let after = after_cond(&order, &pos);
        cond = match cond {
            Cond::All => after,
            Cond::And(mut cs) => {
                cs.push(after);
                Cond::And(cs)
            }
            other => Cond::And(vec![other, after]),
        };
    }
    let int = |k: &str| -> Result<Option<i64>, Error> {
        match o.get(k) {
            None | Some(J::Null) => Ok(None),
            Some(v) => v.as_i64().filter(|n| *n >= 0).map(Some).ok_or_else(|| bad(format!("`{k}` is a whole number, 0 or more"))),
        }
    };
    let limit = int("limit")?;
    if limit.is_some_and(|l| l > MAX_LIMIT) {
        return Err(bad(format!("a limit is at most {MAX_LIMIT}")));
    }
    Ok(Plan { cond: without_nul(cond), order, limit, offset: int("offset")?.unwrap_or(0) })
}

/// The condition without the texts that have a NUL character in them. No row has one (see
/// [crate::tables::check_texts]), and Postgres takes none, not even to compare with. NUL comes
/// before every other character, so against a row's text such a value is just after the part of it
/// before the NUL.
fn without_nul(c: Cond) -> Cond {
    let before = |v: &J| v.as_str().and_then(|s| s.split_once('\0')).map(|(b, _)| J::from(b));
    match c {
        Cond::Cmp(col, op, v) => match (before(&v), op) {
            (None, _) => Cond::Cmp(col, op, v),
            (Some(_), CmpOp::Eq) => Cond::Or(vec![]),
            (Some(_), CmpOp::Ne) => Cond::All,
            (Some(b), CmpOp::Lt | CmpOp::Le) => Cond::Cmp(col, CmpOp::Le, b),
            (Some(b), CmpOp::Gt | CmpOp::Ge) => Cond::Cmp(col, CmpOp::Gt, b),
        },
        Cond::In(col, vs) => Cond::In(col, vs.into_iter().filter(|v| before(v).is_none()).collect()),
        Cond::Text(_, _, t) if t.contains('\0') => Cond::Or(vec![]),
        Cond::And(cs) => Cond::And(cs.into_iter().map(without_nul).collect()),
        Cond::Or(cs) => Cond::Or(cs.into_iter().map(without_nul).collect()),
        Cond::Not(c) => Cond::Not(Box::new(without_nul(*c))),
        c => c,
    }
}

/// Rows strictly after `pos` in the order: (a, b, key) after (va, vb, vk), each field in its direction.
fn after_cond(order: &[OrderBy], pos: &[J]) -> Cond {
    let mut ors = vec![];
    for i in 0..order.len() {
        let mut ands: Vec<Cond> = (0..i).map(|j| Cond::Cmp(order[j].col.clone(), CmpOp::Eq, pos[j].clone())).collect();
        ands.push(Cond::Cmp(order[i].col.clone(), if order[i].desc { CmpOp::Lt } else { CmpOp::Gt }, pos[i].clone()));
        ors.push(if ands.len() == 1 { ands.pop().unwrap() } else { Cond::And(ands) });
    }
    if ors.len() == 1 { ors.pop().unwrap() } else { Cond::Or(ors) }
}

/// Two values of one field, in the field's order: None first, then by value.
pub fn compare(a: &J, b: &J) -> Ordering {
    match (a, b) {
        (J::Null, J::Null) => Ordering::Equal,
        (J::Null, _) => Ordering::Less,
        (_, J::Null) => Ordering::Greater,
        (J::Number(x), J::Number(y)) => x.as_i64().cmp(&y.as_i64()),
        (J::String(x), J::String(y)) => x.as_bytes().cmp(y.as_bytes()),
        (J::Bool(x), J::Bool(y)) => x.cmp(y),
        _ => Ordering::Equal,
    }
}

/// Run a checked plan over rows held in memory: `get(row, col)` reads a column as plan JSON.
/// This is the reference answer every driver must give.
pub fn run<T>(plan: &Plan, rows: Vec<T>, get: &dyn Fn(&T, &Col) -> J) -> Vec<T> {
    let mut kept: Vec<T> = rows.into_iter().filter(|r| holds(&plan.cond, r, get)).collect();
    kept.sort_by(|a, b| {
        for o in &plan.order {
            let c = compare(&get(a, &o.col), &get(b, &o.col));
            let c = if o.desc { c.reverse() } else { c };
            if c != Ordering::Equal {
                return c;
            }
        }
        Ordering::Equal
    });
    let skip = plan.offset.max(0) as usize;
    let take = plan.limit.map_or(usize::MAX, |l| l as usize);
    kept.into_iter().skip(skip).take(take).collect()
}

/// How many rows a plan's condition keeps (order, limit and offset don't count).
pub fn count<T>(plan: &Plan, rows: &[T], get: &dyn Fn(&T, &Col) -> J) -> usize {
    rows.iter().filter(|r| holds(&plan.cond, *r, get)).count()
}

fn holds<T>(c: &Cond, r: &T, get: &dyn Fn(&T, &Col) -> J) -> bool {
    match c {
        Cond::All => true,
        Cond::Cmp(col, op, v) => {
            let o = compare(&get(r, col), v);
            match op {
                CmpOp::Eq => o == Ordering::Equal,
                CmpOp::Ne => o != Ordering::Equal,
                CmpOp::Lt => o == Ordering::Less,
                CmpOp::Le => o != Ordering::Greater,
                CmpOp::Gt => o == Ordering::Greater,
                CmpOp::Ge => o != Ordering::Less,
            }
        }
        Cond::In(col, vs) => {
            let x = get(r, col);
            vs.iter().any(|v| compare(&x, v) == Ordering::Equal)
        }
        Cond::Text(col, op, needle) => match get(r, col) {
            J::String(s) => match op {
                TextOp::Contains => s.contains(needle.as_str()),
                TextOp::StartsWith => s.starts_with(needle.as_str()),
            },
            _ => false,
        },
        Cond::And(cs) => cs.iter().all(|c| holds(c, r, get)),
        Cond::Or(cs) => cs.iter().any(|c| holds(c, r, get)),
        Cond::Not(c) => !holds(c, r, get),
    }
}

/// The kind of a field of this type, for the check.
pub fn kind_of(t: &shadow_core::ast::Type) -> FieldKind {
    use shadow_core::ast::Type;
    let scalar = |t: &Type| match t {
        Type::Int => Kind::Int,
        Type::Text => Kind::Text,
        Type::Bool => Kind::Bool,
        Type::Named { h, .. } if h == "Bytes" => Kind::Bytes,
        _ => Kind::Other,
    };
    match t {
        Type::Option { a } => FieldKind { kind: scalar(a), nullable: true },
        t => FieldKind { kind: scalar(t), nullable: false },
    }
}

/// A row value's column as plan JSON (`Json.from`'s encoding).
pub fn cell(key: &crate::value::Value, row: &crate::value::Value, col: &Col) -> J {
    let v = match col {
        Col::Key => key,
        Col::Field(f) => match row.field(f) {
            Some(v) => v,
            None => return J::Null,
        },
    };
    crate::http::to_wire_json(v, 0).unwrap_or(J::Null)
}

/// `{ key, value }`, the record `Table.query` answers with.
pub fn table_row(key: crate::value::Value, value: crate::value::Value) -> crate::value::Value {
    use crate::value::{Record, Value};
    thread_local! {
        static SHAPE: std::sync::Arc<[String]> = vec!["key".to_string(), "value".to_string()].into();
    }
    Value::Rec(std::sync::Arc::new(Record::new(SHAPE.with(|s| s.clone()), vec![key, value])))
}

/// The queryable kind of each field of a table's row type (none when the row is not a record).
pub fn row_fields(defs: &dyn crate::eval::Defs, row: &shadow_core::ast::Type) -> Result<std::collections::HashMap<String, FieldKind>, Error> {
    use shadow_core::ast::{Def, Type};
    let mut out = std::collections::HashMap::new();
    let Type::Named { h, args } = row else { return Ok(out) };
    let td = match shadow_lang::core::builtin_typedef(h) {
        Some(t) => t.clone(),
        None => match &*defs.get(h)? {
            Def::Type(t) => t.clone(),
            _ => return Ok(out),
        },
    };
    if td.opaque.is_some() || td.variants.is_some() {
        return Ok(out);
    }
    let args = args.clone().unwrap_or_default();
    let sub = |t: &Type| -> Type {
        match t {
            Type::Param { i } => args.get(*i as usize).cloned().unwrap_or(Type::Json),
            Type::Option { a } => match &**a {
                Type::Param { i } => Type::Option { a: Box::new(args.get(*i as usize).cloned().unwrap_or(Type::Json)) },
                _ => t.clone(),
            },
            _ => t.clone(),
        }
    };
    for (n, t) in td.record.iter().flatten() {
        out.insert(n.clone(), kind_of(&sub(t)));
    }
    Ok(out)
}

/// The kind of a table key type.
pub fn key_kind(t: &shadow_core::ast::Type) -> Kind {
    if matches!(t, shadow_core::ast::Type::Int) { Kind::Int } else { Kind::Text }
}
