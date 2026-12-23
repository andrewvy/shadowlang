//! What stands in `#[..]` before the fields and the constructors of a type.
//!
//! `was` and `default` are part of the type ([`own`]): they say how stored rows move to it, and
//! what a request may leave out.
//!
//! What libraries define is kept beside the type, as an impl, so that a new label makes no new type
//! and moves no rows:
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

use crate::defaults;
use crate::parser::LABEL_OR_ATTRIBUTE;
use crate::resolve::{NameCtx, RResult, Resolver, sp};
use crate::surface::{Decl, SAttribute, SExpr, SExprKind, STParam, SType, TraitMethodDecl};
use serde_json::{Map, Value};
use shadow_core::ast::{Expr, ExprKind, TermDef, Type};
use shadow_core::error::{DiagParts, Help, ShadowError, Span};
use std::collections::BTreeMap;

fn refused<T>(message: impl Into<String>, at: Span, parts: DiagParts, help: &str) -> RResult<T> {
    let parts = parts.id("S0328").span(at).help(vec![Help::msg(help)]);
    Err(Box::new(ShadowError::new("resolve", message, Some(at.start), Map::new(), parts)))
}

/// What a type keeps itself of the attributes of its fields, or of its constructors, by their names.
#[derive(Default)]
pub struct Own {
    /// `#[was("sku")]`: what a field was called before, or what a value was.
    pub was: Option<BTreeMap<String, Vec<String>>>,
    /// `#[default(0)]`: what a field is in rows from before it was there, and in requests without it.
    pub defaults: Option<BTreeMap<String, Value>>,
}

/// What attributes stand before.
pub enum Members<'a> {
    Fields(&'a [(String, Type)]),
    Constructors(&'a [(String, Vec<Type>)]),
}

impl Members<'_> {
    fn has(&self, name: &str) -> bool {
        match self {
            Members::Fields(fields) => fields.iter().any(|(f, _)| f == name),
            Members::Constructors(cs) => cs.iter().any(|(c, _)| c == name),
        }
    }

    fn names_itself(&self) -> bool {
        match self {
            Members::Fields(fields) => fields.iter().any(|(_, t)| t.names_itself()),
            Members::Constructors(cs) => cs.iter().flat_map(|(_, ts)| ts).any(Type::names_itself),
        }
    }

    /// What one of them is called, and which attributes it takes.
    fn said(&self) -> (&'static str, &'static str) {
        match self {
            Members::Fields(_) => (
                "field",
                "a field takes `#[was(\"oldName\")]`, the name that stored rows may still have for it, and `#[default(0)]`, what it is in rows from before it was there and in requests that leave it out",
            ),
            Members::Constructors(_) => ("constructor", FOR_A_CONSTRUCTOR),
        }
    }
}

const FOR_A_CONSTRUCTOR: &str = "a constructor takes `#[was(\"Open\")]`: what stored values were before it was there";

/// The attributes that a type keeps itself. Those of libraries are out of it ([`split`]). `params`
/// are its type parameters.
pub fn own(attributes: &[SAttribute], members: Members, params: &[String], opaque: bool, ctx: &dyn NameCtx) -> RResult<Own> {
    let mut out = Own::default();
    let (member, takes) = members.said();
    for SAttribute { field: name, value } in attributes {
        let label = |l: &str| DiagParts::default().label(l);
        let (path, args) = match &value.kind {
            SExprKind::Call { f, args, using: None, pipe: false } => (&f.kind, &args[..]),
            other => (other, &[][..]),
        };
        let called = if let SExprKind::Path { parts } = path { parts.join(".") } else { String::new() };
        let of = match &members {
            Members::Fields(_) if matches!(called.as_str(), "Public" | "Personal" | "Secret") => {
                let help = format!("write it after the type: `{name}: .. @{called}`");
                return refused(format!("`{called}` is a label of the value"), sp(value), label("a label, not an attribute").note(LABEL_OR_ATTRIBUTE), &help);
            }
            Members::Fields(fields) if called == "default" => fields.iter().find(|(f, _)| f == name).map(|(_, t)| t),
            _ if called == "was" => None,
            _ => {
                let what = if called.is_empty() { "this".to_string() } else { format!("`{called}`") };
                return refused(format!("{what} is not an attribute of a {member}"), sp(value), label("not an attribute"), takes);
            }
        };
        if opaque || members.names_itself() {
            let what = if opaque { "an opaque type" } else { "a type that contains itself" };
            let does = if of.is_some() { "get no defaults for".into() } else { format!("don't move by the names of its {member}s") };
            let help = "keep the old type under another name, and give the table a migration: `from OldType up f down g`";
            return refused(format!("rows of {what} {does}"), sp(value), label("has no effect here"), help);
        }
        match of {
            Some(t) => {
                let default = default_of((name, t, params), value, args, ctx)?;
                if out.defaults.get_or_insert_default().insert(name.clone(), default).is_some() {
                    return refused(format!("`{name}` has a default already"), sp(value), label("a second one"), "keep one of the two");
                }
            }
            None => {
                let was = out.was.get_or_insert_default();
                let old = old_name(name, value, args, &members, was)?;
                was.entry(name.clone()).or_default().push(old);
            }
        }
    }
    Ok(out)
}

