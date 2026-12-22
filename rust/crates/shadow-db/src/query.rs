//! Checked query plans (shadow_runtime::plan) as statements on one table's layout: names come
//! from the layout, never from the plan, and values stay values. Each condition is written so
//! it is true or false, never NULL, so `not` means what the plan says.

use crate::columns::{Column, Keeps, Layout};
use crate::driver::{Cmp, Expr, Kind, Order, Place, SqlValue, Stmt};
use shadow_runtime::eval::{Error, rt_error};
use shadow_runtime::plan::{Cell, CmpOp, Col, Cond, Kind as Compared, Plan, TextOp};

/// The column that the field at the end of `path` is in, and the way from there: a field inside
/// another is in the JSON of that one's column.
fn field<'a, 'b>(l: &'a Layout, path: &'b [String]) -> Option<(&'a Column, &'b [String])> {
    if let [c] = l.columns.as_slice()
        && c.field.is_none()
    {
        return Some((c, path));
    }
    let (first, rest) = path.split_first()?;
    Some((l.columns.iter().find(|c| c.field.as_ref() == Some(first))?, rest))
}

/// Where a plan's column is, its kind and whether it can be NULL.
fn col(l: &Layout, c: &Col) -> Result<(Place, Kind, bool), Error> {
    match c {
        Col::Key => Ok((l.key.name.as_str().into(), l.key.kind, false)),
        Col::Field { path, is } => {
            let (c, rest) = field(l, path).ok_or_else(|| rt_error("query", format!("no column for field {}", path.join("."))))?;
            let kind = match is.kind {
                Compared::Int => Kind::Int,
                Compared::Text | Compared::Names(_) => Kind::Text,
                Compared::Bool => Kind::Bool,
                Compared::Bytes => Kind::Bytes,
                Compared::Other => Kind::Json,
            };
            Ok((Place { col: c.name.clone(), path: rest.to_vec() }, kind, is.nullable))
        }
    }
}

/// Whether a database can run the plan on these columns. It can't compare one that is kept as
/// JSON, as an earlier build did with a type whose constructors take no arguments, and not the
/// bytes inside one, which are base64 there.
pub fn can_run(l: &Layout, plan: &Plan) -> bool {
    fn cond(c: &Cond, ok: &impl Fn(&Col) -> bool) -> bool {
        match c {
            Cond::All => true,
            Cond::Cmp(c, ..) | Cond::In(c, _) | Cond::Text(c, ..) => ok(c),
            Cond::And(cs) | Cond::Or(cs) => cs.iter().all(|c| cond(c, ok)),
            Cond::Not(c) => cond(c, ok),
        }
    }
    let ok = |c: &Col| match c {
        Col::Key => true,
        Col::Field { path, is } => field(l, path).is_some_and(|(c, rest)| match c.keeps {
            Keeps::Json => !rest.is_empty() && is.kind != Compared::Bytes,
            _ => rest.is_empty(),
        }),
    };
    cond(&plan.cond, &ok) && plan.order.iter().all(|o| ok(&o.col))
}

fn value(v: &Cell) -> SqlValue {
    match v {
        Cell::None => SqlValue::Null,
        Cell::Int(n) => SqlValue::Int(*n),
        Cell::Bool(b) => SqlValue::Bool(*b),
        Cell::Text(s) => SqlValue::Text(s.clone()),
        Cell::Bytes(b) => SqlValue::Bytes(b.clone()),
    }
}

/// A plan's condition as a condition on columns, true or false and never NULL: None comes
/// before every value, so a nullable column is tested for NULL where that changes the answer.
pub fn cond(l: &Layout, c: &Cond) -> Result<Expr, Error> {
    Ok(match c {
        Cond::All => Expr::True,
        Cond::Cmp(column, op, v) => {
            let (c, kind, nullable) = col(l, column)?;
            if *v == Cell::None {
                return Ok(match op {
                    CmpOp::Eq | CmpOp::Le => Expr::IsNull(c),
                    CmpOp::Ne | CmpOp::Gt => Expr::NotNull(c),
                    CmpOp::Lt => Expr::False,
                    CmpOp::Ge => Expr::True,
                });
            }
            let op2 = match op {
                CmpOp::Eq => Cmp::Eq,
                CmpOp::Ne => Cmp::Ne,
                CmpOp::Lt => Cmp::Lt,
                CmpOp::Le => Cmp::Le,
                CmpOp::Gt => Cmp::Gt,
                CmpOp::Ge => Cmp::Ge,
            };
            let test = Expr::Cmp { col: c.clone(), kind, op: op2, value: value(v) };
            if !nullable {
                test
            } else if matches!(op, CmpOp::Ne | CmpOp::Lt | CmpOp::Le) {
                // A None is unequal to, and before, every value.
                Expr::Or(vec![Expr::IsNull(c), test])
            } else {
                Expr::And(vec![Expr::NotNull(c), test])
            }
        }
        Cond::In(column, vs) => {
            let (c, kind, nullable) = col(l, column)?;
            let values: Vec<SqlValue> = vs.iter().filter(|v| **v != Cell::None).map(value).collect();
            let mut parts = vec![];
            if !values.is_empty() {
                let t = Expr::In { col: c.clone(), kind, values };
                parts.push(if nullable { Expr::And(vec![Expr::NotNull(c.clone()), t]) } else { t });
            }
            if vs.contains(&Cell::None) {
                parts.push(Expr::IsNull(c));
            }
            match parts.len() {
                0 => Expr::False,
                1 => parts.pop().unwrap(),
                _ => Expr::Or(parts),
            }
        }
        Cond::Text(column, op, needle) => {
            let (c, _, _) = col(l, column)?;
            match op {
                TextOp::Contains => Expr::Contains { col: c, text: needle.clone() },
                TextOp::StartsWith => Expr::StartsWith { col: c, text: needle.clone() },
            }
        }
        Cond::And(cs) => Expr::And(cs.iter().map(|c| cond(l, c)).collect::<Result<_, _>>()?),
        Cond::Or(cs) => Expr::Or(cs.iter().map(|c| cond(l, c)).collect::<Result<_, _>>()?),
        Cond::Not(c) => Expr::Not(Box::new(cond(l, c)?)),
    })
}

/// A checked plan as a statement on one table: its rows (these columns), or how many there are.
pub fn select(l: &Layout, table: &str, columns: Vec<String>, plan: &Plan, count: bool) -> Result<Stmt, Error> {
    let cond = cond(l, &plan.cond)?;
    if count {
        return Ok(Stmt::Count { table: table.into(), cond });
    }
    let mut order = vec![];
    for o in &plan.order {
        let (c, kind, nullable) = col(l, &o.col)?;
        let ranks = o.ranks.iter().flatten().filter(|(v, _)| *v != Cell::None).map(|(v, rank)| (value(v), *rank)).collect();
        order.push(Order { col: c, kind, desc: o.desc, nullable, ranks });
    }
    Ok(Stmt::Select { table: table.into(), columns, cond, order, limit: plan.limit, offset: plan.offset })
}
