//! One `Order` per type. Where code needs a type's `Eq`, `Order` or `Hash`, the checker takes the
//! type's own impl if it has one, and makes one from the type's structure if not. All code has
//! to come to the same one: a `std.Map` that is filled in one order can't be read in another. The
//! same goes for `Encode` and `Decode`, as one function reads the JSON that another wrote. So
//! once a type gets an impl of its own (or loses it), the code that used the other one is checked
//! again and follows, as the callers of anything that moves do. It makes no difference whether an
//! edit, another branch or a library brings the impl, or the code.

use crate::changes::Move;
use crate::env::{Env, Pending, PendingTables, impl_key};
use crate::index::Kind;
use crate::names::Came;
use crate::{CbResult, Codebase, NsMap};
use indexmap::IndexSet;
use shadow_core::ast::{Expr, ExprKind, TermDef, Type};
use shadow_lang::core::{is_builtin_typedef, left_out_of, map_expr, walk_derived, walk_expr, walk_type, written_type};
use shadow_lang::typecheck::{check_term, has_to_agree, values_depend_on};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The impls of types that all code has to agree on, by what each is for (`trait|head`).
pub(crate) type OwnImpls = HashMap<String, String>;

/// The types that hold one of some others, or are one, as far as this was asked.
struct Holders<'a> {
    cb: &'a Codebase,
    heads: HashSet<&'a str>,
    /// Types not to look into.
    closed: HashSet<String>,
    known: HashMap<String, bool>,
}

impl Holders<'_> {
    /// Is one of the heads anywhere in the structure of the type `h`?
    fn has(&mut self, h: &str) -> bool {
        if self.heads.contains(h) {
            return true;
        }
        if self.closed.contains(h) {
            return false;
        }
        if let Some(known) = self.known.get(h) {
            return *known;
        }
        self.known.insert(h.to_string(), false);
        let inside = self.cb.info(h).is_some_and(|i| i.deps.iter().any(|x| self.has(x)));
        self.known.insert(h.to_string(), inside);
        inside
    }

    /// May the code of `h` have a value of one of the heads, or of a type that holds one? It can be
    /// of a type the code names, or that the signature of something it uses names.
    fn met_by(&mut self, h: &str) -> bool {
        let named = |cb: &Codebase, h: &str| cb.info(h).map(|i| i.deps.clone()).unwrap_or_default();
        let mut used = named(self.cb, h);
        if let Some((cycle, _)) = h.rsplit_once('.') {
            // Those that refer to each other have each other's types too.
            used.extend((0..).map(|i| format!("{cycle}.{i}")).take_while(|x| self.cb.info(x).is_some()));
        }
        used.iter().any(|x| if self.cb.is_type_hash(x) { self.has(x) } else { named(self.cb, x).iter().any(|y| self.cb.is_type_hash(y) && self.has(y)) })
    }
}

impl Codebase {
    /// What `h` is an impl for, if all code has to agree on it.
    fn agreed(&self, h: &str) -> Option<String> {
        let d = self.term(h).filter(|d| d.impl_.as_ref().is_some_and(|im| has_to_agree(&im.trait_)))?;
        impl_key(&d)
    }

    /// The impls all code has to agree on among the definitions of `ns` that are loaded.
    pub(crate) fn own_impls(&self, ns: &NsMap) -> OwnImpls {
        ns.values().filter(|h| self.kind_of(h) == Some(Kind::Impl)).filter_map(|h| Some((self.agreed(h)?, h.clone()))).collect()
    }

    /// The types with an `Encode` of their own in `ns`, which is loaded, and what each is written as:
    /// `Text`, `Int`, `Bool` or some `Json`.
    pub fn written_types(&self, ns: &NsMap) -> HashMap<String, Type> {
        let own = self.own_impls(ns).into_iter();
        own.filter_map(|(k, h)| Some((k.strip_prefix("Encode|")?.to_string(), written_type(&*self.term(&h)?)))).collect()
    }

