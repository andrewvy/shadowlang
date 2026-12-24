//! Code that was left on an older version of something, and when it goes on.
//!
//! What doesn't check with what an edit or a merge brings stays as it is, as a to-do: it goes on
//! using the older versions. It still has the names it was written with (see [`crate::names`]),
//! and it follows them again as soon as it fits what they hold, as if somebody wrote it again.
//!
//! An edit is worked out without any such code first. If that moves something this code names, or
//! an impl, or who may look inside a type, it is worked out once more with all of it on the
//! versions of now. Whatever doesn't fit them then is out of the next try, until the rest fits.
//! What is out may still fit what became of the others, so some are tried again, each on its own.
//! Nobody else pays for that: no edit fails for it, and no other code is left behind.

use crate::batch::{Around, Batch, holds_up};
use crate::edit::{Arrived, EditRequest, Edited, Todo, called_in, comp_of, tarjan};
use crate::env::{EnvBase, Pend, PendTable, Pending, PendingTables, impl_key, table_value_type};
use crate::impls::ImplFor;
use crate::names::{Came, Naming, Refs, Renamed, by_name, gone_name};
use crate::sorts::Declared;
use crate::{Called, CbResult, Codebase, Kind, NsMap};
use indexmap::map::Entry;
use indexmap::{IndexMap, IndexSet};
use serde_json::Value;
use shadow_core::ast::{Def, TermDef, Type, plain_name};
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
    why: Option<Why>,
}

/// Why something has to stay behind.
#[derive(Debug, Clone)]
pub(crate) struct Why {
    pub text: String,
    /// What has to follow first, where that is all that is wrong.
    pub waits: Vec<String>,
    /// What would not fit it.
    hurts: Option<String>,
}

impl Why {
    pub(crate) fn new(text: String, waits: Vec<String>) -> Why {
        Why { text, waits, hurts: None }
    }

    /// The others that it has to do with.
    fn on(&self) -> impl Iterator<Item = &String> {
        self.waits.iter().chain(&self.hurts)
    }
}

