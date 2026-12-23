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
//! Cond = { "op": "eq" | "ne" | "lt" | "le" | "gt" | "ge", "path": [f, ..], "value": v }
//!      | { "op": "in", "path": [f, ..], "values": [v, ..] }
//!      | { "op": "contains" | "startsWith" | "containsIgnoreCase", "path": [f, ..], "value": "text" }
//!      | { "op": "and" | "or", "args": [Cond, ..] } | { "op": "not", "args": [Cond] } | { "op": "all" }
//! ```
//!
//! A path of several names is of a field inside another: `["address", "city"]` for `.address.city`.
//! A condition may carry other members (`value`, `values`, `args`) that its op doesn't read:
//! the library writes every condition as one record type.
//!
//! The meaning is fixed here, the same on every database:
//! - Values are what a column holds ([`crate::cells`]), as JSON: Int, Text and Bool as themselves,
//!   `None` as null, `Some(x)` as x, Bytes as base64 text, a constructor without arguments as its
//!   name, a date or a decimal of std as its text, and an opaque type around one value as that one.
//! - Comparisons follow the type's order: `None` comes before every `Some`, `false` before `true`.
//!   Text is ordered by Unicode code point (UTF-8 byte order), and Bytes by their bytes, which
//!   every database can do. Decimals are ordered as numbers.
//! - What a type's constructors mean is for its `Eq` and `Order` to say, which a plan can't ask.
//!   So a condition names the ones it looks for (`in`), and a sort by such a field says where each
//!   one goes: `"ranks": [{ "value": "Low", "rank": 0 }, ..]`, every value once.
//! - `contains` and `startsWith` are case-sensitive and take the value literally (no wildcards).
//!   They look for its code points, which every database can do. So "👍" is found in "👍🏽", though
//!   `Text.contains`, which matches whole characters, says that it isn't there.
//! - `containsIgnoreCase` looks for the small letters of the value in the small letters of the
//!   field: Unicode's full lower case of each text as a whole ([`small`]).
//! - Every condition is true or false, never unknown: `not` of a comparison with `None` is defined.
//!
//! No plan looks at a field labelled `@Secret`, to compare it or to sort by it. Which rows come
//! back would say what is in there, and the checker, which follows labels, can't read a plan.

use crate::cells::Cell;
use crate::eval::{Defs, Error, rt_error};
use crate::value::{Record, Value};
use serde_json::Value as J;
use shadow_core::ast::{Label, TableDef, Type, TypeDef};
use shadow_lang::column::{ColumnType, Shell, StandIn, stand_in};
use shadow_lang::core::{FieldTypes, builtin_typedef};
use std::cmp::Ordering;
use std::sync::Arc;

/// At most this many values in one plan, `isIn` lists included.
pub const MAX_PARAMS: usize = 1000;
/// The largest limit a plan may ask for.
pub const MAX_LIMIT: i64 = 10_000;
/// How deep conditions may nest.
const MAX_DEPTH: usize = 32;
/// What can be compared in place of a secret.
pub(crate) const HASHED: &str = "a hash of it, in a field of its own";

/// A field that a query can compare: how a column holds its values, and whether it is an Option
/// of them, so that it can be None.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compared {
    pub is: ColumnType,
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
    ContainsIgnoreCase,
}

/// A text in small letters, as `containsIgnoreCase` compares it.
pub fn small(s: &str) -> String {
    s.to_lowercase()
}

/// The names on the way to a field in a table, which keeps what is in an opaque type around one
/// value without that type. None if it isn't there by itself, as the year of a date.
pub type Held = Option<Vec<String>>;

/// What a condition reads of a row: a field, which may be inside another (`.address.city`), or
/// the table key.
#[derive(Clone, Debug, PartialEq)]
pub enum Col {
    Field { path: Vec<String>, held: Held, of: Compared },
    Key,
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
    defs: &'a dyn Defs,
    row: &'a Type,
    key: Compared,
    params: usize,
}

/// The column that a path leads to.
pub(crate) struct Found {
    pub col: Col,
    of: Compared,
    /// It holds data labelled `@Secret`, or is in a record that is.
    pub secret: bool,
}

/// The fields a condition or a sort names, as code writes them.
fn path_text(x: &J) -> String {
    x.get("path").and_then(|p| p.as_array()).map(|p| p.iter().filter_map(|n| n.as_str()).collect::<Vec<_>>().join(".")).unwrap_or_default()
}

