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
//!
//! The meaning is fixed here, the same on every database:
//! - Values are as `Json.from` writes them: Int, Text and Bool as themselves, `None` as null,
//!   `Some(x)` as x, Bytes as base64 text, a constructor without arguments as its name.
//! - Comparisons follow the type's order: `None` comes before every `Some`, `false` before `true`.
//!   Text is ordered by Unicode code point (UTF-8 byte order), and Bytes by their bytes, which
//!   every database can do.
//! - What a type's constructors mean is for its `Eq` and `Order` to say, which a plan can't ask.
//!   So a condition names the ones it looks for (`in`), and a sort by such a field says where each
//!   one goes: `"ranks": [{ "value": "Low", "rank": 0 }, ..]`, every value once.
//! - `contains` and `startsWith` are case-sensitive and take the value literally (no wildcards).
//! - Every condition is true or false, never unknown: `not` of a comparison with `None` is defined.

use crate::eval::{Defs, Error, rt_error};
use crate::value::{Record, Value};
use serde_json::Value as J;
use shadow_core::ast::{Def, Type, TypeDef};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

/// At most this many values in one plan, `isIn` lists included.
pub const MAX_PARAMS: usize = 1000;
/// The largest limit a plan may ask for.
pub const MAX_LIMIT: i64 = 10_000;
/// How deep conditions may nest.
const MAX_DEPTH: usize = 32;

/// How a field's values are kept, for the check: a field a plan may name has one of these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Text,
    Bool,
    Bytes,
    /// A type whose constructors take no arguments: their names.
    Names(Arc<[String]>),
    /// Anything else (records, lists, constructors with arguments, Json): not to be compared.
    Other,
}

/// A field as the check sees it: its kind, and whether it is an Option (None allowed).
#[derive(Clone, Debug, PartialEq, Eq)]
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
    Field { name: String, nullable: bool },
    Key,
}

/// A value of a column. Those of one column are in the order of this type: None first, then by
/// value, and text by code point. A constructor is its name, which says nothing of its order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cell {
    None,
    Int(i64),
    Bool(bool),
    Text(String),
    Bytes(Vec<u8>),
}

