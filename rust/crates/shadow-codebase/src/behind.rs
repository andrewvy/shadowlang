//! Code that was left on an older version of something, and when it goes on.
//!
//! What doesn't check with what an edit or a merge brings stays as it is, as a to-do: it goes on
//! using the older versions. It still has the names it was written with (see [`crate::names`]),
//! and it follows them again as soon as it fits what they hold, as if somebody wrote it again.
//!
//! An edit is worked out without any such code first. If that moves something this code names, or
//! an impl, or who may look inside a type, it is worked out once more with all of it on the
//! versions of now. Whatever doesn't fit them then is out of the next try, until the rest fits.
//! Nobody else pays for that: no edit fails for it, and no other code is left behind.

use crate::edit::{Arrived, EditRequest, Edited, Todo, called_in, comp_of, tarjan};
use crate::env::{PendTable, impl_key, table_value_type};
use crate::impls::ImplFor;
use crate::names::{Naming, Refs, by_name};
use crate::{Called, CbResult, Codebase, Kind, NsMap};
use indexmap::map::Entry;
use indexmap::{IndexMap, IndexSet};
use serde_json::Value;
use shadow_core::ast::{Def, TermDef, Type};
use shadow_core::error::ShadowError;
use shadow_lang::core::{map_term_types, map_type};
use shadow_lang::typecheck::{impl_head, tick};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// How often an edit is tried with code that was left behind, at most. One or two do for nearly
/// all: it takes more only where one of them fits or not by what became of another.
const TRIES: usize = 8;

/// A definition that was left on an older version of something, and that an edit leaves there.
#[derive(Debug, Clone)]
pub(crate) struct Behind {
    pub name: String,
    hash: String,
    /// The edit moved what it is behind on, or was.
    news: bool,
    /// The edit moved something else that it refers to, which it follows if it can.
    more: bool,
    /// The edit moved or deleted code that got to it, which may be what it had to wait for.
    freed: bool,
    /// Why it doesn't fit the version of now, where that was tried.
    why: Option<String>,
}

impl Edited {
    /// Is `n` on an older version of something after the edit?
    pub(crate) fn leaves(&self, n: &str) -> bool {
        self.todos.iter().map(|t| &t.name).chain(self.behind.iter().map(|b| &b.name)).any(|x| x == n)
    }
}

impl Codebase {
    /// Work out an edit of `base`, or what follows what changes moved there (`arrived`), with what
    /// was left on an older version of something before and fits the one of now.
    pub(crate) async fn compute_edit_whole(&mut self, base: &NsMap, req: &EditRequest, arrived: Option<&Arrived<'_>>) -> CbResult<Edited> {
        let start = self.unsent.len();
        let without = self.compute_edit_once(base, req, arrived, None).await;
        let before = arrived.map_or(base, |a| a.before);
        if before.written().is_empty() || without.as_ref().is_ok_and(|r| !self.may_go_on(before, r)) {
            return without;
        }
        let end = self.unsent.len();
        let (mut but, mut why): (HashSet<String>, HashMap<String, String>) = Default::default();
        let mut with = None;
        for tried in 0..TRIES {
            let r = self.compute_edit_once(base, req, arrived, Some(&but)).await;
            let out = self.out_of_it(without.as_ref().ok(), &r, &but, tried);
            if out.as_ref().is_some_and(IndexMap::is_empty) {
                with = r.ok();
                break;
            }
            self.unsent.truncate(end);
            let Some(out) = out.filter(|out| out.keys().any(|n| !but.contains(n))) else { break };
            but.extend(out.keys().cloned());
            why.extend(out);
        }
        let mut r = match with {
            Some(mut r) => {
                self.unsent.drain(start..end);
                // Something else went on without what was left behind before: that is no news.
                if let Ok(w) = &without {
                    r.todos.retain(|t| w.todos.iter().any(|o| o.name == t.name) || !w.leaves(&t.name));
                }
                r
            }
            None => without?,
        };
        // What was there before stays for the reason that keeps it from going on, whatever else moved.
        let told: HashSet<String> = r.todos.iter().map(|t| t.name.clone()).collect();
        r.todos.iter_mut().for_each(|t| why.remove(&t.name).into_iter().for_each(|why| t.error = why));
        // A merge says what it leaves behind, not the rest of it.
        if arrived.is_none() {
            let still = r.behind.iter().filter(|b| b.news && !told.contains(&b.name));
            let still = still.filter_map(|b| Some(Todo { name: b.name.clone(), hash: b.hash.clone(), error: b.why.clone().or_else(|| why.remove(&b.name))? }));
            r.todos.extend(still);
        }
        Ok(r)
    }