impl Checker<'_> {
    /// The column that a condition or a sort is on.
    fn col(&self, x: &J) -> Result<(Col, Compared), Error> {
        let found = self.at(x.get("path").unwrap_or(&J::Null)).map_err(|e| if e.code == "query" { bad(e.message()) } else { e })?;
        if found.secret {
            return Err(bad(format!("`.{}` holds `@Secret` data, and which rows come back would say what that is: look for {HASHED}", path_text(x))));
        }
        Ok((found.col, found.of))
    }

    /// The column at the end of a path.
    fn at(&self, path: &J) -> Result<Found, Error> {
        let bad = |msg: String| rt_error("query", msg);
        let names: Vec<&str> = path.as_array().into_iter().flatten().filter_map(|p| p.as_str()).collect();
        if names.is_empty() || path.as_array().is_none_or(|p| p.len() != names.len()) {
            return Err(bad("a path is a list of field names".into()));
        }
        if names == ["$key"] {
            return Ok(Found { col: Col::Key, of: self.key.clone(), secret: false });
        }
        let (t, held, secret) = self.field(&names)?.ok_or_else(|| bad(format!("the table's rows have no field `{}`", names.join("."))))?;
        let (t, nullable) = if let Type::Option { a } = t { (*a, true) } else { (t, false) };
        let is = self.column_type(&t)?.ok_or_else(|| bad(format!("`.{}` can't be compared: a table keeps its values as JSON", names.join("."))))?;
        let of = Compared { is, nullable };
        let col = Col::Field { path: names.into_iter().map(str::to_string).collect(), held, of: of.clone() };
        Ok(Found { col, of, secret: secret || self.secret_inside(&t)? })
    }

    fn column_type(&self, t: &Type) -> Result<Option<ColumnType>, Error> {
        ColumnType::of(t, &mut |h| type_def(self.defs, h))
    }

    /// The type of the field at the end of a path, where each name before the last is a record's,
    /// and whether one of them is labelled `@Secret`.
    fn field(&self, path: &[&str]) -> Result<Option<(Type, Held, bool)>, Error> {
        let mut t = self.row.clone();
        let mut held = Some(vec![]);
        let mut secret = false;
        for name in path {
            let Type::Named { h, args } = &t else { return Ok(None) };
            let Some(td) = type_def(self.defs, h)? else { return Ok(None) };
            let args = args.as_deref().unwrap_or_default();
            match stand_in(h, &td, args) {
                Some(StandIn::Std(_)) => held = None,
                Some(StandIn::Inner(..)) => {}
                None => held.iter_mut().for_each(|names| names.push(name.to_string())),
            }
            let fields = FieldTypes::of(&td, h, args).record;
            let Some((_, of)) = fields.into_iter().flatten().find(|(n, _)| n == name) else { return Ok(None) };
            secret |= is_secret(&td, name);
            t = of;
        }
        Ok(Some((t, held, secret)))
    }

    /// Whether what a column holds for an opaque type is labelled `@Secret` in there.
    fn secret_inside(&self, t: &Type) -> Result<bool, Error> {
        let Type::Named { h, args } = t else { return Ok(false) };
        let Some(td) = type_def(self.defs, h)? else { return Ok(false) };
        let Some(StandIn::Inner(shell, of)) = stand_in(h, &td, args.as_deref().unwrap_or_default()) else { return Ok(false) };
        Ok(matches!(shell, Shell::Field(name) if is_secret(&td, &name)) || self.secret_inside(&of)?)
    }

    fn count(&mut self) -> Result<(), Error> {
        self.params += 1;
        if self.params > MAX_PARAMS { Err(bad(format!("more than {MAX_PARAMS} values in one query"))) } else { Ok(()) }
    }

    fn value(&mut self, v: &J, of: &Compared, path: &str) -> Result<Cell, Error> {
        self.count()?;
        let cell = if v.is_null() { of.nullable.then_some(Cell::None) } else { Cell::read(&of.is, v) };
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
            let (col, of) = self.col(x)?;
            if matches!(of.is, ColumnType::Name(_)) && !matches!(c, CmpOp::Eq | CmpOp::Ne) {
                return Err(bad(format!("the values of `.{}` are in the order their type says: name those to look for, with `in`", path_text(x))));
            }
            let v = self.value(x.get("value").unwrap_or(&J::Null), &of, &path_text(x))?;
            return Ok(Cond::Cmp(col, c, v));
        }
        Ok(match op {
            "all" => Cond::All,
            "in" => {
                let (col, of) = self.col(x)?;
                let vs = x.get("values").and_then(|v| v.as_array()).ok_or_else(|| bad("`in` takes a list of values"))?;
                let p = path_text(x);
                Cond::In(col, vs.iter().map(|v| self.value(v, &of, &p)).collect::<Result<_, _>>()?)
            }
            "contains" | "startsWith" | "containsIgnoreCase" => {
                let (col, of) = self.col(x)?;
                if of != (Compared { is: ColumnType::Text, nullable: false }) {
                    return Err(bad(format!("`{op}` reads a Text field, and `.{}` is not one", path_text(x))));
                }
                self.count()?;
                let Some(v) = x.get("value").and_then(|v| v.as_str()) else { return Err(bad(format!("`{op}` takes text"))) };
                let op = match op {
                    "contains" => TextOp::Contains,
                    "startsWith" => TextOp::StartsWith,
                    _ => TextOp::ContainsIgnoreCase,
                };
                Cond::Text(col, op, v.to_string())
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
            other => return Err(bad(format!("unknown condition `{other}`, which a newer shadowlang/db may ask for and this `shadow` doesn't know"))),
        })
    }

    /// One field to sort by, and how its values compare.
    fn order(&mut self, x: &J) -> Result<(OrderBy, Compared), Error> {
        let (col, of) = self.col(x)?;
        let p = path_text(x);
        let ranks = match (&of.is, x.get("ranks").filter(|r| !r.is_null())) {
            (ColumnType::Name(all), Some(r)) => {
                let mut ranks: Vec<(Cell, i64)> = vec![];
                for x in r.as_array().ok_or_else(|| bad("`ranks` is a list"))? {
                    let v = self.value(x.get("value").unwrap_or(&J::Null), &of, &p)?;
                    let rank = x.get("rank").and_then(|r| r.as_i64()).ok_or_else(|| bad("a rank is a whole number"))?;
                    if ranks.iter().any(|(y, _)| *y == v) {
                        return Err(bad(format!("a value of `.{p}` has two ranks")));
                    }
                    ranks.push((v, rank));
                }
                if ranks.len() != all.len() + usize::from(of.nullable) {
                    return Err(bad(format!("a sort by `.{p}` ranks every value it can have")));
                }
                let none = ranks.iter().find(|(v, _)| *v == Cell::None).map(|(_, r)| *r);
                if none.is_some_and(|none| ranks.iter().any(|(v, r)| *v != Cell::None && *r <= none)) {
                    return Err(bad(format!("None comes before every other value of `.{p}`")));
                }
                Some(ranks)
            }
            (ColumnType::Name(_), None) => {
                return Err(bad(format!("a sort by `.{p}` has to say in which order its values go (`ranks`), which an older shadowlang/db doesn't")));
            }
            (_, Some(_)) => return Err(bad(format!("`.{p}` is sorted by value, without `ranks`"))),
            (_, None) => None,
        };
        Ok((OrderBy { col, desc: x.get("desc").and_then(|d| d.as_bool()).unwrap_or(false), ranks }, of))
    }
}

