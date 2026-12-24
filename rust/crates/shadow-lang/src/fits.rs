//! Whether a type fits what it names. Where a type is written, each name in it gets the arguments
//! that its declaration takes ([`crate::resolve::resolve_type`]). But saved code also follows what
//! it names to the next version, without being written again, and that one may take other arguments,
//! or be no type at all. A parameter that is given nothing stands for nothing, and must not be taken
//! for one of whoever looks inside.

use crate::core::{
    children, eff_param_index, effect_params, is_builtin_typedef, is_eff_param, is_local_eff, local_eff, origin_eff, parse_local_eff, walk_type,
};
use crate::defaults;
use crate::typecheck::tick;
use shadow_core::ast::{Expr, ExprKind, TermDef, Type, TypeDef};
use shadow_core::hash::is_hash_like;
use std::sync::Arc;

/// A declaration that a type names in a way that it doesn't allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misfit {
    /// The declaration, by hash.
    pub of: String,
    why: Unfit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Unfit {
    /// It takes `takes` arguments, and is given `given`.
    Arguments { takes: usize, given: usize },
    /// It takes effects where it is given a type, or a type where it is given effects.
    Effects { takes: bool },
    /// An effect, an origin, an asset or a signal, where a type belongs.
    NoType(&'static str),
    /// Something else, where an effect, an origin or a trait belongs.
    IsNot(&'static str),
    /// It has no such value any more as this field is by default.
    Default(String),
}

const EFFECT: &str = "an effect";
const ORIGIN: &str = "an origin";
const TRAIT: &str = "a trait";

impl Misfit {
    /// What is wrong, given what the declaration is called here.
    pub fn says(&self, name: &str) -> String {
        let name = tick(name);
        match &self.why {
            Unfit::Arguments { takes, given } => format!("{name} takes {takes} type argument{}, found {given}", if *takes == 1 { "" } else { "s" }),
            Unfit::Effects { takes: true } => format!("{name} takes a set of effects, not a type"),
            Unfit::Effects { takes: false } => format!("{name} takes a type, not a set of effects"),
            Unfit::NoType(what) => format!("{name} is {what}, not a type"),
            Unfit::IsNot(what) => format!("{name} is not {what}"),
            Unfit::Default(field) => format!("{name} has no such value as the default of {}", tick(field)),
        }
    }

    /// The id of the error.
    pub fn id(&self) -> &'static str {
        match &self.why {
            Unfit::Arguments { .. } => "S0302",
            Unfit::Effects { .. } => "S0311",
            Unfit::NoType(what) if *what == EFFECT => "S0330",
            Unfit::NoType(_) => "S0202",
            Unfit::IsNot(what) if *what == EFFECT => "S0402",
            Unfit::IsNot(what) if *what == TRAIT => "S0320",
            Unfit::IsNot(_) => "S0405",
            Unfit::Default(_) => "S0328",
        }
    }
}

/// How to find a declaration. One that isn't loaded is not looked at: whoever opens it needs it.
pub type TypeDefs<'a> = &'a dyn Fn(&str) -> Option<Arc<TypeDef>>;

/// The first name in `t` that doesn't fit, if there is one.
pub fn misfit(t: &Type, type_def: TypeDefs) -> Option<Misfit> {
    let inside = |ts: &[Type]| ts.iter().find_map(|t| misfit(t, type_def));
    match t {
        Type::List { a } | Type::Option { a } => misfit(a, type_def),
        Type::Named { h, args } => {
            let args = args.as_deref().unwrap_or_default();
            inside(args).or_else(|| {
                // The language's own types are the same for all code.
                let td = if is_builtin_typedef(h) { None } else { type_def(h) }?;
                match no_type(&td) {
                    Some(what) => Some(Misfit { of: h.clone(), why: Unfit::NoType(what) }),
                    None => given(h, &td, args),
                }
            })
        }
        Type::SelfRef { args } => inside(args.as_deref().unwrap_or_default()),
        Type::Fn { params, ret, eff } => inside(params).or_else(|| misfit(ret, type_def)).or_else(|| eff.iter().find_map(|e| misfit_effect(e, type_def))),
        _ => None,
    }
}

/// What a declaration is that no value has as its type. A trait with an argument is the type of its impls.
fn no_type(td: &TypeDef) -> Option<&'static str> {
    match td {
        TypeDef { effect: true, .. } => Some(EFFECT),
        TypeDef { origin: Some(_), .. } => Some(ORIGIN),
        TypeDef { asset: Some(_), .. } => Some("an asset"),
        TypeDef { signal: Some(_), .. } => Some("a signal"),
        _ => None,
    }
}