    /// Whether something that is still behind after the edit `r` of `before` may fit now.
    fn may_go_on(&self, before: &NsMap, r: &Edited) -> bool {
        let impls = |ns: &NsMap| ns.values().filter(|h| self.kind_of(h) == Some(Kind::Impl)).cloned().collect::<HashSet<String>>();
        let may = |b: &Behind| b.news || b.more || b.freed;
        !r.behind.is_empty() && (r.behind.iter().any(may) || before.friends() != r.ns.friends() || impls(before) != impls(&r.ns))
    }

    /// Who has to stay behind after the try `r`, in which all `but` these went on, and why. Nobody
    /// if it will do, and None if nothing says who. `without` is the edit without any of them.
    fn out_of_it(&self, without: Option<&Edited>, r: &CbResult<Edited>, but: &HashSet<String>, tried: usize) -> Option<IndexMap<String, String>> {
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                return Some(wrong_in(e).iter().flat_map(|(n, why)| self.held_up(without, but, n, why)).collect())
                    .filter(|out: &IndexMap<_, _>| !out.is_empty());
            }
        };
        let stay: Vec<&Behind> = r.behind.iter().filter(|b| b.why.is_some()).collect();
        let and_why = |b: &&Behind| Some((b.name.clone(), b.why.clone()?));
        if stay.iter().any(|b| b.more) {
            // They will follow something else, which may make them fit those that wait for them.
            let naming = self.naming(&r.ns);
            let by_name: IndexMap<String, &Behind> = stay.iter().map(|b| (b.name.clone(), *b)).collect();
            let cycles = cycles(&r.ns);
            let waits_for = |b: &Behind| -> IndexSet<String> {
                let named = self.direct(&r.ns, &cycles, &b.name).into_iter().flat_map(|h| naming.called(&b.name, &h)).flatten();
                named.filter(|n| by_name.get(*n).is_some_and(|on| on.more)).map(str::to_string).collect()
            };
            let waits: HashMap<String, IndexSet<String>> = stay.iter().map(|b| (b.name.clone(), waits_for(b))).collect();
            let rings = tarjan(&by_name.keys().cloned().collect::<Vec<_>>(), &waits);
            let last = tried >= TRIES / 2;
            let first = rings.into_iter().filter(|ring| last || ring.iter().all(|n| waits[n].iter().all(|on| ring.contains(on))));
            return Some(first.flatten().filter_map(|n| and_why(&by_name[&n])).collect());
        }
        let mut out = IndexMap::new();
        for t in without.into_iter().flat_map(|w| r.todos.iter().filter(|t| !w.leaves(&t.name))) {
            let by = self.held_up(without, but, &t.name, &t.error);
            if by.is_empty() {
                return None;
            }
            out.extend(by);
        }
        if !out.is_empty() {
            out.extend(stay.iter().filter_map(and_why));
        }
        Some(out)
    }

    /// Who can't go on because `n` wouldn't check then, for this reason: what it gets to by the
    /// names it uses. An impl may have no name there.
    fn held_up(&self, without: Option<&Edited>, but: &HashSet<String>, n: &str, why: &str) -> Vec<(String, String)> {
        let Some(without) = without else { return vec![] };
        let left: Vec<&Behind> = without.behind.iter().filter(|b| !but.contains(&b.name)).collect();
        if left.iter().any(|b| b.name == n) {
            return vec![(n.to_string(), why.to_string())];
        }
        let naming = self.naming(&without.ns);
        let used = self.gets_to(&naming, [n].into_iter(), &|n| left.iter().any(|b| b.name == n));
        let mut by: Vec<&Behind> = left.iter().copied().filter(|b| used.contains(b.name.as_str())).collect();
        if by.is_empty() {
            by = left.into_iter().filter(|b| self.kind_of(&b.hash) == Some(Kind::Impl)).collect();
        }
        by.into_iter().map(|b| (b.name.clone(), format!("it fits again, but `{n}` would not: {why}"))).collect()
    }

    /// The names that the code of `from` gets to by those it uses, up to where it `ends`.
    pub(crate) fn gets_to<'n>(&self, naming: &Naming<'n>, from: impl Iterator<Item = &'n str>, ends: &dyn Fn(&str) -> bool) -> HashSet<&'n str> {
        let (cycles, mut out) = (cycles(naming.ns), HashSet::new());
        let mut due: Vec<&str> = from.collect();
        while let Some(n) = due.pop() {
            let Some(h) = naming.ns.get(n) else { continue };
            let used = self.direct(naming.ns, &cycles, n).into_iter().flat_map(|x| naming.names(n, &x)).flatten();
            for w in used.chain(self.tables_named(naming, h).into_iter().map(|(t, _)| t)) {
                if out.insert(w) && !ends(w) {
                    due.push(w);
                }
            }
        }
        out
    }

    /// What the definition `n` of `ns` refers to directly, whether it is loaded or not. Any two of one
    /// cycle are taken to refer to each other.
    fn direct(&self, ns: &NsMap, cycles: &HashMap<&str, Vec<&String>>, n: &str) -> IndexSet<String> {
        let Some(hash) = ns.get(n) else { return IndexSet::new() };
        let mut out: IndexSet<String> = self.info(hash).map(|i| i.deps.iter().cloned().collect()).unwrap_or_default();
        out.extend(comp_of(hash).and_then(|c| cycles.get(c)).into_iter().flatten().filter(|x| **x != hash).map(|x| x.to_string()));
        // One that it was in a cycle with, and that is something else by now.
        out.extend(ns.written().get(n).into_iter().flat_map(|kept| kept.keys()).filter(|x| self.uses(hash, x)).cloned());
        out
    }

    /// Is `n` on an older version of something in `ns`?
    pub(crate) fn was_left(&self, ns: &NsMap, n: &str) -> bool {
        let older = |h: &String, (x, c): (&String, &Called)| self.uses(h, x) && c.names().iter().any(|w| ns.get(w).is_some_and(|now| now != x));
        ns.get(n).zip(ns.written().get(n)).is_some_and(|(h, kept)| kept.iter().any(|one| older(h, one)))
    }

    /// Was `n` written with a name that holds something else in `ns` than it refers to, or that the
    /// edit adds (`comes`)?
    pub(crate) fn on_older(&self, ns: &NsMap, refs: &Refs, n: &str, comes: &dyn Fn(&str) -> bool) -> bool {
        let Some((kept, h)) = refs.kept(n).zip(ns.get(n)) else { return false };
        let other = |w: &str, x: &String| ns.get(w).map_or_else(|| comes(w), |now| now != x);
        kept.iter().any(|(x, c)| self.uses(h, x) && c.names().iter().any(|w| other(refs.now(w), x)))
    }

    /// The definitions that were left on an older version of something before an edit, and are in
    /// `ns` after it, but for those it `wrote`. `why` says of some why they don't go on, and
    /// keeps what it says of the others. Those `by_impl` go by another impl from now on.
    pub(crate) fn still_behind(
        &self,
        ns: &NsMap,
        refs: &Refs,
        wrote: &dyn Fn(&str) -> bool,
        by_impl: &IndexSet<String>,
        why: &mut IndexMap<String, String>,
    ) -> Vec<Behind> {
        let before = refs.before();
        if before.ns.written().is_empty() {
            return vec![];
        }
        // Does a name from before the edit hold something else now?
        let moved = |w: &str| before.ns.get(w) != ns.get(refs.now(w));
        let used = self.gets_to(before, before.ns.keys().map(String::as_str).filter(|n| moved(n)), &|_| false);
        let cycles = cycles(before.ns);
        let mut out = vec![];
        for (was, kept) in before.ns.written().iter().filter(|(n, _)| !refs.came(refs.now(n)) && !wrote(refs.now(n))) {
            let n = refs.now(was);
            let Some(h) = ns.get(n).filter(|_| self.on_older(ns, refs, n, &|_| false)) else { continue };
            let follows = |x: &String| before.names(was, x).into_iter().flatten().any(moved);
            let more = by_impl.contains(n) || self.direct(before.ns, &cycles, was).iter().any(follows);
            // Also what it was behind on, and is not any more.
            let news = kept.values().flat_map(Called::names).any(|w| moved(w));
            let freed = used.contains(was.as_str());
            out.push(Behind { name: n.to_string(), hash: h.clone(), news, more, freed, why: why.shift_remove(n) });
        }
        out
    }

    /// What each impl among `left` that is for an older version of its trait or type is for once it
    /// goes on. The error is the name of one that is for that already. `impls`: all of `ns`, each with
    /// its hash.
    pub(crate) fn outdated_impls(
        &self,
        ns: &NsMap,
        refs: &Refs,
        left: &IndexSet<String>,
        impls: &[(String, String)],
    ) -> Vec<(String, Result<ImplFor, String>)> {
        if !impls.iter().any(|(n, _)| left.contains(n)) {
            return vec![];
        }
        let own = impls.iter().filter(|(n, _)| !self.is_pinned(ns, n)).filter_map(|(n, h)| Some((n, self.term(h)?)));
        let (left, others): (Vec<(&String, Arc<TermDef>)>, Vec<_>) = own.partition(|(n, _)| left.contains(*n));
        let mut taken: IndexMap<String, &String> = others.iter().filter_map(|(n, d)| Some((impl_key(d)?, *n))).collect();
        let now = left.into_iter().filter_map(|(n, d)| Some((n, self.outdated(ns, refs, n, &d)?, impl_head(&d)?.clone())));
        now.map(|(n, key, of)| match taken.entry(key) {
            Entry::Occupied(e) => (n.clone(), Err(e.get().to_string())),
            Entry::Vacant(e) => {
                let key = e.key().clone();
                e.insert(n);
                (n.clone(), Ok((key, of)))
            }
        })
        .collect()
    }
}