fn is_secret(td: &TypeDef, field: &str) -> bool {
    td.labels.as_ref().and_then(|l| l.get(field)) == Some(&Label::Secret)
}

/// How the key of a table compares.
fn key_of(table: &TableDef) -> Compared {
    Compared { is: if matches!(table.key, Type::Int) { ColumnType::Int } else { ColumnType::Text }, nullable: false }
}

/// The column that a path leads to in the rows of a table.
pub(crate) fn column(path: &J, defs: &dyn Defs, table: &TableDef) -> Result<Found, Error> {
    Checker { defs, row: &table.row, key: key_of(table), params: 0 }.at(path)
}

/// Check a plan against a table's rows and key. The answer is safe to run: every name exists,
/// every value fits its field, and the limits hold.
pub fn check(plan: &J, defs: &dyn Defs, table: &TableDef) -> Result<Plan, Error> {
    let Some(o) = plan.as_object() else { return Err(bad("a plan is an object")) };
    for k in o.keys() {
        if !matches!(k.as_str(), "cond" | "order" | "after" | "limit" | "offset") {
            return Err(bad(format!("unknown part `{k}`")));
        }
    }
    let key = key_of(table);
    let mut c = Checker { defs, row: &table.row, key: key.clone(), params: 0 };
    let mut cond = match o.get("cond") {
        None | Some(J::Null) => Cond::All,
        Some(w) => c.cond(w, 0)?,
    };
    let mut order = vec![];
    let mut compared = vec![];
    for x in o.get("order").and_then(|x| x.as_array()).map(|v| v.as_slice()).unwrap_or_default() {
        let (by, of) = c.order(x)?;
        order.push(by);
        compared.push(of);
    }
    if order.len() > 8 {
        return Err(bad("at most 8 sort fields"));
    }
    order.push(OrderBy { col: Col::Key, desc: false, ranks: None });
    compared.push(key);
    if let Some(a) = o.get("after").filter(|a| !a.is_null()) {
        let vals = a.get("values").and_then(|v| v.as_array()).ok_or_else(|| bad("`after` has the values of the last row's sort fields"))?;
        if vals.len() + 1 != order.len() {
            return Err(bad("`after` must have one value per sort field"));
        }
        let mut pos = vec![];
        for (v, of) in vals.iter().zip(&compared) {
            pos.push(c.value(v, of, "a sort field")?);
        }
        pos.push(c.value(a.get("key").unwrap_or(&J::Null), &compared[compared.len() - 1], "the key")?);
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

    /// The rows from `pos` on in this column, if one comparison says that.
    fn since(&self, pos: &Cell) -> Option<Cond> {
        let nullable = matches!(&self.col, Col::Field { of, .. } if of.nullable);
        let op = match (self.desc, pos) {
            _ if self.ranks.is_some() => return None,
            // None comes first, so all of them are; or last, after the rest.
            (false, Cell::None) => return None,
            (true, v) if nullable && *v != Cell::None => return None,
            (desc, _) => {
                if desc {
                    CmpOp::Le
                } else {
                    CmpOp::Ge
                }
            }
        };
        Some(Cond::Cmp(self.col.clone(), op, pos.clone()))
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
    if ors.len() == 1 {
        return ors.pop().unwrap();
    }
    // They all start from here, which an `or` doesn't tell a database that has an index to start in.
    match order[0].since(&pos[0]) {
        Some(start) => Cond::And(vec![start, Cond::Or(ors)]),
        None => Cond::Or(ors),
    }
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
                TextOp::ContainsIgnoreCase => small(&s).contains(&small(needle)),
            },
            _ => false,
        },
        Cond::And(cs) => cs.iter().all(|c| holds(c, r, get)),
        Cond::Or(cs) => cs.iter().any(|c| holds(c, r, get)),
        Cond::Not(c) => !holds(c, r, get),
    }
}