/// The same for one of a set of effects.
fn misfit_effect(e: &str, type_def: TypeDefs) -> Option<Misfit> {
    if let Some((_, h)) = origin_eff(e).filter(|(_, h)| is_hash_like(h)) {
        return is(h, ORIGIN, |td| td.origin.is_some(), type_def);
    }
    if !is_local_eff(e) {
        return None;
    }
    let (h, args) = parse_local_eff(e);
    args.iter().find_map(|a| misfit(a, type_def)).or_else(|| {
        let td = if is_builtin_typedef(&h) { None } else { type_def(&h) }?;
        if td.effect { given(&h, &td, &args) } else { Some(Misfit { of: h, why: Unfit::IsNot(EFFECT) }) }
    })
}

/// Whether the declaration `h` is `what` belongs there.
fn is(h: &str, what: &'static str, yes: fn(&TypeDef) -> bool, type_def: TypeDefs) -> Option<Misfit> {
    let td = if is_builtin_typedef(h) { None } else { type_def(h) }?;
    (!yes(&td)).then(|| Misfit { of: h.into(), why: Unfit::IsNot(what) })
}

/// Whether the declaration `td` of `h` takes these arguments.
fn given(h: &str, td: &TypeDef, args: &[Type]) -> Option<Misfit> {
    let takes = effect_params(td);
    let why = if takes.len() != args.len() {
        Unfit::Arguments { takes: takes.len(), given: args.len() }
    } else {
        let differs = |(takes, a): (&bool, &Type)| *takes != a.as_effects().is_some();
        Unfit::Effects { takes: *takes.iter().zip(args).find(|x| differs(*x))?.0 }
    };
    Some(Misfit { of: h.into(), why })
}

/// The first name in a declaration that doesn't fit, if there is one: also one that has no such
/// value as the default of a field.
pub fn misfit_in(td: &TypeDef, type_def: TypeDefs) -> Option<Misfit> {
    parts(td).find_map(|t| misfit(t, type_def)).or_else(|| {
        td.defaults.iter().flatten().find_map(|(f, value)| {
            let (_, t) = td.record.iter().flatten().find(|(n, _)| n == f)?;
            let mut of = None;
            walk_type(t, &mut |x| {
                if let Type::Named { h, .. } = x {
                    of.get_or_insert_with(|| h.clone());
                }
            });
            let of = of.filter(|_| !defaults::fits(value, t, type_def))?;
            Some(Misfit { of, why: Unfit::Default(f.clone()) })
        })
    })
}

/// The types that a declaration says.
fn parts(td: &TypeDef) -> impl Iterator<Item = &Type> {
    td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts)).chain(&td.signal)
}

/// The first name of a type or a trait that a definition says and that doesn't fit, if there is
/// one. What the checker wrote into saved code, it finds out again: the types of parameters that
/// are written without one, and the dictionaries of traits.
pub fn misfit_said(d: &TermDef, type_def: TypeDefs) -> Option<Misfit> {
    let mut traits = d.tparams.iter().flatten().flat_map(|p| p.bounds.iter().flatten()).chain(d.impl_.as_ref().map(|i| &i.trait_));
    misfit(&d.sig, type_def).or_else(|| traits.find_map(|t| is(t, TRAIT, |td| td.trait_, type_def))).or_else(|| misfit_expr(&d.body, type_def))
}

fn misfit_expr(e: &Expr, type_def: TypeDefs) -> Option<Misfit> {
    let own = match &e.k {
        ExprKind::Lam { params, .. } => params.iter().filter(|p| !p.inferred).find_map(|p| misfit(&p.t, type_def)),
        ExprKind::Let { t: Some(t), .. } => misfit(t, type_def),
        ExprKind::Handle { eff, args, state, .. } => {
            let handled = args.as_deref().and_then(|args| misfit_effect(&local_eff(eff, Some(args)), type_def));
            handled.or_else(|| misfit(state.as_ref()?.t.as_ref()?, type_def))
        }
        ExprKind::Method { trait_, .. } => return is(trait_, TRAIT, |td| td.trait_, type_def),
        ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } | ExprKind::Builtin { .. } => return None,
        _ => None,
    };
    own.or_else(|| children(e).into_iter().find_map(|c| misfit_expr(c, type_def)))
}

/// Whether `h<args>` leaves one of its declaration's parameters without an argument, where that is
/// used. For the types of stored code as it runs.
pub fn leaves_open(td: &TypeDef, args: &[Type]) -> bool {
    let mut open = false;
    for t in parts(td) {
        walk_type(t, &mut |x| {
            open |= match x {
                Type::Param { i } => *i as usize >= args.len(),
                Type::Fn { eff, .. } => eff.iter().any(|e| is_eff_param(e) && eff_param_index(e) >= args.len()),
                _ => false,
            }
        });
    }
    open
}
