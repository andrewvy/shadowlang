//! What stands before the fields of a type in `#[..]`, but for `was`, which is part of the type.
//! It is kept beside the type, as an impl, so that a new label makes no new type and moves no rows:
//!
//! ```text
//! type Item = { #[form.label("In stock")] count: Int }
//!
//! impl Attributes<Item> {
//!   fn attached(): List<Attached<Item>> { [Field.attach(.count, form.label("In stock"))] }
//! }
//! ```
//!
//! [`split`] makes the impl from the type as written, and [`of_impl`] finds the attributes in it
//! again, to print them with the type.

use crate::resolve::{RResult, sp};
use crate::surface::{Decl, SAttribute, SExpr, SExprKind, STParam, SType, TraitMethodDecl};
use serde_json::Map;
use shadow_core::ast::{Expr, ExprKind, TermDef};
use shadow_core::error::{DiagParts, Help, ShadowError};

/// What the impl that holds the attributes of a type is called.
pub fn impl_name(type_: &str) -> String {
    format!("Attributes.{type_}")
}

/// Is this one that a type itself keeps, or no attribute at all? `resolve` says which.
fn of_type(value: &SExpr) -> bool {
    let path = if let SExprKind::Call { f, .. } = &value.kind { &f.kind } else { &value.kind };
    matches!(path, SExprKind::Path { parts } if matches!(&parts[..], [one] if matches!(one.as_str(), "was" | "Public" | "Personal" | "Secret")))
}

/// Has this type attributes that libraries define?
pub fn any(d: &Decl) -> bool {
    matches!(d, Decl::Type { attributes, .. } if attributes.iter().any(|a| !of_type(&a.value)))
}

/// Take the attributes that libraries define out of a type, as an impl that has them.
pub fn split(d: &mut Decl) -> RResult<Option<Decl>> {
    let Decl::Type { name, params, opaque, attributes, .. } = d else { return Ok(None) };
    let (own, mut others): (Vec<SAttribute>, Vec<SAttribute>) = std::mem::take(attributes).into_iter().partition(|a| of_type(&a.value));
    *attributes = own;
    let Some(first) = others.first().map(|a| &a.value) else { return Ok(None) };
    if opaque.is_some() {
        let parts = DiagParts::default().id("S0328").span(sp(first)).label("nobody else sees this field");
        let help = "remove it, or put it in a type that isn't opaque, such as the one a form fills in";
        let message = "the fields of an opaque type have no attributes";
        return Err(Box::new(ShadowError::new("resolve", message, Some(first.first()), Map::new(), parts.help(vec![Help::msg(help)]))));
    }
    let pos = first.first();
    let named = |name: &str, args: Vec<SType>| SType::Name { name: name.into(), args, pos, end: None, label: None };
    let builtin = |name: &str| SExpr::new(SExprKind::Path { parts: vec!["builtin".into(), "Field".into(), name.into()] }, pos);
    let params = params.clone().unwrap_or_default();
    let head = named(name, params.iter().map(|p| named(p, vec![])).collect());
    // A type prints its fields by name.
    others.sort_by(|a, b| a.field.cmp(&b.field));
    let attached = others.into_iter().map(|SAttribute { field, value }| {
        let at = value.first();
        // An error about the attribute points at it.
        let mut attach = SExpr { pos: at, ..builtin("attach") };
        (attach.start, attach.end) = (Some(at), value.end);
        let end = value.end;
        let args = vec![SExpr::new(SExprKind::FieldPath { names: vec![field] }, at), value];
        SExpr { end, ..SExpr::new(SExprKind::Call { f: Box::new(attach), args, using: None, pipe: false }, at) }
    });
    let body = SExpr::new(SExprKind::List { items: attached.collect() }, pos);
    Ok(Some(Decl::Impl {
        name: impl_name(name),
        named: false,
        trait_: "builtin.Attributes".into(),
        trait_at: pos,
        tparams: (!params.is_empty()).then(|| params.iter().map(|p| STParam { name: p.clone(), bounds: vec![], bounds_at: vec![], pos }).collect()),
        methods: vec![TraitMethodDecl {
            name: "attached".into(),
            params: vec![],
            ret: named("builtin.List", vec![named("builtin.Attached", vec![head.clone()])]),
            effects: vec![],
            pos,
            body: Some(body),
        }],
        head,
        pos,
    }))
}

/// The attributes in an impl that [`split`] made, or one like it: each with its field. None if
/// this is anything else, such as one that makes them with code of its own.
pub fn of_impl(d: &TermDef) -> Option<Vec<(&str, &Expr)>> {
    d.impl_.as_ref().filter(|im| im.trait_ == "Attributes" && !im.named)?;
    let ExprKind::Lam { body, .. } = &d.body.k else { return None };
    let ExprKind::Record { fields, .. } = &body.k else { return None };
    let [(_, method)] = &fields[..] else { return None };
    let ExprKind::Lam { body, .. } = &method.k else { return None };
    let list = if let ExprKind::Let { value, .. } = &body.k { value } else { body };
    let ExprKind::List { items } = &list.k else { return None };
    let attached = |x: &'_ Expr| match &x.k {
        ExprKind::Call { f, .. } => matches!(&f.k, ExprKind::Builtin { name, .. } if name == "Field.attach"),
        _ => false,
    };
    items
        .iter()
        .map(|x| match &x.k {
            ExprKind::Call { args, .. } if attached(x) => match &args[..] {
                [Expr { k: ExprKind::FieldPath { names }, .. }, value] if names.len() == 1 => Some((names[0].as_str(), value)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}
