//! Keeping a function's own handlers away from the functions passed to it.
//!
//! In `fn atLeastZero<e>(f: fn() -> Int / {e}): Int / {e}`, `{e}` stands for effects the function
//! doesn't know. When it handles a `Fail` of its own around `f()`, `f` may perform `Fail` too, and
//! means its caller's: the handler inside must not answer it. No type shows this. Inside, the
//! effect is behind `e`; at the call, the handler isn't in the signature. So the runtime settles
//! it: such a function has an [`Edge`], functions are wrapped as they cross it, and what a
//! function from outside performs skips the handlers inside, unless its type names the effect.
//!
//! A function whose handlers are all for effects that its parameters' types name, or that has no
//! handler at all, has no edge, and its calls cost nothing more.
//!
//! This is the part the checker and the runtime share: which definitions have an edge, and what
//! crosses it. The rest is in `shadow-runtime/src/regions.rs`.

use crate::core::{
    FieldTypes, builtin, builtin_typedef, effect_info, is_eff_param, is_local_eff, parse_local_eff, subst_params, table_effects, walk_expr, walk_type,
};
use crate::typecheck::unself;
use shadow_core::ast::{Expr, ExprKind, TermDef, Type, TypeDef};
use std::collections::BTreeSet;
use std::sync::Arc;

/// What is converted between a definition and its callers.
#[derive(Debug, PartialEq)]
pub struct Edge {
    /// Each argument, on its way in.
    pub params: Vec<Option<Cross>>,
    /// The result, on its way out.
    pub ret: Option<Cross>,
    /// An effect the definition handles that some function it is given doesn't name, by its
    /// type's hash. None when a definition it uses could not be read, so that it may handle any.
    pub handles: Option<String>,
}

/// A type with functions in it that perform an effect parameter's effects.
#[derive(Debug, Clone, PartialEq)]
pub enum Cross {
    Fn(Arc<FnCross>),
    List(Box<Cross>),
    Option(Box<Cross>),
    /// A record or variant with such functions in its type arguments, so in the types of its fields.
    Named(Type),
}

/// A function type, as a value of it crosses.
#[derive(Debug, PartialEq)]
pub struct FnCross {
    pub params: Vec<Option<Cross>>,
    pub ret: Option<Cross>,
    /// The local effects its own effect set names, by their type's hash.
    pub names: Vec<String>,
}

impl Cross {
    pub fn of(t: &Type) -> Option<Cross> {
        match t {
            Type::List { a } => Cross::of(a).map(|c| Cross::List(Box::new(c))),
            Type::Option { a } => Cross::of(a).map(|c| Cross::Option(Box::new(c))),
            // A table is no function, whatever working on it performs.
            t if table_effects(t).is_some() => None,
            Type::Named { args, .. } => args.iter().flatten().any(|a| Cross::of(a).is_some()).then(|| Cross::Named(t.clone())),
            Type::Fn { params, ret, eff } => {
                let f = FnCross { params: params.iter().map(Cross::of).collect(), ret: Cross::of(ret), names: named(eff) };
                let crosses = eff.iter().any(|e| is_eff_param(e)) || f.ret.is_some() || f.params.iter().any(Option::is_some);
                crosses.then(|| Cross::Fn(Arc::new(f)))
            }
            _ => None,
        }
    }
}

/// Whether a type is larger than any that is written: one that a recursive type makes of its
/// arguments can double in size each time around.
pub(crate) fn too_large(t: &Type) -> bool {
    let mut left = 20_000usize;
    walk_type(t, &mut |x| {
        let own = match x {
            Type::Fn { eff, .. } => eff.iter().map(String::len).sum(),
            _ => 0,
        };
        left = left.saturating_sub(own + 8);
    });
    left == 0
}

/// The local effects a set names, by their type's hash.
fn named(eff: &[String]) -> Vec<String> {
    eff.iter().filter(|e| is_local_eff(e)).map(|e| parse_local_eff(e).0).collect()
}

/// The edge of a definition, if it has one. `sig_of` gives the signature of a definition its body
/// names (a ref, bref or cref), and `type_def` a type by its hash.
pub fn edge(d: &TermDef, sig_of: &mut dyn FnMut(&Expr) -> Option<Type>, type_def: &mut dyn FnMut(&str) -> Option<Arc<TypeDef>>) -> Option<Edge> {
    if !d.tparams.iter().flatten().any(|p| p.eff) {
        return None;
    }
    let mut given = Vec::new();
    given_sets(&d.sig, Way::Out, &mut given);
    if given.is_empty() {
        return None;
    }
    let mut handled = Handled { type_def, effects: BTreeSet::new(), all_known: true, seen: vec![] };
    walk_expr(&d.body, &mut |e| match &e.k {
        ExprKind::Handle { eff, .. } if effect_info(eff).is_none() => {
            handled.effects.insert(eff.clone());
        }
        ExprKind::Builtin { name, .. } => {
            if let Some(b) = builtin(name) {
                handled.by(&b.sig);
            }
        }
        // A trait's methods can't be generic in their effects, so they are given no `{e}`.
        ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => match sig_of(e) {
            Some(sig) => handled.by(&sig),
            None => handled.all_known = false,
        },
        _ => {}
    });
    let Handled { effects, all_known, .. } = handled;
    let handles = effects.into_iter().find(|h| given.iter().any(|set| !set.contains(h)));
    if handles.is_none() && all_known {
        return None;
    }
    let Type::Fn { params, ret, .. } = &d.sig else { return None };
    Some(Edge { params: params.iter().map(Cross::of).collect(), ret: Cross::of(ret), handles })
}

