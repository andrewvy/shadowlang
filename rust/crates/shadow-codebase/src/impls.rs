//! Which impl code goes by.
//!
//! One `Order` per type. Where code needs a type's `Eq`, `Order` or `Hash`, the checker takes the
//! type's own impl if it has one, and makes one from the type's structure if not. All code has
//! to come to the same one: a `std.Map` that is filled in one order can't be read in another. The
//! same goes for `Encode` and `Decode`, as one function reads the JSON that another wrote, and for
//! what goes in and out of an app (`Form`, `Extract`, `Respond`), as a route goes by the impls that
//! are there when it is promoted. And the same text gives the same code whenever it was saved, also
//! where it only shows a value. So once a type gets an impl of its own of any trait (or loses it),
//! the code that used the other one is checked again and follows, as the callers of anything that
//! moves do. It makes no difference whether an edit, another branch or a library brings the impl, or
//! the code. An impl can be for one use of a generic type alone, such as `Box<Int>`. One that comes
//! to be for more of them, or for others, moves the code about those.
//!
//! An impl that can't follow its type to a new version is left behind. Until it is changed or
//! deleted, nothing goes by the type's structure in its place ([`LeftBehind`]).
//!
//! A type can have several of one trait all the same. An app shows a library's type in its own way,
//! and a later release of the library brings an impl too. The one from farthest away counts
//! ([`Whose`]): whoever wrote it knew the type and the trait, and found none there. So what works
//! goes on as it is, whatever a library brings later. Two from equally far away are refused
//! (S0322), and so is an `Eq`, `Order` or `Hash` for a library's type from outside (S0323), as
//! the library's code has to agree on it.

use crate::changes::Move;
use crate::env::{Env, NsNames, Pending, PendingTables, chosen_impls, impl_key};
use crate::index::Kind;
use crate::names::{Came, Refs, Renamed, TableNames, is_gone_name};
use crate::rules::tables_by_name;
use crate::{CbResult, Codebase, NsMap, err_with, obj};
use indexmap::map::Entry;
use indexmap::{IndexMap, IndexSet};
use serde_json::json;
use shadow_core::ast::{Def, Expr, ExprKind, TermDef, Type, plain_name};
use shadow_core::error::{DiagParts, Help, Span};
use shadow_lang::core::{DerivedDict, by_hash, is_builtin_typedef, left_out_of, walk_derived, walk_expr, walk_type, written_type};
use shadow_lang::lint::Finding;
use shadow_lang::print::Names;
use shadow_lang::typecheck::{check_term, impl_head, only_from_its_library, values_depend_on};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The impls of types that code goes by, by what each is for (`trait|head`).
pub(crate) type OwnImpls = HashMap<String, OwnImpl>;

/// An impl that code goes by.
pub(crate) struct OwnImpl {
    /// Its hash. None if an edit is about to write it.
    pub hash: Option<String>,
    /// The type that it is for: every `Box<a>`, or `Box<Int>` alone.
    pub of: Type,
}

impl OwnImpl {
    /// Is this for all that an impl for `of` is for, which is one for the same type?
    fn covers(&self, of: &Type) -> bool {
        for_every_use(&self.of).is_some() || self.of == *of
    }
}

/// What an impl is for (`trait|head`), and the type as it names it.
pub(crate) type ImplFor = (String, Type);

/// The impls of a codebase's own that are still for an earlier version of their type or their trait:
/// what each would be for by now (`trait|head`), and its name.
pub struct LeftBehind(IndexMap<String, String>);

/// Whose an impl is. The first of these that has one counts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Whose {
    /// This codebase's own.
    Own,
    /// A library's that has neither the type nor the trait.
    Between,
    /// The library's that has the type or the trait.
    Theirs,
}