    fn holders<'a>(&'a self, keys: impl Iterator<Item = &'a String>) -> Holders<'a> {
        Holders { cb: self, heads: keys.filter_map(|k| Some(k.split_once('|')?.1)).collect(), closed: HashSet::new(), known: HashMap::new() }
    }

    /// Does a dictionary of `trait_` that comes from the structure of `ty` go by that of one of
    /// `keys` too, for the type or inside one that holds it? `inside` are the impls it has for
    /// types inside.
    pub(crate) fn goes_by_structure<'a>(&'a self, trait_: &str, ty: &Type, inside: &[Arc<TermDef>], keys: impl Iterator<Item = &'a String>) -> bool {
        let has: Vec<String> = inside.iter().filter_map(|d| impl_key(d)).collect();
        let mut holders = self.holders(keys.filter(|k| k.split_once('|').is_some_and(|(t, _)| t == trait_) && !has.contains(k)));
        holders.closed = inside.iter().filter_map(|d| for_every_use(d)).collect();
        let mut hit = false;
        walk_type(ty, &mut |t| hit = hit || matches!(t, Type::Named { h, .. } if holders.has(h)));
        hit
    }

    /// Does this code use the built-in impl of one of `keys`, for the type or inside one that
    /// holds it? Code that compares values or writes them as JSON may only seem to: it doesn't say
    /// of what types it does so by their structure (`left_out`), and another check of it does.
    fn on_built_in(&self, h: &str, d: &TermDef, keys: &HashSet<&String>) -> bool {
        self.may_go_by(h, d, keys) || self.says_built_in(d, keys)
    }

    /// May this code compare or write one of `keys` by its structure, where nothing says so?
    fn may_go_by(&self, h: &str, d: &TermDef, keys: &HashSet<&String>) -> bool {
        let left = left_out(d);
        let mut holders = self.holders(keys.iter().copied().filter(|k| left.iter().any(|t| is_for(k, t))));
        !holders.heads.is_empty() && holders.met_by(h)
    }

    /// Does this code say that it uses the built-in impl of one of `keys`?
    fn says_built_in(&self, d: &TermDef, keys: &HashSet<&String>) -> bool {
        let mut hit = false;
        walk_derived(&d.body, &mut |trait_, ty, parts| {
            if !hit {
                let inside = parts.impls.iter().filter_map(|i| if let ExprKind::Ref { h, .. } = &i.k { self.term(h) } else { None });
                hit = self.goes_by_structure(trait_, ty, &inside.collect::<Vec<_>>(), keys.iter().copied());
            }
        });
        hit
    }

    /// A definition of `ns` that uses the `Eq`, `Order` or `Hash` of one of `types`, and not the one
    /// that `exports` (a library's definitions) would give it: its name, the trait and the type. What
    /// `ns` pins is left out, and all of `ns` has to be loaded. How each writes a type as JSON is
    /// between it and who reads that. An impl of a trait that `exports` doesn't know, for one of
    /// their types, can only come from the trait's side: they have none that it could differ from.
    pub fn on_other_impl<'a>(&self, ns: &NsMap, types: &HashSet<&str>, exports: impl Iterator<Item = &'a String>) -> Option<(String, String, String)> {
        let exports: HashSet<&String> = exports.collect();
        let of_types = |k: &str| k.split_once('|').is_some_and(|(t, h)| values_depend_on(t) && types.contains(h));
        let known = |k: &str| k.split_once('|').is_some_and(|(t, _)| !self.is_type_hash(t) || exports.iter().any(|h| *h == t));
        let theirs: OwnImpls = exports.iter().filter_map(|h| Some((self.agreed(h)?, (*h).clone()))).filter(|(k, _)| of_types(k)).collect();
        let find = |of: &dyn Fn(&HashSet<&String>) -> bool| theirs.keys().find(|k| of(&HashSet::from([*k]))).cloned();
        ns.iter().filter(|(n, _)| !self.is_pinned(ns, n)).find_map(|(n, h)| {
            let d = self.term(h)?;
            let written = self.info(h).into_iter().flat_map(|i| i.deps.clone()).filter_map(|x| Some((self.agreed(&x)?, x)));
            let stray = written.filter(|(k, x)| of_types(k) && theirs.get(k).map_or_else(|| known(k), |own| own != x)).map(|(k, _)| k).next();
            let key = stray.or_else(|| find(&|k| self.says_built_in(&d, k))).or_else(|| {
                let may = find(&|k| self.may_go_by(h, &d, k))?;
                // Only a check says which types it compares by their structure. Code of an earlier
                // version may not pass: that compared all types so.
                let env = (Pending::default(), PendingTables::default());
                match check_term(n, &by_hash(h, &d), self.kind_of(h) == Some(Kind::Test), &Env::new(self, ns, &env.0, &env.1)) {
                    Ok(r) => find(&|k| r.plain.iter().any(|(trait_, ty, _)| self.goes_by_structure(trait_, ty, &[], k.iter().copied()))),
                    Err(_) => Some(may),
                }
            })?;
            let (trait_, ty) = key.split_once('|')?;
            Some((n.clone(), trait_.to_string(), ty.to_string()))
        })
    }

    /// The terms of `terms` (name, hash) that have to be checked again now that a type has another
    /// impl than before, or has one, or has none any more. `came` says which of them were
    /// written elsewhere, so may use an impl that `ns` never had.
    pub(crate) async fn on_other_impls<'a>(
        &mut self,
        terms: &[(&'a String, &'a String)],
        before: &OwnImpls,
        now: &OwnImpls,
        came: &(dyn Fn(&str) -> bool + Send + Sync),
    ) -> CbResult<IndexSet<String>> {
        let new: HashSet<&String> = now.keys().filter(|k| !before.contains_key(*k)).collect();
        let all: HashSet<&String> = now.keys().collect();
        let old: HashSet<&String> = before.iter().filter(|(k, h)| now.get(*k) != Some(h)).map(|(_, h)| h).collect();
        let terms: Vec<(&String, &String)> = terms.iter().copied().filter(|(n, _)| !new.is_empty() || !old.is_empty() || came(n)).collect();
        // Which of the definitions that code from elsewhere uses are impls: some may have no name here.
        let used = terms.iter().filter(|(n, _)| came(n)).filter_map(|(_, h)| self.info(h)).flat_map(|i| i.deps.clone());
        let unread: IndexSet<String> = used.filter(|x| self.term(x).is_none() && self.kind_of(x).is_none_or(|k| k == Kind::Impl)).collect();
        self.load_shallow(unread).await?;
        let near: Vec<(&String, &String)> = {
            let (mut of_new, mut of_all) = (self.holders(new.iter().copied()), self.holders(all.iter().copied()));
            // Code may go by one of these and not say so.
            let quiet = |keys: &HashSet<&String>| keys.iter().any(|k| LEFT_OUT.iter().any(|t| is_for(k, t)));
            let (new_quiet, any_quiet) = (quiet(&new), quiet(&all));
            let mut near = |n: &str, h: &str| {
                let (holders, quiet) = if came(n) { (&mut of_all, any_quiet) } else { (&mut of_new, new_quiet) };
                self.info(h).is_some_and(|i| {
                    i.deps.iter().any(|x| old.contains(x) || self.is_type_hash(x) && holders.has(x) || came(n) && self.kind_of(x) == Some(Kind::Impl))
                }) || quiet && holders.met_by(h)
            };
            terms.into_iter().filter(|(n, h)| near(n, h)).collect()
        };
        self.load_shallow(near.iter().map(|(_, h)| h)).await?;
        let apart = |n: &str, h: &str| {
            let stray = |x: &String| old.contains(x) || came(n) && self.agreed(x).is_some_and(|k| now.get(&k) != Some(x));
            self.info(h).is_some_and(|i| i.deps.iter().any(stray)) || self.term(h).is_some_and(|d| self.on_built_in(h, &d, if came(n) { &all } else { &new }))
        };
        Ok(near.into_iter().filter(|(n, h)| apart(n, h)).map(|(n, _)| n.clone()).collect())
    }

    /// Whether a change that leaves everything else as it is (see `settled` in changes.rs) may
    /// still leave code on another impl than the rest: it brings an impl or takes one away, or
    /// it brings code that was checked where a type had another one than here.
    pub(crate) async fn moves_impls(&mut self, ns: &NsMap, applied: &[&Move], came: &Came) -> CbResult<bool> {
        let moved = applied.iter().filter_map(|m| match m {
            Move::Add { hash, .. } | Move::Delete { hash, .. } => Some(hash),
            Move::Move { .. } | Move::Rename { .. } | Move::Open { .. } | Move::Close { .. } => None,
        });
        let gone = came.uses.iter().filter(|(_, n)| !ns.contains_key(*n)).map(|(h, _)| h);
        let impls: Vec<&String> = moved.chain(gone).collect();
        self.load_shallow(&impls).await?;
        if impls.iter().any(|h| self.agreed(h).is_some()) {
            return Ok(true);
        }
        let code: Vec<(&String, Arc<TermDef>)> = came.defs.iter().filter_map(|n| ns.get(n)).filter_map(|h| Some((h, self.term(h)?))).collect();
        if !code.iter().any(|(_, d)| needs_built_in(d) || !left_out(d).is_empty()) {
            return Ok(false);
        }
        if !self.load_partial(ns, &[]).await? {
            self.load_ns(ns).await?;
        }
        let own = self.own_impls(ns);
        let keys: HashSet<&String> = own.keys().collect();
        Ok(code.iter().any(|(h, d)| self.on_built_in(h, d, &keys)))
    }
}