/// The members of each cycle that `ns` has more than one of.
fn cycles(ns: &NsMap) -> HashMap<&str, Vec<&String>> {
    let mut out: HashMap<&str, Vec<&String>> = HashMap::new();
    for h in ns.values() {
        if let Some(c) = comp_of(h) {
            out.entry(c).or_default().push(h);
        }
    }
    out
}

/// The versions of types that code is on, or may be left on by an edit, other than those of now.
pub(crate) struct Versions<'a> {
    /// By the hash that the type's name holds now.
    pub older: HashMap<&'a str, IndexSet<&'a String>>,
    /// What became of each of those.
    pub newer: HashMap<&'a String, &'a str>,
}

/// What a definition that is on an older version of a type is once it has followed.
pub(crate) enum Followed {
    Term(Box<TermDef>),
    Table(PendTable),
}

impl Codebase {
    /// `ns`: with the edit's types.
    pub(crate) fn versions<'a>(&self, ns: &'a NsMap, refs: &'a Refs<'_>) -> Versions<'a> {
        let kept = refs.before().ns.written().values().flatten();
        let left = kept.flat_map(|(x, c)| c.names().iter().map(move |n| (refs.now(n), x)));
        let moved = refs.moved(ns).filter_map(|n| Some((n, refs.held(n)?)));
        let mut out = Versions { older: HashMap::new(), newer: HashMap::new() };
        for (n, x) in left.chain(moved).chain(refs.came_with()).filter(|(_, x)| self.is_type_hash(x)) {
            if let Some(now) = ns.get(n).filter(|now| *now != x && self.is_type_hash(now)) {
                out.older.entry(now).or_default().insert(x);
                out.newer.insert(x, now);
            }
        }
        out
    }

    /// What the definition `n` is once it has followed what its names hold by now, if it takes or
    /// gives an older version of a type.
    pub(crate) fn followed(&self, ns: &NsMap, refs: &Refs<'_>, versions: &Versions, n: &str) -> Option<Followed> {
        let follow = |t: Type| match t {
            Type::Named { h, args } if versions.newer.contains_key(&h) => Type::Named { h: versions.newer[&h].to_string(), args },
            t => t,
        };
        let h = ns.get(n)?;
        match &*self.try_def(h)? {
            Def::Table(t) => {
                let was = table_value_type(&t.key, &t.row, &t.name);
                let ty = map_type(was.clone(), &mut |t| follow(t));
                (ty != was).then(|| Followed::Table(PendTable { ty, made: t.name.clone() }))
            }
            Def::Fn(t) | Def::Test(t) => {
                let d = map_term_types(t, &mut |t| follow(t));
                let name = |x: &str, i: usize| {
                    let names = refs.called(n, x);
                    names.get(i).or(names.first()).cloned().flatten().filter(|w| ns.contains_key(w))
                };
                (d.sig != t.sig).then(|| Followed::Term(by_name(&d, h, &mut |x, i| name(x, i)).into()))
            }
            _ => None,
        }
    }

    /// Load what it takes to say why what `defs` use, and what that uses, can't follow to the
    /// versions of types of now: what it would refer to then. It gives what these would be.
    pub(crate) async fn load_followed(&mut self, ns: &NsMap, refs: &Refs<'_>, defs: Vec<Arc<TermDef>>) -> CbResult<Vec<TermDef>> {
        let (mut out, mut seen) = (vec![], HashSet::new());
        let mut names = defs.iter().flat_map(|d| called_in(d)).collect::<IndexSet<String>>();
        while !names.is_empty() {
            let versions = self.versions(ns, refs);
            if versions.newer.is_empty() {
                break;
            }
            let new = names.into_iter().filter(|n| seen.insert(n.clone()));
            let next: Vec<TermDef> = new
                .filter_map(|n| match self.followed(ns, refs, &versions, &n)? {
                    Followed::Term(d) => Some(*d),
                    Followed::Table(_) => None,
                })
                .collect();
            self.load_callees(ns, &next).await?;
            names = next.iter().flat_map(called_in).collect();
            out.extend(next);
        }
        Ok(out)
    }
}

/// Why code stays as it is that uses something which has no name any more.
pub(crate) fn uses_gone(name: &str) -> String {
    format!("uses {}, which is gone; it keeps running the old version until you change it", tick(name))
}

/// The definitions that an error is about, and what is wrong with each.
fn wrong_in(e: &ShadowError) -> Vec<(String, String)> {
    let one = |e: &ShadowError| Some((e.detail.get("def")?.as_str()?.to_string(), e.in_a_line(None)));
    match e.detail.get("errors").and_then(Value::as_array) {
        Some(all) => all.iter().filter_map(|x| one(&ShadowError::from_json(x))).collect(),
        None => one(e).into_iter().collect(),
    }
}