/// What a row holds in a column.
pub fn cell(key: &Value, row: &Value, col: &Col) -> Cell {
    let (v, of) = match col {
        Col::Key => match key {
            Value::Int(n) => return Cell::Int(*n),
            _ => return Cell::Text(key.as_str().unwrap_or_default().to_string()),
        },
        Col::Field { path, of, .. } => (path.iter().try_fold(row, |v, name| v.field(name)), of),
    };
    let v = match v {
        Some(Value::Ctor(c)) if of.nullable => c.a.first(),
        v => v,
    };
    v.and_then(|v| Cell::of(&of.is, v)).unwrap_or(Cell::None)
}

/// `{ key, value }`, the record `Table.query` answers with.
pub fn table_row(key: Value, value: Value) -> Value {
    thread_local! {
        static SHAPE: Arc<[String]> = vec!["key".to_string(), "value".to_string()].into();
    }
    Value::Rec(Arc::new(Record::new(SHAPE.with(|s| s.clone()), vec![key, value])))
}

/// The definition of the type `h`, if that is one.
fn type_def(defs: &dyn Defs, h: &str) -> Result<Option<Arc<TypeDef>>, Error> {
    if let Some(td) = builtin_typedef(h) {
        return Ok(Some(td.clone()));
    }
    Ok(defs.get(h)?.as_type().cloned())
}