/// A checked condition.
#[derive(Clone, Debug, PartialEq)]
pub enum Cond {
    All,
    Cmp(Col, CmpOp, Cell),
    In(Col, Vec<Cell>),
    Text(Col, TextOp, String),
    And(Vec<Cond>),
    Or(Vec<Cond>),
    Not(Box<Cond>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderBy {
    pub col: Col,
    pub desc: bool,
    /// Of a column of constructors: each with its place, None's before the others'.
    pub ranks: Option<Vec<(Cell, i64)>>,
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

/// The fields a condition or a sort names, as code writes them.
fn path_text(x: &J) -> String {
    x.get("path").and_then(|p| p.as_array()).map(|p| p.iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join(".")).unwrap_or_default()
}

impl Checker<'_> {
    /// The column that a condition or a sort is on.
    fn col(&self, x: &J) -> Result<(Col, FieldKind), Error> {
        let Some(path) = x.get("path").and_then(|p| p.as_array()) else { return Err(bad("a path is a list of field names")) };
        let names: Vec<&str> = path.iter().filter_map(|p| p.as_str()).collect();
        if names.len() != path.len() || names.is_empty() {
            return Err(bad("a path is a list of field names"));
        }
        if names == ["$key"] {
            return Ok((Col::Key, FieldKind { kind: self.key.clone(), nullable: false }));
        }
        if names.len() > 1 {
            return Err(bad(format!("`.{}` reaches inside a field; queries read top-level fields only for now", names.join("."))));
        }
        match (self.field)(names[0]) {
            Some(fk) if fk.kind != Kind::Other => Ok((Col::Field { name: names[0].to_string(), nullable: fk.nullable }, fk)),
            Some(_) => Err(bad(format!(
                "`.{}` has no column of its own to compare: it is not an Int, a Text, a Bool, Bytes or a constructor without arguments (or an Option of one)",
                names[0]
            ))),
            None => Err(bad(format!("the table's rows have no field `{}`", names[0]))),
        }
    }

    fn count(&mut self) -> Result<(), Error> {
        self.params += 1;
        if self.params > MAX_PARAMS { Err(bad(format!("more than {MAX_PARAMS} values in one query"))) } else { Ok(()) }
    }

    fn value(&mut self, v: &J, fk: &FieldKind, path: &str) -> Result<Cell, Error> {
        self.count()?;
        let cell = match (v, &fk.kind) {
            (J::Null, _) => fk.nullable.then_some(Cell::None),
            (J::Number(n), Kind::Int) => n.as_i64().map(Cell::Int),
            (J::Bool(b), Kind::Bool) => Some(Cell::Bool(*b)),
            (J::String(s), Kind::Text) => Some(Cell::Text(s.clone())),
            (J::String(s), Kind::Names(all)) => all.contains(s).then(|| Cell::Text(s.clone())),
            (J::String(s), Kind::Bytes) => match crate::value::from_json(&serde_json::json!({"$": "bytes", "b": s})) {
                Ok(Value::Bytes(b)) => Some(Cell::Bytes(b.to_vec())),
                _ => None,
            },
            _ => None,
        };
        cell.ok_or_else(|| bad(format!("{} is not a value of the field `{path}`", crate::value::stringify(v))))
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
        if let Some(c) = cmp {
            let (col, fk) = self.col(x)?;
            if matches!(fk.kind, Kind::Names(_)) && !matches!(c, CmpOp::Eq | CmpOp::Ne) {
                return Err(bad(format!("the values of `.{}` are in the order their type says: name those to look for, with `in`", path_text(x))));
            }
            let v = self.value(x.get("value").unwrap_or(&J::Null), &fk, &path_text(x))?;
            return Ok(Cond::Cmp(col, c, v));
        }
        Ok(match op {
            "all" => Cond::All,
            "in" => {
                let (col, fk) = self.col(x)?;
                let vs = x.get("values").and_then(|v| v.as_array()).ok_or_else(|| bad("`in` takes a list of values"))?;
                let p = path_text(x);
                Cond::In(col, vs.iter().map(|v| self.value(v, &fk, &p)).collect::<Result<_, _>>()?)
            }
            "contains" | "startsWith" => {
                let (col, fk) = self.col(x)?;
                if fk.kind != Kind::Text || fk.nullable {
                    return Err(bad(format!("`{op}` reads a Text field, and `.{}` is not one", path_text(x))));
                }
                self.count()?;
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

    /// One field to sort by, and its kind.
    fn order(&mut self, x: &J) -> Result<(OrderBy, FieldKind), Error> {
        let (col, fk) = self.col(x)?;
        let p = path_text(x);
        let ranks = match (&fk.kind, x.get("ranks").filter(|r| !r.is_null())) {
            (Kind::Names(all), Some(r)) => {
                let mut ranks: Vec<(Cell, i64)> = vec![];
                for x in r.as_array().ok_or_else(|| bad("`ranks` is a list"))? {
                    let v = self.value(x.get("value").unwrap_or(&J::Null), &fk, &p)?;
                    let rank = x.get("rank").and_then(|r| r.as_i64()).ok_or_else(|| bad("a rank is a whole number"))?;
                    if ranks.iter().any(|(y, _)| *y == v) {
                        return Err(bad(format!("a value of `.{p}` has two ranks")));
                    }
                    ranks.push((v, rank));
                }
                if ranks.len() != all.len() + usize::from(fk.nullable) {
                    return Err(bad(format!("a sort by `.{p}` ranks every value it can have")));
                }
                let none = ranks.iter().find(|(v, _)| *v == Cell::None).map(|(_, r)| *r);
                if none.is_some_and(|none| ranks.iter().any(|(v, r)| *v != Cell::None && *r <= none)) {
                    return Err(bad(format!("None comes before every other value of `.{p}`")));
                }
                Some(ranks)
            }
            (Kind::Names(_), None) => {
                return Err(bad(format!("a sort by `.{p}` has to say in which order its values go (`ranks`), which an older shadowlang/db doesn't")));
            }
            (_, Some(_)) => return Err(bad(format!("`.{p}` is sorted by value, without `ranks`"))),
            (_, None) => None,
        };
        Ok((OrderBy { col, desc: x.get("desc").and_then(|d| d.as_bool()).unwrap_or(false), ranks }, fk))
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
    let mut c = Checker { field, key: key.clone(), params: 0 };
    let mut cond = match o.get("cond") {
        None | Some(J::Null) => Cond::All,
        Some(w) => c.cond(w, 0)?,
    };
    let mut order = vec![];
    let mut kinds = vec![];
    for x in o.get("order").and_then(|x| x.as_array()).map(|v| v.as_slice()).unwrap_or_default() {
        let (by, fk) = c.order(x)?;
        order.push(by);
        kinds.push(fk);
    }
    if order.len() > 8 {
        return Err(bad("at most 8 sort fields"));
    }
    order.push(OrderBy { col: Col::Key, desc: false, ranks: None });
    kinds.push(FieldKind { kind: key, nullable: false });
    if let Some(a) = o.get("after").filter(|a| !a.is_null()) {
        let vals = a.get("values").and_then(|v| v.as_array()).ok_or_else(|| bad("`after` has the values of the last row's sort fields"))?;
        if vals.len() + 1 != order.len() {
            return Err(bad("`after` must have one value per sort field"));
        }
        let mut pos = vec![];
        for (v, kind) in vals.iter().zip(&kinds) {
            pos.push(c.value(v, kind, "a sort field")?);
        }
        pos.push(c.value(a.get("key").unwrap_or(&J::Null), &kinds[kinds.len() - 1], "the key")?);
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
    let before = |v: &Cell| match v {
        Cell::Text(s) => s.split_once('\0').map(|(b, _)| Cell::Text(b.into())),
        _ => None,
    };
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

impl OrderBy {
    /// Whether `a` comes before `b` in this column, smallest first.
    fn compare(&self, a: &Cell, b: &Cell) -> Ordering {
        let Some(ranks) = &self.ranks else { return a.cmp(b) };
        let rank = |v: &Cell| ranks.iter().find(|(x, _)| x == v).map(|(_, r)| *r);
        rank(a).cmp(&rank(b))
    }

    /// The rows with a value that comes after `pos` here (`Greater`), or with it (`Equal`).
    fn rows(&self, is: Ordering, pos: &Cell) -> Cond {
        let Some(ranks) = &self.ranks else {
            let op = match (is, self.desc) {
                (Ordering::Equal, _) => CmpOp::Eq,
                (_, true) => CmpOp::Lt,
                (_, false) => CmpOp::Gt,
            };
            return Cond::Cmp(self.col.clone(), op, pos.clone());
        };
        let is = if self.desc { is.reverse() } else { is };
        Cond::In(self.col.clone(), ranks.iter().map(|(v, _)| v).filter(|v| self.compare(v, pos) == is).cloned().collect())
    }
}

/// Rows strictly after `pos` in the order: (a, b, key) after (va, vb, vk), each field in its direction.
fn after_cond(order: &[OrderBy], pos: &[Cell]) -> Cond {
    let mut ors = vec![];
    for i in 0..order.len() {
        let mut ands: Vec<Cond> = (0..i).map(|j| order[j].rows(Ordering::Equal, &pos[j])).collect();
        ands.push(order[i].rows(Ordering::Greater, &pos[i]));
        ors.push(if ands.len() == 1 { ands.pop().unwrap() } else { Cond::And(ands) });
    }
    if ors.len() == 1 { ors.pop().unwrap() } else { Cond::Or(ors) }
}

/// Run a checked plan over rows held in memory: `get(row, col)` reads a column.
/// This is the reference answer every driver must give.
pub fn run<T>(plan: &Plan, rows: Vec<T>, get: &dyn Fn(&T, &Col) -> Cell) -> Vec<T> {
    let kept = rows.into_iter().filter(|r| holds(&plan.cond, r, get));
    let mut kept: Vec<(Vec<Cell>, T)> = kept.map(|r| (plan.order.iter().map(|o| get(&r, &o.col)).collect(), r)).collect();
    kept.sort_by(|(a, _), (b, _)| {
        let each = plan.order.iter().zip(a.iter().zip(b)).map(|(o, (x, y))| if o.desc { o.compare(y, x) } else { o.compare(x, y) });
        each.fold(Ordering::Equal, Ordering::then)
    });
    let skip = plan.offset.max(0) as usize;
    let take = plan.limit.map_or(usize::MAX, |l| l as usize);
    kept.into_iter().skip(skip).take(take).map(|(_, r)| r).collect()
}

/// How many rows a plan's condition keeps (order, limit and offset don't count).
pub fn count<T>(plan: &Plan, rows: &[T], get: &dyn Fn(&T, &Col) -> Cell) -> usize {
    rows.iter().filter(|r| holds(&plan.cond, *r, get)).count()
}

fn holds<T>(c: &Cond, r: &T, get: &dyn Fn(&T, &Col) -> Cell) -> bool {
    match c {
        Cond::All => true,
        Cond::Cmp(col, op, v) => {
            let o = get(r, col).cmp(v);
            match op {
                CmpOp::Eq => o == Ordering::Equal,
                CmpOp::Ne => o != Ordering::Equal,
                CmpOp::Lt => o == Ordering::Less,
                CmpOp::Le => o != Ordering::Greater,
                CmpOp::Gt => o == Ordering::Greater,
                CmpOp::Ge => o != Ordering::Less,
            }
        }
        Cond::In(col, vs) => vs.contains(&get(r, col)),
        Cond::Text(col, op, needle) => match get(r, col) {
            Cell::Text(s) => match op {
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

/// A row value's column.
pub fn cell(key: &Value, row: &Value, col: &Col) -> Cell {
    let (v, nullable) = match col {
        Col::Key => (key, false),
        Col::Field { name, nullable } => match row.field(name) {
            Some(v) => (v, *nullable),
            None => return Cell::None,
        },
    };
    match v {
        Value::Int(n) => Cell::Int(*n),
        Value::Bool(b) => Cell::Bool(*b),
        Value::Text(s) => Cell::Text(s.to_string()),
        Value::Bytes(b) => Cell::Bytes(b.to_vec()),
        Value::Ctor(c) if nullable => match c.a.first() {
            Some(Value::Ctor(c)) => Cell::Text(c.c.to_string()),
            Some(v) => cell(v, &Value::Unit, &Col::Key),
            None => Cell::None,
        },
        Value::Ctor(c) => Cell::Text(c.c.to_string()),
        _ => Cell::None,
    }
}

/// `{ key, value }`, the record `Table.query` answers with.
pub fn table_row(key: Value, value: Value) -> Value {
    thread_local! {
        static SHAPE: Arc<[String]> = vec!["key".to_string(), "value".to_string()].into();
    }
    Value::Rec(Arc::new(Record::new(SHAPE.with(|s| s.clone()), vec![key, value])))
}

/// The queryable kind of each field of a table's row type (none when the row is not a record).
pub fn row_fields(defs: &dyn Defs, row: &Type) -> Result<HashMap<String, FieldKind>, Error> {
    let mut out = HashMap::new();
    let Type::Named { h, args } = row else { return Ok(out) };
    let record = |td: &TypeDef| if td.opaque.is_none() { td.record.clone().unwrap_or_default() } else { vec![] };
    let args = args.as_deref().unwrap_or_default();
    let known = |t: Type| if let Type::Param { i } = t { args.get(i as usize).cloned().unwrap_or(Type::Json) } else { t };
    for (n, t) in of_type(defs, h, record)?.unwrap_or_default() {
        let (t, nullable) = match known(t) {
            Type::Option { a } => (known(*a), true),
            t => (t, false),
        };
        let kind = match &t {
            Type::Int => Kind::Int,
            Type::Text => Kind::Text,
            Type::Bool => Kind::Bool,
            Type::Named { h, .. } if h == "Bytes" => Kind::Bytes,
            Type::Named { h, .. } => {
                let names = of_type(defs, h, |td| Some(td.names()?.into_iter().map(str::to_string).collect()))?;
                names.flatten().map_or(Kind::Other, Kind::Names)
            }
            _ => Kind::Other,
        };
        out.insert(n, FieldKind { kind, nullable });
    }
    Ok(out)
}

/// What `f` makes of the type `h`, if that is one.
fn of_type<T>(defs: &dyn Defs, h: &str, f: impl FnOnce(&TypeDef) -> T) -> Result<Option<T>, Error> {
    if let Some(td) = shadow_lang::core::builtin_typedef(h) {
        return Ok(Some(f(td)));
    }
    Ok(if let Def::Type(td) = &*defs.get(h)? { Some(f(td)) } else { None })
}

/// The kind of a table key type.
pub fn key_kind(t: &Type) -> Kind {
    if matches!(t, Type::Int) { Kind::Int } else { Kind::Text }
}