/// The name in `#[was("sku")]` before the member `name`. `known`: those of the attributes so far.
fn old_name(name: &str, value: &SExpr, args: &[SExpr], members: &Members, known: &BTreeMap<String, Vec<String>>) -> RResult<String> {
    let label = |l: &str| DiagParts::default().label(l);
    let (member, _) = members.said();
    let is_field = matches!(members, Members::Fields(_));
    let [SExpr { kind: SExprKind::Text { v: old, .. }, .. }] = args else {
        let help = if is_field {
            "as in `#[was(\"sku\")] code: Text`; for two old names, the newest first: `#[was(\"ref\"), was(\"sku\")]`"
        } else {
            "as in `Open | #[was(\"Doing\")] InProgress`"
        };
        return refused(format!("`was` takes the old name of the {member}, as a text"), sp(value), label("expected one text literal"), help);
    };
    if old == name || is_field && members.has(old) {
        let message = if old == name {
            format!("`{old}` is what the {member} is called now")
        } else {
            format!("`{name}` can't be what `{old}` was: the type has a field `{old}`")
        };
        let help = format!("write the name that the {member} had before, or remove the attribute");
        return refused(message, sp(value), label(&format!("still the name of a {member}")), &help);
    }
    // A value that is still there may be what several new ones were.
    let claimed = |(n, olds): &(&String, &Vec<String>)| (*n == name || !members.has(old)) && olds.contains(old);
    if let Some((other, _)) = known.iter().find(claimed) {
        let help = format!("one {member} took over the values: keep it there");
        return refused(format!("`{old}` is already an old name of `{other}`"), sp(value), label("said twice"), &help);
    }
    Ok(old.clone())
}

/// The value of `#[default(value)]`, the attribute `at` of a field: its name, its type, and the
/// parameters of the type that it is in.
fn default_of((name, t, params): (&str, &Type, &[String]), at: &SExpr, args: &[SExpr], ctx: &dyn NameCtx) -> RResult<Value> {
    let label = |l: &str| DiagParts::default().label(l);
    let [value] = args else {
        return refused("`default` takes one value", sp(at), label("expected the value"), "as in `#[default(0)] priority: Int`");
    };
    if let Some(code) = defaults::code_in(value) {
        let help = "write the value itself, such as `0`, `[]`, `Low` or `Money { cents: 0 }`; what has to be worked out is for a migration of the table: `from OldType up f`";
        return refused("a default is plain data", sp(code), label("this is code"), help);
    }
    let resolved = Resolver::new(ctx).expr(value, &[])?;
    let default = match defaults::read(&resolved, t, params, &|h| ctx.type_def(h)) {
        Ok(default) => default,
        Err(wrong) => {
            let at = wrong.at.span.as_ref().map_or_else(|| sp(value), |s| s.span());
            let (message, help) = if wrong.never {
                let help = "make it an `Option`, which is `None` in rows from before, or give the table a migration: `from OldType up f`";
                (format!("`{name}` can't have a default"), help)
            } else {
                (format!("the default of `{name}` is not a value of its type"), "a default is written as in code: `#[default(0)] priority: Int`")
            };
            return refused(message, at, label(&wrong.why), help);
        }
    };
    if matches!(&resolved.k, ExprKind::Ctor { type_, ctor, .. } if type_ == "Option" && ctor == "None") {
        return refused(format!("`{name}` is `None` anyway in rows that don't have it"), sp(at), label("has no effect here"), "remove it");
    }
    Ok(default)
}

/// What the impl that holds the attributes of a type is called.
pub fn impl_name(type_: &str) -> String {
    format!("Attributes.{type_}")
}

/// Is this one that a type itself keeps, or no attribute at all? [`own`] says which.
fn of_type(value: &SExpr) -> bool {
    let path = if let SExprKind::Call { f, .. } = &value.kind { &f.kind } else { &value.kind };
    matches!(path, SExprKind::Path { parts } if matches!(&parts[..], [one] if matches!(one.as_str(), "was" | "default" | "Public" | "Personal" | "Secret")))
}

/// Has this type attributes that libraries define?
pub fn any(d: &Decl) -> bool {
    matches!(d, Decl::Type { attributes, .. } if attributes.iter().any(|a| !of_type(&a.value)))
}

/// Take the attributes that libraries define out of a type, as an impl that has them.
pub fn split(d: &mut Decl) -> RResult<Option<Decl>> {
    let Decl::Type { name, params, opaque, variants, attributes, .. } = d else { return Ok(None) };
    let (own, mut others): (Vec<SAttribute>, Vec<SAttribute>) = std::mem::take(attributes).into_iter().partition(|a| of_type(&a.value));
    *attributes = own;
    let Some(first) = others.first().map(|a| &a.value) else { return Ok(None) };
    let label = |l: &str| DiagParts::default().label(l);
    if variants.is_some() {
        return refused("this is not an attribute of a constructor", sp(first), label("for the fields of a record"), FOR_A_CONSTRUCTOR);
    }
    if opaque.is_some() {
        let help = "remove it, or put it in a type that isn't opaque, such as the one a form fills in";
        return refused("the fields of an opaque type have no attributes", sp(first), label("nobody else sees this field"), help);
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
