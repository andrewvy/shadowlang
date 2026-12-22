//! Checked query plans (shadow_runtime::plan) as statements on one table's layout: names come
//! from the layout, never from the plan, and values stay values. Each condition is written so
//! it is true or false, never NULL, so `not` means what the plan says.

use crate::columns::Layout;
use crate::driver::{Cmp, Expr, Kind, Order, SqlValue, Stmt};
use base64::Engine;
use serde_json::Value as J;
use shadow_runtime::eval::{Error, rt_error};
use shadow_runtime::plan::{CmpOp, Col, Cond, FieldKind, Kind as PKind, Plan, TextOp};
use std::collections::HashMap;

/// The queryable fields of a layout, as the plan check sees them.
pub fn layout_fields(l: &Layout) -> HashMap<String, FieldKind> {
    l.columns
        .iter()
        .filter_map(|c| {
            let f = c.field.clone()?;
            let kind = match c.kind {
                Kind::Int => PKind::Int,
                Kind::Text => PKind::Text,
                Kind::Bool => PKind::Bool,
                Kind::Bytes => PKind::Bytes,
                Kind::Json => PKind::Other,
            };
            Some((f, FieldKind { kind, nullable: c.nullable }))
        })
        .collect()
}

pub fn key_kind(l: &Layout) -> PKind {
    if l.key.kind == Kind::Int { PKind::Int } else { PKind::Text }
}

/// The column of a plan's column, its kind and whether it can be NULL.
fn col(l: &Layout, c: &Col) -> Result<(String, Kind, bool), Error> {
    match c {
        Col::Key => Ok((l.key.name.clone(), l.key.kind, false)),
        Col::Field(f) => {
            let c = l.columns.iter().find(|c| c.field.as_deref() == Some(f)).ok_or_else(|| rt_error("query", format!("no column for field {f}")))?;
            Ok((c.name.clone(), c.kind, c.nullable))
        }
    }
}

fn value(kind: Kind, v: &J) -> Result<SqlValue, Error> {
    Ok(match (kind, v) {
        (Kind::Int, J::Number(n)) => SqlValue::Int(n.as_i64().unwrap_or(0)),
        (Kind::Text, J::String(s)) => SqlValue::Text(s.clone()),
        (Kind::Bool, J::Bool(b)) => SqlValue::Bool(*b),
        (Kind::Bytes, J::String(s)) => {
            SqlValue::Bytes(base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| rt_error("query", "bad bytes in a query"))?)
        }
        _ => return Err(rt_error("query", format!("internal: {v} for a {kind:?} column"))),
    })
}

/// A plan's condition as a condition on columns, true or false and never NULL: None comes
/// before every value, so a nullable column is tested for NULL where that changes the answer.
pub fn cond(l: &Layout, c: &Cond) -> Result<Expr, Error> {
    Ok(match c {
        Cond::All => Expr::True,
        Cond::Cmp(column, op, v) => {
            let (c, kind, nullable) = col(l, column)?;
            if v.is_null() {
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
            let test = Expr::Cmp { col: c.clone(), kind, op: op2, value: value(kind, v)? };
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
            let values = vs.iter().filter(|v| !v.is_null()).map(|v| value(kind, v)).collect::<Result<Vec<_>, _>>()?;
            let mut parts = vec![];
            if !values.is_empty() {
                let t = Expr::In { col: c.clone(), kind, values };
                parts.push(if nullable { Expr::And(vec![Expr::NotNull(c.clone()), t]) } else { t });
            }
            if vs.iter().any(|v| v.is_null()) {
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
        order.push(Order { col: c, kind, desc: o.desc, nullable });
    }
    Ok(Stmt::Select { table: table.into(), columns, cond, order, limit: plan.limit, offset: plan.offset, lock: false })
}