/// What some tries of an edit left out.
struct Out {
    why: Why,
    /// The try that it is out since, and the one that said why.
    went: usize,
    told: usize,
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
        let (mut but, mut outs): (HashSet<String>, IndexMap<String, Out>) = (req.stays.clone(), IndexMap::new());
        let mut with = None;
        let mut tried = 0;
        while tried < TRIES {
            let r = self.compute_edit_once(base, req, arrived, Some(&but)).await;
            let out = self.out_of_it(without.as_ref().ok(), &r, &but, tried);
            tried += 1;
            if out.as_ref().is_some_and(IndexMap::is_empty) {
                with = r.ok().map(|r| (r, tried));
                break;
            }
            self.unsent.truncate(end);
            let Some(out) = out.filter(|out| out.keys().any(|n| !but.contains(n))) else { break };
            but.extend(out.keys().cloned());
            for (n, why) in out {
                let went = outs.get(&n).map_or(tried, |o| o.went);
                outs.insert(n, Out { why, went, told: tried });
            }
        }
        // Some may go on after all, now that it is known what became of the others: each is tried
        // once more, on its own.
        'again: while but.len() > 1
            && let Some((r, last)) = &with
        {
            for n in self.unsure(before, r, *last, &mut outs).await? {
                if tried == TRIES {
                    break 'again;
                }
                but.remove(&n);
                let mark = self.unsent.len();
                let next = self.compute_edit_once(base, req, arrived, Some(&but)).await;
                let mut out = self.out_of_it(without.as_ref().ok(), &next, &but, TRIES);
                tried += 1;
                let still = next.as_ref().ok().and_then(|r| r.behind.iter().find(|b| b.name == n));
                if out.as_ref().is_some_and(IndexMap::is_empty) && still.is_none() {
                    self.unsent.drain(end..mark);
                    outs.shift_remove(&n);
                    with = next.ok().map(|r| (r, tried));
                    continue 'again;
                }
                let why = still.and_then(|b| b.why.clone()).or_else(|| out.as_mut()?.shift_remove(&n));
                self.unsent.truncate(mark);
                tell(&mut outs, r, &n, why, tried);
                but.insert(n);
            }
            break;
        }
        let mut r = match with {
            Some((mut r, _)) => {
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
        for t in &mut r.todos {
            let Some(Out { why, .. }) = outs.shift_remove(&t.name) else { continue };
            t.error = why.text;
            r.waits.remove(&t.name);
            r.waits.extend((!why.waits.is_empty()).then(|| (t.name.clone(), why.waits)));
        }
        // A merge says what it leaves behind, not the rest of it.
        if arrived.is_none() {
            let still = r.behind.iter().filter(|b| b.news && !told.contains(&b.name));
            let still = still.filter_map(|b| {
                let why = b.why.clone().or_else(|| Some(outs.shift_remove(&b.name)?.why))?;
                Some(Todo { name: b.name.clone(), hash: b.hash.clone(), error: why.text })
            });
            r.todos.extend(still);
        }
        Ok(r)
    }

    /// Those that are out of it and may go on after all, as the edit `r` came out in the `last` try:
    /// what one was told to wait for has gone on, or something that it uses was taken to go on then,
    /// and does not. That may be another version of it by now, which would do. Most of them don't fit
    /// what is there now whatever the others do. That is found out here, for much less than a try
    /// takes, and `outs` says why.
    async fn unsure(&mut self, before: &NsMap, r: &Edited, last: usize, outs: &mut IndexMap<String, Out>) -> CbResult<Vec<String>> {
        let (naming, cycles) = (self.naming(&r.ns), cycles(&r.ns));
        let gone_on = |o: &Out| o.why.on().any(|on| !r.leaves(on));
        let stays = |n: &String, o: &Out| {
            let mut used = self.called_by(&naming, &cycles, n);
            used.retain(|u, older| u != n && (*older || o.why.on().all(|on| on != u)));
            used.keys().any(|u| outs.get(u).is_some_and(|u| u.went >= o.told))
        };
        let old = outs.iter().filter(|(_, o)| o.told < last);
        let mut found: Vec<(bool, String)> = old.filter(|(n, o)| gone_on(o) || stays(n, o)).map(|(n, o)| (!gone_on(o), n.clone())).collect();
        if found.is_empty() {
            return Ok(vec![]);
        }
        found.sort();
        // Each as it is once it alone follows the names that it was written with. For what is no
        // function or test it takes a try to know.
        let gone = r.ns.keys().filter(|n| !before.contains_key(*n)).map(|n| (gone_name(n), n.clone())).collect();
        let (ns, refs) = (&r.ns, Refs::new(naming, Renamed { gone, ..Renamed::default() }, Came::default()));
        let mut refs = refs.catch_up(outs.keys().cloned().collect(), &[]);
        let mut news: Vec<(String, Option<Pend>)> = vec![];
        for (_, n) in found {
            refs.let_go(&n);
            let kind = self.kind_of(&ns[&n]).filter(|k| matches!(k, Kind::Fn | Kind::Test));
            let d = kind.and_then(|_| self.term(&ns[&n]));
            let new = d.map(|d| Pend::new(self.derived(ns, &refs, &n, &ns[&n], &d, &|_| false), kind == Some(Kind::Test)));
            refs.hold_back(&n);
            news.push((n, new));
        }
        let mut defs: Vec<Arc<TermDef>> = news.iter().filter_map(|(_, new)| Some(new.as_ref()?.d.clone())).collect();
        self.load_callees(ns, defs.iter().map(|d| &**d)).await?;
        defs.extend(self.load_followed(ns, &refs, defs.clone()).await?.into_iter().map(Arc::new));
        let base = EnvBase::new(self, ns);
        self.load_reached_by(ns, &Pending::new(), &PendingTables::new(), &base, &defs.iter().map(|d| &**d).collect::<Vec<_>>()).await?;
        let mut out = vec![];
        for (n, new) in news {
            refs.let_go(&n);
            let why = new.and_then(|new| self.alone(ns, &refs, &base, &n, new));
            refs.hold_back(&n);
            match why {
                Some(_) => tell(outs, r, &n, why, last),
                None => out.push(n),
            }
        }
        Ok(out)
    }

    /// Why `n` doesn't fit what the names that it was written with hold in `ns`, if it alone follows
    /// them (`refs`) and is this then.
    fn alone(&self, ns: &NsMap, refs: &Refs, base: &EnvBase, n: &str, new: Pend) -> Option<Why> {
        let (edited, req) = (IndexSet::new(), EditRequest::default());
        let apart = self.apart(ns, refs, &Declared::new(), n, &ns[n]).into_iter().map(|why| (n.to_string(), why)).collect();
        let around = Around::new(self, ns, refs, base, &edited, &apart, &req);
        let mut batch = Batch::default();
        batch.pending.insert(n.to_string(), new);
        batch.check_edited(&around);
        batch.check_dependents(&around);
        batch.reverted.pop().map(|r| Why::new(r.error, r.waits))
    }

    /// The names that `n` calls what it refers to by, and whether each holds something else by now.
    fn called_by(&self, naming: &Naming, cycles: &HashMap<&str, Vec<&String>>, n: &str) -> IndexMap<String, bool> {
        let mut out = IndexMap::new();
        for h in self.direct(naming.ns, cycles, n) {
            for w in naming.called(n, &h).into_iter().flatten() {
                *out.entry(w.to_string()).or_default() |= naming.ns.get(w) != Some(&h);
            }
        }
        out
    }

    /// Whether something that is still behind after the edit `r` of `before` may fit now.
    fn may_go_on(&self, before: &NsMap, r: &Edited) -> bool {
        let impls = |ns: &NsMap| ns.values().filter(|h| self.kind_of(h) == Some(Kind::Impl)).cloned().collect::<HashSet<String>>();
        let may = |b: &Behind| b.news || b.more || b.freed;
        !r.behind.is_empty() && (r.behind.iter().any(may) || before.friends() != r.ns.friends() || impls(before) != impls(&r.ns))
    }

    /// Who has to stay behind after the try `r`, in which all `but` these went on, and why. Nobody
    /// if it will do, and None if nothing says who. `without` is the edit without any of them.
    fn out_of_it(&self, without: Option<&Edited>, r: &CbResult<Edited>, but: &HashSet<String>, tried: usize) -> Option<IndexMap<String, Why>> {
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                let own = |(n, why): (String, String)| (n, Why::new(why, vec![]));
                return Some(wrong_in(e).into_iter().map(own).flat_map(|(n, why)| self.held_up(without, but, &n, &why)).collect())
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
                let used = self.called_by(&naming, &cycles, &b.name).into_keys();
                used.filter(|n| by_name.get(n).is_some_and(|on| on.more)).collect()
            };
            let waits: HashMap<String, IndexSet<String>> = stay.iter().map(|b| (b.name.clone(), waits_for(b))).collect();
            let rings = tarjan(&by_name.keys().cloned().collect::<Vec<_>>(), &waits);
            let last = tried >= TRIES / 2;
            let first = rings.into_iter().filter(|ring| last || ring.iter().all(|n| waits[n].iter().all(|on| ring.contains(on))));
            return Some(first.flatten().filter_map(|n| and_why(&by_name[&n])).collect());
        }
        let mut out = IndexMap::new();
        // What is on an older version of something anyway is no reason: it may not be able to follow
        // anything, as code can't that uses something which is gone.
        let left = |w: &Edited, n: &str| w.leaves(n) || self.is_behind(&self.naming(&w.ns), n);
        let mut hurt: Vec<&Todo> = without.into_iter().flat_map(|w| r.todos.iter().filter(|t| !left(w, &t.name))).collect();
        // Those that something is wrong with say more than those that wait for them.
        hurt.sort_by_key(|t| !r.waits.contains_key(&t.name));
        for t in hurt {
            let why = Why::new(t.error.clone(), r.waits.get(&t.name).cloned().unwrap_or_default());
            let by = self.held_up(without, but, &t.name, &why);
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
    fn held_up(&self, without: Option<&Edited>, but: &HashSet<String>, n: &str, why: &Why) -> Vec<(String, Why)> {
        let Some(without) = without else { return vec![] };
        let left: Vec<&Behind> = without.behind.iter().filter(|b| !but.contains(&b.name)).collect();
        if left.iter().any(|b| b.name == n) {
            return vec![(n.to_string(), why.clone())];
        }
        let naming = self.naming(&without.ns);
        let used = self.gets_to(&naming, [n].into_iter(), &|n| left.iter().any(|b| b.name == n));
        let mut by: Vec<&Behind> = left.iter().copied().filter(|b| used.contains(b.name.as_str())).collect();
        if by.is_empty() {
            by = left.into_iter().filter(|b| self.kind_of(&b.hash) == Some(Kind::Impl)).collect();
        }
        let why = Why { text: holds_up(n, &why.text), waits: vec![], hurts: Some(n.to_string()) };
        by.into_iter().map(|b| (b.name.clone(), why.clone())).collect()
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
        let is_itself = |w: &String| w == n && refs.held(w).is_none();
        kept.iter().any(|(x, c)| self.uses(h, x) && c.names().iter().any(|w| !is_itself(w) && other(refs.now(w), x)))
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
        why: &mut IndexMap<String, Why>,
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
        let moved = refs.moved(ns).map(|(_, h, n)| (n, h));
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
            let followed = new.filter_map(|n| match self.followed(ns, refs, &versions, &n)? {
                Followed::Term(d) => Some((&ns[&n], *d)),
                Followed::Table(_) => None,
            });
            let (are, next): (Vec<&String>, Vec<TermDef>) = followed.unzip();
            self.load_impls_used(are).await?;
            self.load_callees(ns, &next).await?;
            names = next.iter().flat_map(called_in).collect();
            out.extend(next);
        }
        Ok(out)
    }
}