/// The type an impl is for, if it is for every use of that type.
fn for_every_use(d: &TermDef) -> Option<String> {
    let Type::Fn { ret, .. } = &d.sig else { return None };
    let Type::Named { args: Some(of), .. } = &**ret else { return None };
    let Some(Type::Named { h, args }) = of.first() else { return None };
    let mut seen = HashSet::new();
    args.iter().flatten().all(|a| matches!(a, Type::Param { i } if seen.insert(*i))).then(|| h.clone())
}

/// The definition `h`, with what it says of the others in its cycle by their hashes instead of
/// their places in it: to check it again.
pub fn by_hash(h: &str, d: &TermDef) -> TermDef {
    let mut d = d.clone();
    if let Some((cycle, _)) = h.rsplit_once('.') {
        d.body = map_expr(d.body, &mut |e| match e.k {
            ExprKind::CRef { i, d } => Expr { k: ExprKind::Ref { h: format!("{cycle}.{i}"), d }, span: e.span },
            k => Expr { k, span: e.span },
        });
    }
    d
}

/// The traits that code may go by without saying so (`left_out`).
const LEFT_OUT: [&str; 2] = ["Encode", "Eq"];

/// The traits that this code goes by where it doesn't say of what type: `Encode` if it writes a
/// value as JSON by the structure of its type, and `Eq` if it compares two by theirs. Naming a
/// handler for a route may do the first, as what the handler returns may be answered so.
fn left_out(d: &TermDef) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    walk_expr(&d.body, &mut |e| {
        if let ExprKind::Builtin { name, d: None } = &e.k {
            out.extend(left_out_of(name));
        }
    });
    walk_derived(&d.body, &mut |trait_, _, _| out.extend((trait_ == "Handler").then_some("Encode")));
    out
}

/// Is this the key of an impl of `trait_` (see [`OwnImpls`])?
fn is_for(key: &str, trait_: &str) -> bool {
    key.split_once('|').is_some_and(|(t, _)| t == trait_)
}

/// Does this code use the built-in impl of a type that could have its own?
fn needs_built_in(d: &TermDef) -> bool {
    let mut hit = false;
    walk_expr(&d.body, &mut |e| {
        if let ExprKind::Derive { trait_, ty, .. } = &e.k
            && has_to_agree(trait_)
        {
            walk_type(ty, &mut |t| hit |= matches!(t, Type::Named { h, .. } if !is_builtin_typedef(h)));
        }
    });
    hit
}