/// The impl that code goes by, of those of one trait for one type.
pub(crate) struct Chosen<'n, T> {
    pub name: &'n str,
    pub what: T,
    /// Those it takes the place of.
    pub over: Vec<&'n str>,
    /// Another one, from equally far away.
    pub rival: Option<&'n str>,
}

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
    /// Whose the impl `name` of `ns` for `key` (`trait|head`) is.
    fn whose(&self, ns: &NsMap, name: &str, key: &str) -> Whose {
        if !self.is_pinned(ns, name) {
            return Whose::Own;
        }
        let has = |h: &str| ns.iter().any(|(n, x)| x == h && alias_of(n) == alias_of(name));
        if key.split('|').any(has) { Whose::Theirs } else { Whose::Between }
    }

    /// The impl that the code of `ns` goes by for each trait and type, among `impls`: the name of
    /// each, and what it is for (`trait|head`).
    pub(crate) fn choose<'n, T>(&self, ns: &NsMap, impls: impl Iterator<Item = (&'n str, String, T)>) -> IndexMap<String, Chosen<'n, T>> {
        let mut out: IndexMap<String, Chosen<'n, T>> = IndexMap::new();
        for (name, key, what) in impls {
            let e = match out.entry(key) {
                Entry::Occupied(e) => e,
                Entry::Vacant(e) => {
                    e.insert(Chosen { name, what, over: vec![], rival: None });
                    continue;
                }
            };
            let (whose, before) = (self.whose(ns, name, e.key()), self.whose(ns, e.get().name, e.key()));
            let c = e.into_mut();
            match whose.cmp(&before) {
                Ordering::Greater => c.over.push(name),
                // A release that is pinned twice has one impl.
                Ordering::Equal if whose != Whose::Own && ns.get(name) == ns.get(c.name) => {}
                Ordering::Equal => {
                    c.over.extend(c.rival.replace(c.name));
                    (c.name, c.what) = (name, what);
                }
                Ordering::Less => {
                    c.over.extend(c.rival.take());
                    c.over.push(c.name);
                    (c.name, c.what) = (name, what);
                }
            }
        }
        out
    }

    /// Refuse two impls of one trait for one type that count as much as each other (S0322).
    pub(crate) fn one_each<T>(&self, ns: &NsMap, chosen: &IndexMap<String, Chosen<T>>) -> CbResult<()> {
        let Some((key, name, rival)) = chosen.iter().find_map(|(k, c)| Some((k, c.name, c.rival?))) else { return Ok(()) };
        let of = key.split_once('|').filter(|_| self.is_pinned(ns, name));
        let help = match of {
            Some((trait_, _)) if only_from_its_library(trait_) => format!("pin only one of the two: `{}` or `{}`", alias_of(rival), alias_of(name)),
            Some((trait_, head)) => {
                let names = NsNames::new(self, ns, &[]);
                let called = |h: &str| names.type_(h).unwrap_or_else(|| h.to_string());
                format!("write one here, and it takes the place of both: `impl {}<{}> {{ ... }}`", called(trait_), called(head))
            }
            // A `Column` can't have a name.
            None if is_for(key, "Column") => "delete one".to_string(),
            None => format!("delete one, or name one and pass it with `using`: `impl {}Alt: ...`", alias_of(name).to_lowercase()),
        };
        Err(err_with(
            "check",
            format!("two impls of the same trait for one type: `{rival}` and `{name}`"),
            obj(&[("def", json!(name))]),
            DiagParts::default().id("S0322").label("a second canonical impl").help(vec![Help::msg(help)]),
        ))
    }

    /// `shadowed_impl`: where one takes the place of another, if either is `news`. `at` says where a
    /// definition is in the source.
    pub(crate) fn shadowed<T>(
        &self,
        ns: &NsMap,
        chosen: &IndexMap<String, Chosen<T>>,
        news: &dyn Fn(&str) -> bool,
        at: &dyn Fn(&str) -> Option<Span>,
    ) -> Vec<(String, Finding)> {
        let found = chosen.values().filter(|c| !c.over.is_empty() && (news(c.name) || c.over.iter().any(|n| news(n))));
        let tell = |c: &Chosen<T>| {
            let over = c.over.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(" and ");
            let help = if self.is_pinned(ns, c.name) {
                "to choose for yourself, write an impl here: it takes the place of both".to_string()
            } else {
                format!("to go by the library's, delete this one: `shadow delete {}`", c.name)
            };
            let f = Finding::make("shadowed_impl", format!("`{}` takes the place of {over}", c.name), at(c.name), "the code here goes by this one");
            (c.name.to_string(), f.with_help(Help::msg(help)))
        };
        found.map(tell).collect()
    }

    /// The impls of `ns`, which is loaded, that take the place of a library's.
    pub fn shadowing(&self, ns: &NsMap) -> HashSet<String> {
        let nothing = Pending::new();
        let chosen = chosen_impls(self, ns, ns.iter(), &nothing);
        chosen.into_values().filter(|c| !c.over.is_empty()).map(|c| c.name.to_string()).collect()
    }

    /// What `h` is an impl for (`trait|head`), if it is one that code goes by without naming it.
    pub(crate) fn impl_for(&self, h: &str) -> Option<String> {
        impl_key(&*self.term(h)?)
    }

    /// The impls that the definition at `h` goes by, as far as they are loaded.
    pub(crate) fn impls_used(&self, h: &str) -> Vec<String> {
        let used = self.info(h).into_iter().flat_map(|i| i.deps.clone()).chain(self.members_used(h));
        used.filter(|x| self.kind_of(x) == Some(Kind::Impl)).collect()
    }

    /// Load the impls that these definitions go by, also those that no name has any more.
    pub(crate) async fn load_impls_used(&mut self, hashes: Vec<&String>) -> CbResult<()> {
        let used = hashes.into_iter().filter_map(|h| self.info(h)).flat_map(|i| i.deps.clone());
        let unread: IndexSet<String> = used.filter(|x| self.term(x).is_none() && self.kind_of(x).is_none_or(|k| k == Kind::Impl)).collect();
        self.load_shallow(unread).await
    }

    /// The impls that code goes by among the definitions of `ns` that are loaded.
    pub(crate) fn own_impls(&self, ns: &NsMap) -> OwnImpls {
        let impls = ns.iter().filter(|(_, h)| self.kind_of(h) == Some(Kind::Impl));
        let chosen = self.choose(ns, impls.filter_map(|(n, h)| Some((n.as_str(), self.impl_for(h)?, h))));
        let own = |h: &String| Some(OwnImpl { hash: Some(h.clone()), of: impl_head(&*self.term(h)?)?.clone() });
        chosen.into_iter().filter_map(|(k, c)| Some((k, own(c.what)?))).collect()
    }

    /// The types with an `Encode` of their own in `ns`, which is loaded, and what each is written as:
    /// `Text`, `Int`, `Bool` or some `Json`.
    pub fn written_types(&self, ns: &NsMap) -> HashMap<String, Type> {
        let own = self.own_impls(ns).into_iter();
        own.filter_map(|(k, i)| Some((k.strip_prefix("Encode|")?.to_string(), written_type(&*self.term(&i.hash?)?)))).collect()
    }

    fn holders<'a>(&'a self, keys: impl Iterator<Item = &'a String>) -> Holders<'a> {
        Holders { cb: self, heads: keys.filter_map(|k| Some(k.split_once('|')?.1)).collect(), closed: HashSet::new(), known: HashMap::new() }
    }

    /// Does a dictionary of `trait_` that comes from the structure of `ty` go by that of one of
    /// `keys` too, for the type or inside one that holds it? `inside` are the impls it has for
    /// types inside.
    pub(crate) fn goes_by_structure<'a>(&'a self, trait_: &str, ty: &Type, inside: &[Arc<TermDef>], keys: impl Iterator<Item = &'a String>) -> bool {
        let has: Vec<String> = inside.iter().filter_map(|d| impl_key(d)).collect();
        // A form is a record that is read in its own way, with fields that are read as in JSON.
        let by = |h: &str| if trait_ == "Form" && !matches!(ty, Type::Named { h: whole, .. } if whole == h) { "Decode" } else { trait_ };
        let mut holders = self.holders(keys.filter(|k| k.split_once('|').is_some_and(|(t, h)| t == by(h)) && !has.contains(k)));
        if matches!(trait_, "Respond" | "Extract") {
            // How a value is answered or taken from a request says nothing of one that holds it.
            return matches!(ty, Type::Named { h, .. } if holders.heads.contains(h.as_str()));
        }
        holders.closed = inside.iter().filter_map(|d| for_every_use(impl_head(d)?)).collect();
        let mut hit = false;
        walk_type(ty, &mut |t| hit = hit || matches!(t, Type::Named { h, .. } if holders.has(h)));
        hit
    }

    /// Does this code use the built-in impl of one of `keys`, for the type or inside one that
    /// holds it? Code that compares values or writes them as JSON may only seem to: it doesn't say
    /// of what types it does so by their structure (`left_out`), and another check of it does.
    pub(crate) fn on_built_in(&self, h: &str, d: &TermDef, keys: &HashSet<&String>) -> bool {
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
    /// One that `ns` wrote itself for a trait that isn't built in takes the place of theirs there.
    pub fn on_other_impl<'a>(&self, ns: &NsMap, types: &HashSet<&str>, exports: impl Iterator<Item = &'a String>) -> Option<(String, String, String)> {
        let exports: HashSet<&String> = exports.collect();
        let of_types = |k: &str| k.split_once('|').is_some_and(|(t, h)| values_depend_on(t) && types.contains(h));
        let known = |k: &str| k.split_once('|').is_some_and(|(t, _)| !self.is_type_hash(t) || exports.iter().any(|h| *h == t));
        let theirs: HashMap<String, String> = exports.iter().filter_map(|h| Some((self.impl_for(h)?, (*h).clone()))).filter(|(k, _)| of_types(k)).collect();
        let find = |of: &dyn Fn(&HashSet<&String>) -> bool| theirs.keys().find(|k| of(&HashSet::from([*k]))).cloned();
        let own: HashSet<&String> = ns.iter().filter(|(n, h)| self.kind_of(h) == Some(Kind::Impl) && !self.is_pinned(ns, n)).map(|(_, h)| h).collect();
        let free = |k: &str, x: &String| own.contains(x) && k.split_once('|').is_some_and(|(t, _)| !only_from_its_library(t));
        let tables = TableNames::new(self, ns);
        ns.iter().filter(|(n, _)| !self.is_pinned(ns, n)).find_map(|(n, h)| {
            let d = self.code(h)?;
            let written = self.info(h).into_iter().flat_map(|i| i.deps.clone()).filter_map(|x| Some((self.impl_for(&x)?, x)));
            let mut stray = written.filter(|(k, x)| of_types(k) && !free(k, x)).filter(|(k, x)| theirs.get(k).map_or_else(|| known(k), |own| own != x));
            let stray = stray.next().map(|(k, _)| k);
            let key = stray.or_else(|| find(&|k| self.says_built_in(&d, k))).or_else(|| {
                let may = find(&|k| self.may_go_by(h, &d, k))?;
                // Only a check says which types it compares by their structure. Code of an earlier
                // version may not pass: that compared all types so.
                let env = (Pending::default(), PendingTables::default());
                let d = tables_by_name(by_hash(h, &d), &|made| tables.of(made).first().cloned());
                match check_term(n, &d, self.kind_of(h) == Some(Kind::Test), &Env::new(self, ns, &env.0, &env.1).for_saved(true)) {
                    Ok(r) => find(&|k| r.plain.iter().any(|(trait_, ty, _)| self.goes_by_structure(trait_, ty, &[], k.iter().copied()))),
                    Err(_) => Some(may),
                }
            })?;
            let (trait_, ty) = key.split_once('|')?;
            Some((n.clone(), trait_.to_string(), ty.to_string()))
        })
    }

    /// The terms of `terms` (name, hash) that have to be checked again now that a type has another
    /// impl than before, or has one, also for more uses of it than before, or has none any more.
    /// `came` says which of them were written elsewhere, so may use an impl that `ns` never had.
    pub(crate) async fn on_other_impls<'a>(
        &mut self,
        terms: &[(&'a String, &'a String)],
        before: &OwnImpls,
        now: &OwnImpls,
        came: &(dyn Fn(&str) -> bool + Send + Sync),
    ) -> CbResult<IndexSet<String>> {
        let new: HashSet<&String> = now.iter().filter(|(k, i)| before.get(*k).is_none_or(|was| !was.covers(&i.of))).map(|(k, _)| k).collect();
        let all: HashSet<&String> = now.keys().collect();
        let hash_now = |k: &String| now.get(k).and_then(|i| i.hash.as_ref());
        let old: HashSet<&String> = before.iter().filter(|(k, i)| hash_now(k) != i.hash.as_ref()).filter_map(|(_, i)| i.hash.as_ref()).collect();
        let terms: Vec<(&String, &String)> = terms.iter().copied().filter(|(n, _)| !new.is_empty() || !old.is_empty() || came(n)).collect();
        // Which of the definitions that this code uses are impls: some may have no name here. Code from
        // elsewhere may use them, and code whose type has had none since then.
        let mut unread: IndexSet<String> = IndexSet::new();
        for (n, h) in &terms {
            let may = |x: &&String| match self.kind_of(x) {
                Some(kind) => came(n) && kind == Kind::Impl && self.term(x).is_none(),
                None => came(n) || !new.is_empty(),
            };
            unread.extend(self.info(h).into_iter().flat_map(|i| i.deps.iter().filter(may).cloned().collect::<Vec<_>>()));
        }
        self.load_shallow(unread).await?;
        // Is `x`, which `n` uses, an impl other than the one that counts?
        let stray =
            |cb: &Codebase, n: &str, x: &String| old.contains(x) || cb.impl_for(x).is_some_and(|k| (came(n) || new.contains(&k)) && hash_now(&k) != Some(x));
        let near: Vec<(&String, &String)> = {
            let (mut of_new, mut of_all) = (self.holders(new.iter().copied()), self.holders(all.iter().copied()));
            // Code may go by one of these and not say so.
            let quiet = |keys: &HashSet<&String>| keys.iter().any(|k| LEFT_OUT.iter().any(|t| is_for(k, t)));
            let (new_quiet, any_quiet) = (quiet(&new), quiet(&all));
            let mut near = |n: &str, h: &str| {
                let (holders, quiet) = if came(n) { (&mut of_all, any_quiet) } else { (&mut of_new, new_quiet) };
                self.info(h).is_some_and(|i| i.deps.iter().any(|x| self.is_type_hash(x) && holders.has(x) || stray(self, n, x))) || quiet && holders.met_by(h)
            };
            terms.into_iter().filter(|(n, h)| near(n, h)).collect()
        };
        self.load_shallow(near.iter().map(|(_, h)| h)).await?;
        let apart = |n: &str, h: &str| {
            self.info(h).is_some_and(|i| i.deps.iter().any(|x| stray(self, n, x)))
                || self.code(h).is_some_and(|d| self.on_built_in(h, &d, if came(n) { &all } else { &new }))
        };
        Ok(near.into_iter().filter(|(n, h)| apart(n, h)).map(|(n, _)| n.clone()).collect())
    }

    /// The impls of `ns`, which is loaded, that were left behind.
    pub fn left_behind(&self, ns: &NsMap) -> LeftBehind {
        let refs = Refs::new(self.naming(ns), Renamed::default(), Came::default());
        let impls = ns.iter().filter(|(n, h)| self.kind_of(h) == Some(Kind::Impl) && !self.is_pinned(ns, n));
        LeftBehind(impls.filter_map(|(n, h)| Some((self.outdated(ns, &refs, n, &*self.term(h)?)?, n.clone()))).collect())
    }

    /// The impl of `left` that would count for the `trait_` of a `ty`, where what is there now, the
    /// dictionary `d` or nothing, goes by the type's structure or by a library's impl.
    pub fn passed_over<'l>(&self, left: &'l LeftBehind, trait_: &str, ty: &Type, d: Option<&Expr>) -> Option<&'l String> {
        let instead = |trait_: &str, ty: &Type, inside: &[Arc<TermDef>]| {
            left.0.iter().find(|(key, _)| self.goes_by_structure(trait_, ty, inside, std::iter::once(*key))).map(|(_, n)| n)
        };
        let Some(d) = d else { return instead(trait_, ty, &[]) };
        let mut found = None;
        walk_expr(d, &mut |e| {
            let by = match &e.k {
                ExprKind::Derive { trait_, ty, d } => {
                    let term = |i: &Expr| if let ExprKind::Ref { h, .. } = &i.k { self.term(h) } else { None };
                    instead(trait_, ty, &DerivedDict::of(d).impls.iter().filter_map(term).collect::<Vec<_>>())
                }
                ExprKind::Ref { h, .. } => self.term(h).and_then(|d| left.0.get(&impl_key(&d)?)),
                _ => None,
            };
            found = found.or(by);
        });
        found
    }

    /// What the impl `d`, called `n`, would be for if it was for the trait and the type that have
    /// the names now of the two that it is for. None if it is.
    pub(crate) fn outdated(&self, ns: &NsMap, refs: &Refs, n: &str, d: &TermDef) -> Option<String> {
        let key = impl_key(d)?;
        let (trait_, head) = key.split_once('|')?;
        let now = format!("{}|{}", self.by_now(ns, refs, n, trait_), self.by_now(ns, refs, n, head));
        (now != key).then_some(now)
    }

    /// What the trait or the type `h`, which the impl `n` is for, is by now.
    fn by_now<'b>(&self, ns: &'b NsMap, refs: &Refs, n: &str, h: &'b str) -> &'b str {
        if !self.is_type_hash(h) {
            return h;
        }
        let called = refs.called(n, h);
        if let Some(now) = called.iter().flatten().find_map(|w| ns.get(w)).filter(|now| self.is_type_hash(now)) {
            return now;
        }
        // It is gone, and what has its name is something else.
        if called.iter().flatten().any(|w| is_gone_name(w) && ns.contains_key(plain_name(w))) {
            return h;
        }
        if ns.values().any(|x| x == h) {
            return h;
        }
        // It was left behind by an earlier edit, and nothing says what the type was called then.
        let made = |h: &str| match self.try_def(h).as_deref() {
            Some(Def::Type(t)) => Some(plain_name(&t.name).to_string()),
            _ => None,
        };
        let was = made(h);
        let like: Vec<(&String, &String)> = ns.iter().filter(|(_, x)| was.is_some() && made(x) == was).collect();
        let named = |w: &str| n.strip_suffix(w).is_some_and(|rest| rest.ends_with('.'));
        match like[..] {
            [(_, now)] => now,
            _ => like.iter().filter(|(w, _)| named(w)).max_by_key(|(w, _)| w.len()).map_or(h, |(_, now)| now),
        }
    }

    /// The terms of `terms` (name, hash) that were written with an impl which `ns` has no more: they
    /// go by the one that is left, or by the structure of the type.
    pub(crate) async fn on_gone_impls(&mut self, ns: &NsMap, terms: &[(&String, &String)], refs: &Refs<'_>) -> CbResult<IndexSet<String>> {
        let is_impl = |cb: &Codebase, h: &str| cb.kind_of(h) == Some(Kind::Impl);
        let gone: HashSet<&str> = refs.gone(ns).filter(|(_, h)| is_impl(self, h)).map(|(_, h)| h).collect();
        if gone.is_empty() && !refs.any_came() {
            return Ok(IndexSet::new());
        }
        self.load_members(ns, &gone).await?;
        let by_gone = |n: &str, h: &str| {
            let used = self.info(h).into_iter().flat_map(|i| i.deps.clone()).chain(self.members_used(h));
            let mut used = used.filter(|x| gone.contains(x.as_str()) || refs.came(n) && is_impl(self, x));
            used.any(|x| refs.called(n, &x).iter().flatten().any(|w| !ns.contains_key(w)))
        };
        Ok(terms.iter().filter(|(n, h)| by_gone(n, h)).map(|(n, _)| n.to_string()).collect())
    }

    /// Whether a change that leaves everything else as it is (see `settled` in changes.rs) may
    /// still leave code on another impl than the rest: it brings an impl or takes one away, or
    /// it brings code that was checked where a type had another one than here. Or code that was left
    /// behind (see [`crate::behind`]) may fit with it.
    ///
    /// What came and went is what the names held `before` and hold in `ns`. A move that changes an
    /// impl brings it too, where the branch had deleted it.
    pub(crate) async fn moves_impls(&mut self, before: &NsMap, ns: &NsMap, applied: &[&Move], came: &Came) -> CbResult<bool> {
        let named: IndexSet<&str> = applied.iter().flat_map(|m| m.names()).collect();
        let held = |by: &NsMap| named.iter().filter_map(|n| by.get(*n)).cloned().collect::<IndexSet<String>>();
        let (was, is) = (held(before), held(ns));
        let new: Vec<&String> = is.difference(&was).collect();
        let mut gone: Vec<&String> = was.difference(&is).collect();
        gone.extend(came.calls.values().flatten().filter(|(_, c)| c.names().iter().any(|n| !ns.contains_key(n))).map(|(h, _)| h));
        self.load_shallow(new.iter().chain(&gone)).await?;
        let is_impl = |h: &&String| self.kind_of(h) == Some(Kind::Impl);
        if new.iter().any(|h| self.impl_for(h).is_some()) || gone.iter().any(is_impl) {
            return Ok(true);
        }
        let opens = applied.iter().any(|m| matches!(m, Move::Open { .. } | Move::Close { .. }));
        if !ns.written().is_empty() && (opens || new.iter().any(is_impl)) {
            return Ok(true);
        }
        let code: Vec<(&String, Arc<TermDef>)> = came.calls.keys().filter_map(|n| ns.get(n)).filter_map(|h| Some((h, self.code(h)?))).collect();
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

/// What comes before the first dot of a name: the library's alias, if it is one's.
fn alias_of(name: &str) -> &str {
    name.split_once('.').map_or(name, |(alias, _)| alias)
}

/// The type that an impl for `of` is for, if it is for every use of that type.
fn for_every_use(of: &Type) -> Option<String> {
    let Type::Named { h, args } = of else { return None };
    let mut seen = HashSet::new();
    args.iter().flatten().all(|a| matches!(a, Type::Param { i } if seen.insert(*i))).then(|| h.clone())
}

/// The traits that code may go by without saying so (`left_out`).
const LEFT_OUT: [&str; 4] = ["Encode", "Eq", "Respond", "Extract"];

/// The traits by which naming a handler for a route goes: for what the handler returns, and for what
/// it takes.
const HANDLED: [&str; 3] = ["Encode", "Respond", "Extract"];

/// The traits that this code goes by where it doesn't say of what type: `Encode` if it writes a
/// value as JSON by the structure of its type, `Eq` if it compares two by theirs, and
/// [`HANDLED`] if it names a handler.
fn left_out(d: &TermDef) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    walk_expr(&d.body, &mut |e| {
        if let ExprKind::Builtin { name, d: None } = &e.k {
            out.extend(left_out_of(name));
        }
    });
    walk_derived(&d.body, &mut |trait_, _, _| out.extend(HANDLED.iter().filter(|_| trait_ == "Handler")));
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
        if let ExprKind::Derive { ty, .. } = &e.k {
            walk_type(ty, &mut |t| hit |= matches!(t, Type::Named { h, .. } if !is_builtin_typedef(h)));
        }
    });
    hit
}