/// Why code stays as it is that uses something which has no name any more.
pub(crate) fn uses_gone(name: &str) -> String {
    format!("uses {}, which is gone; it keeps running the old version until you change it", tick(plain_name(name)))
}

/// Note why `n` stays out of it after all, as of this try. `r` is how the edit came out without it.
fn tell(outs: &mut IndexMap<String, Out>, r: &Edited, n: &str, why: Option<Why>, tried: usize) {
    // Of some that could only go on together each waits for the next one, on its own.
    let why = why.filter(|why| !leads_to(n, why, outs, r));
    let o = &mut outs[n];
    o.told = tried;
    o.why = why.unwrap_or_else(|| o.why.clone());
}

/// Whether whoever goes from this `why` to what has to follow first, and on from there, comes to `n`.
fn leads_to(n: &str, why: &Why, outs: &IndexMap<String, Out>, r: &Edited) -> bool {
    let mut on: IndexSet<&String> = why.on().collect();
    let mut i = 0;
    while let Some(next) = on.get_index(i).copied() {
        match outs.get(next) {
            Some(o) => on.extend(o.why.on()),
            None => on.extend(r.waits.get(next).into_iter().flatten()),
        }
        i += 1;
    }
    on.iter().any(|on| *on == n)
}

/// The definitions that an error is about, and what is wrong with each.
fn wrong_in(e: &ShadowError) -> Vec<(String, String)> {
    let one = |e: &ShadowError| Some((e.detail.get("def")?.as_str()?.to_string(), e.in_a_line(None)));
    match e.detail.get("errors").and_then(Value::as_array) {
        Some(all) => all.iter().filter_map(|x| one(&ShadowError::from_json(x))).collect(),
        None => one(e).into_iter().collect(),
    }
}