/// Which way a value crosses: from the callers in, from inside out, or either (in a type argument).
#[derive(Clone, Copy, PartialEq)]
enum Way {
    In,
    Out,
    Either,
}

impl Way {
    fn back(self) -> Way {
        match self {
            Way::In => Way::Out,
            Way::Out => Way::In,
            Way::Either => Way::Either,
        }
    }
}

/// For each function in `t` that comes in from the callers and may perform more than its type
/// names, the local effects that it does name. The functions inside a type that takes effects
/// name at least those it is given, so its argument stands for them.
fn given_sets(t: &Type, way: Way, out: &mut Vec<Vec<String>>) {
    match t {
        t if table_effects(t).is_some() => {}
        Type::List { a } | Type::Option { a } => given_sets(a, way, out),
        Type::Named { args, .. } => args.iter().flatten().for_each(|a| given_sets(a, Way::Either, out)),
        Type::Fn { params, ret, eff } => {
            if way != Way::Out && eff.iter().any(|e| is_eff_param(e)) {
                out.push(named(eff));
            }
            for e in eff.iter().filter(|e| is_local_eff(e)) {
                parse_local_eff(e).1.iter().for_each(|a| given_sets(a, Way::Either, out));
            }
            params.iter().for_each(|p| given_sets(p, way.back(), out));
            given_sets(ret, way, out);
        }
        _ => {}
    }
}

/// The local effects that a definition may handle.
struct Handled<'a> {
    type_def: &'a mut dyn FnMut(&str) -> Option<Arc<TypeDef>>,
    effects: BTreeSet<String>,
    /// Whether all it uses could be read.
    all_known: bool,
    /// The types looked into so far.
    seen: Vec<Type>,
}

impl Handled<'_> {
    /// Add those that a function of this signature may handle for a function it is given that also
    /// performs effects it doesn't know, as `catch` does for `fn() -> a / {Fail<e>, ..}`.
    fn by(&mut self, sig: &Type) {
        if let Type::Fn { params, ret, .. } = sig {
            params.iter().for_each(|p| self.walk(p));
            self.walk(ret);
        }
    }

    fn walk(&mut self, t: &Type) {
        match t {
            Type::List { a } | Type::Option { a } => self.walk(a),
            Type::Named { h, args: Some(args) } if table_effects(t).is_none() => {
                args.iter().for_each(|a| self.walk(a));
                if args.iter().any(|a| a.as_effects().is_some_and(|set| set.iter().any(|e| is_eff_param(e)))) {
                    self.look_into(t, h, args);
                }
            }
            Type::Fn { params, ret, eff } => {
                if eff.iter().any(|e| is_eff_param(e)) {
                    self.effects.extend(named(eff));
                }
                for e in eff.iter().filter(|e| is_local_eff(e)) {
                    parse_local_eff(e).1.iter().for_each(|a| self.walk(a));
                }
                params.iter().for_each(|p| self.walk(p));
                self.walk(ret);
            }
            _ => {}
        }
    }

    /// The functions in a type that takes effects may name more than those: in `type Setup<e> = {
    /// send: fn(Text) -> Unit / {Fail<Text>, e} }`, `Fail` shows only here.
    fn look_into(&mut self, t: &Type, h: &str, args: &[Type]) {
        if self.seen.contains(t) {
            return;
        }
        // A recursive type can come back as ever larger ones.
        let td = if self.seen.len() < 200 && !too_large(t) { (self.type_def)(h) } else { None };
        let Some(td) = td else {
            self.all_known = false;
            return;
        };
        self.seen.push(t.clone());
        FieldTypes::of(&td, h, args).all().for_each(|f| self.walk(f));
    }
}

/// Where a function crosses that the runtime can't reach to wrap.
#[derive(Debug, PartialEq)]
pub enum Unreachable {
    /// In a type argument of this effect: any handler of it may be given the function.
    Effect(String),
    /// Inside a value of this built-in type, which is not a plain record or variant.
    Type(Type),
}

/// The first such place in the signature of a definition with an edge.
pub fn unreachable(sig: &Type, type_def: &dyn Fn(&str) -> Option<Arc<TypeDef>>) -> Option<Unreachable> {
    let mut seen = Vec::new();
    unreachable_in(sig, type_def, &mut seen)
}

fn unreachable_in(t: &Type, type_def: &dyn Fn(&str) -> Option<Arc<TypeDef>>, seen: &mut Vec<Type>) -> Option<Unreachable> {
    match t {
        Type::List { a } | Type::Option { a } => unreachable_in(a, type_def, seen),
        Type::Fn { params, ret, eff } => {
            let holds = |e: &&String| is_local_eff(e) && parse_local_eff(e).1.iter().any(|a| Cross::of(a).is_some());
            if let Some(e) = eff.iter().find(holds) {
                return Some(Unreachable::Effect(e.clone()));
            }
            params.iter().chain([&**ret]).find_map(|p| unreachable_in(p, type_def, seen))
        }
        Type::Named { h, args: Some(args) } if Cross::of(t).is_some() => {
            // A recursive type comes back to itself, or to ever larger ones: enough is enough.
            if seen.contains(t) || seen.len() > 200 {
                return None;
            }
            if too_large(t) {
                return Some(Unreachable::Type(t.clone()));
            }
            seen.push(t.clone());
            let td = match builtin_typedef(h) {
                Some(td) if td.opaque.is_some() || td.trait_ || td.effect || (td.record.is_none() && td.variants.is_none()) => {
                    return Some(Unreachable::Type(t.clone()));
                }
                Some(td) => td.clone(),
                None => type_def(h)?,
            };
            let fields = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts));
            fields.map(|f| subst_params(&unself(f, h), args)).find_map(|f| unreachable_in(&f, type_def, seen))
        }
        _ => None,
    }
}
