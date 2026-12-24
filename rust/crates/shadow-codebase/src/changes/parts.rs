//! Code that can't follow all that a merge moved, and follows a part of it.
//!
//! A merge has all code follow every name that its changes moved, at once. What doesn't check then
//! is a to-do. Mostly it is one change that it doesn't fit, though, while another one may have
//! mended a check that it goes by. So it follows the others, as it does where they are made one
//! after another.
//!
//! What one change moved belongs together: code follows all of that, or nothing. So the names that
//! it is on older versions of go in parts, those together that one change moved, or moved something
//! that they get to.

use super::{Change, Graph, Move, Wrote};
use crate::batch::follows_first;
use crate::edit::{Arrived, Edited, Todo};
use crate::env::{Env, EnvBase, ImplsFor, Pending, PendingTables, impl_key};
use crate::names::{Naming, Refs};
use crate::sorts::Declared;
use crate::{CbResult, Codebase, Kind, NsMap};
use indexmap::IndexMap;
use shadow_core::ast::{Def, Expr, ExprKind, Type};
use shadow_lang::core::{direct_deps, walk_type};
use shadow_lang::typecheck::{check_term, tick};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// How often a merge is worked out again, at most. Once is enough for nearly all: it takes more only
/// where code that follows a part lets other code go on, or doesn't check with it after all.
const TRIES: usize = 8;

/// How many names a to-do gives, at most, of what its code stays on the older version of.
const GIVEN: usize = 6;

/// What code may not know of that changes moved.
pub(super) struct Since<'a> {
    pub g: &'a Graph,
    /// The changes that were there before.
    pub there: &'a HashSet<String>,
    /// The definitions that the others wrote.
    pub wrote: &'a IndexMap<String, Wrote<'a>>,
}

/// The names that a definition is to follow of those that it is on older versions of, and the others.
struct Try {
    follows: HashSet<String>,
    stays: HashSet<String>,
}

impl Codebase {
    /// Have the callers follow what changes moved ([`Codebase::derive_callers`]), and what doesn't
    /// check with all of that the parts that it fits.
    pub(super) async fn derive_in_parts(&mut self, ns: &NsMap, arrived: &mut Arrived<'_>, since: &Since<'_>) -> CbResult<Edited> {
        let start = self.unsent.len();
        let mut r = self.derive_callers(ns, arrived).await?;
        let whole: Vec<(Todo, Vec<String>)> = r.todos.iter().map(|t| (t.clone(), r.waits.get(&t.name).cloned().unwrap_or_default())).collect();
        // What a definition didn't check with after all, and its error if that was everything.
        let mut refused: HashMap<String, Vec<HashSet<String>>> = HashMap::new();
        let mut why: HashMap<String, String> = HashMap::new();
        // Those that `r` leaves behind for a part that they don't check with.
        let mut partly: HashSet<String> = HashSet::new();
        for _ in 0..TRIES {
            let tries = self.parts_that_fit(&whole, &r, arrived, since, &refused).await?;
            if tries.is_empty() && partly.is_empty() {
                break;
            }
            let last = tries.is_empty();
            let was = arrived.stays.clone();
            arrived.stays.extend(tries.iter().map(|(n, t)| (n.clone(), t.stays.clone())));
            arrived.stays.retain(|_, stays| !stays.is_empty());
            let end = self.unsent.len();
            let next = self.derive_callers(ns, arrived).await.ok();
            let left: HashMap<&String, &String> = next.iter().flat_map(|r| &r.todos).map(|t| (&t.name, &t.error)).collect();
            let (fine, wrong) = self.gone_wrong(&r, next.as_ref(), &tries);
            let mut for_part = HashSet::new();
            for (n, t) in tries.into_iter().filter(|(n, _)| wrong.contains(n)) {
                match left.get(&n) {
                    Some(e) if t.stays.is_empty() => _ = why.insert(n.clone(), e.to_string()),
                    _ => _ = for_part.insert(n.clone()),
                }
                arrived.stays.remove(&n);
                refused.entry(n).or_default().push(t.follows);
            }
            match next.filter(|_| fine) {
                Some(next) => {
                    self.unsent.drain(start..end);
                    (r, partly) = (next, for_part);
                }
                None => {
                    self.unsent.truncate(end);
                    arrived.stays = was;
                    if last {
                        break;
                    }
                }
            }
        }
        // What follows a part is a to-do as well, for the reason that keeps it from the rest.
        let naming = self.naming(&r.ns);
        let left: HashMap<&String, &String> = r.todos.iter().map(|t| (&t.name, &t.error)).collect();
        let behind = |n: &String| left.contains_key(n) || self.is_behind(&naming, n);
        let todos = whole.into_iter().filter(|(t, _)| behind(&t.name)).map(|(t, on)| {
            let first: Vec<String> = on.iter().filter(|n| **n != t.name && behind(n)).cloned().collect();
            let error = match left.get(&t.name).filter(|_| !partly.contains(&t.name)) {
                Some(e) => e.to_string(),
                None if !first.is_empty() => follows_first(&first),
                None => why.remove(&t.name).filter(|_| !on.is_empty()).unwrap_or(t.error),
            };
            Todo { hash: r.ns[&t.name].clone(), error: self.and_stays(&naming, &t.name, &error), name: t.name }
        });
        r.todos = todos.collect();
        Ok(r)
    }

    /// Will `next` do, which came of `tries` where `r` was? Nobody else may stay behind for them, nor
    /// anything that followed a part before. And which of them to give up: those that didn't follow,
    /// or else those that are in the way of somebody, or all.
    fn gone_wrong(&self, r: &Edited, next: Option<&Edited>, tries: &HashMap<String, Try>) -> (bool, HashSet<String>) {
        let all = || tries.keys().cloned().collect();
        let Some(next) = next else { return (false, all()) };
        let left: HashSet<&String> = next.todos.iter().map(|t| &t.name).collect();
        let still = next.behind.iter().map(|b| &b.name).filter(|n| !r.leaves(n));
        let hurt: Vec<&String> = left.iter().copied().filter(|n| r.todos.iter().all(|t| t.name != **n)).chain(still).collect();
        let naming = self.naming(&next.ns);
        // One that was behind before may stay there without a word.
        let stayed = |(n, t): &(&String, &Try)| left.contains(*n) || self.uses_old(&naming, n).keys().any(|x| t.follows.contains(x));
        let mut wrong: HashSet<String> = tries.iter().filter(stayed).map(|(n, _)| n.clone()).collect();
        if !hurt.is_empty() && wrong.is_empty() {
            let used: HashSet<String> = hurt.iter().flat_map(|n| self.below(&self.naming(&r.ns), n)).collect();
            let in_the_way = |(n, t): &(&String, &Try)| used.contains(*n) || hurt.iter().any(|h| t.follows.contains(*h));
            wrong = tries.iter().filter(in_the_way).map(|(n, _)| n.clone()).collect();
            if wrong.is_empty() {
                wrong = all();
            }
        }
        (hurt.is_empty(), wrong)
    }

    /// The parts that each definition of `whole` fits (with what it waits for) which `r` leaves behind,
    /// or which follows only some, if there are more and nothing in them was `refused` before.
    async fn parts_that_fit(
        &mut self,
        whole: &[(Todo, Vec<String>)],
        r: &Edited,
        arrived: &Arrived<'_>,
        since: &Since<'_>,
        refused: &HashMap<String, Vec<HashSet<String>>>,
    ) -> CbResult<HashMap<String, Try>> {
        let mut out = HashMap::new();
        let left: HashSet<&String> = r.todos.iter().map(|t| &t.name).collect();
        let due: Vec<&(Todo, Vec<String>)> = whole.iter().filter(|(t, _)| left.contains(&t.name) || arrived.stays.contains_key(&t.name)).collect();
        if due.is_empty() {
            return Ok(out);
        }
        let changes: Vec<&Change> = since.g.order(&since.g.nodes.keys().cloned().collect()).iter().map(|id| &since.g.nodes[id]).collect();
        let (naming, before, base) = (self.naming(&r.ns), self.naming(arrived.before), EnvBase::new(self, &r.ns));
        let waited: HashSet<&String> = due.iter().flat_map(|(_, on)| on).filter(|n| left.contains(n) || self.is_behind(&naming, n)).collect();
        let mut refs = Refs::new(self.naming(arrived.before), arrived.renamed.clone(), arrived.came.clone());
        let mut moved = HashMap::new();
        for (t, on) in due {
            let mut parts = self.parts([&naming, &before], &t.name, since, &changes, &mut moved);
            let mut one = Try { follows: HashSet::new(), stays: parts.iter().flatten().cloned().collect() };
            let known = |follows: &HashSet<String>| refused.get(&t.name).is_some_and(|r| r.iter().any(|r| r.is_subset(follows)));
            // What it waited for went on. So does it, or it says what else is wrong.
            let went_on = !on.is_empty() && !on.iter().any(|n| *n != t.name && waited.contains(n));
            if went_on && !left.contains(&t.name) && refused.get(&t.name).is_none_or(|r| !r.contains(&one.stays)) {
                one = Try { follows: one.stays, stays: HashSet::new() };
                parts.clear();
            }
            for part in &parts {
                let next = Try { follows: one.follows.union(part).cloned().collect(), stays: one.stays.difference(part).cloned().collect() };
                refs.stays = [(t.name.clone(), next.stays.clone())].into();
                // What is left behind doesn't check with all of them.
                let all = next.stays.is_empty() && left.contains(&t.name);
                if !all && !known(&next.follows) && self.fits(&r.ns, &base, &refs, t, part).await? {
                    one = next;
                }
            }
            if !one.follows.is_empty() {
                out.insert(t.name.clone(), one);
            }
        }
        Ok(out)
    }

    /// The names that `n` is on older versions of, in parts, what moved first first. `changes` are all
    /// of them in their order, and `moved` keeps by number which of them moved a name.
    fn parts(
        &self,
        [now, before]: [&Naming; 2],
        n: &str,
        since: &Since,
        changes: &[&Change],
        moved: &mut HashMap<String, HashSet<usize>>,
    ) -> Vec<HashSet<String>> {
        let wrote = since.wrote.get(n).map(|w| since.g.closure([&w.by.id]));
        let known = wrote.as_ref().unwrap_or(since.there);
        let was_on = if wrote.is_none() { self.uses_old(before, n) } else { IndexMap::new() };
        let mut parts: Vec<(HashSet<String>, HashSet<usize>)> = vec![];
        for name in self.uses_old(now, n).into_keys() {
            let by = moved.entry(name.clone()).or_insert_with(|| {
                // Without an impl that is gone it is another one now, too.
                let gone = self.below(before, &name).into_iter().filter(|n| !now.ns.contains_key(n));
                movers(changes, self.below(now, &name).into_iter().chain(gone).chain([name.clone()]).collect())
            });
            let mut by: HashSet<usize> = by.iter().copied().filter(|i| !known.contains(&changes[*i].id)).collect();
            if by.is_empty() {
                if was_on.contains_key(&name) {
                    // It stays there.
                    continue;
                }
                // No change says so. All such go together, as the last.
                by.insert(changes.len());
            }
            let mut names = HashSet::from([name]);
            parts.retain(|(others, theirs)| {
                let apart = theirs.is_disjoint(&by);
                if !apart {
                    names.extend(others.iter().cloned());
                    by.extend(theirs);
                }
                apart
            });
            parts.push((names, by));
        }
        parts.sort_by_key(|(_, by)| by.iter().min().copied());
        parts.into_iter().map(|(names, _)| names).collect()
    }

    /// The names that what `n` holds gets to.
    fn below(&self, naming: &Naming, n: &str) -> Vec<String> {
        let from = naming.ns.get_key_value(n).map(|(n, _)| n.as_str());
        self.gets_to(naming, from.into_iter(), &|_| false).into_iter().map(String::from).collect()
    }

    /// Does what `t` is about check in `ns` once it follows this part too, as far as it can tell alone?
    /// `refs` says what it stays on.
    async fn fits(&mut self, ns: &NsMap, base: &EnvBase, refs: &Refs<'_>, t: &Todo, part: &HashSet<String>) -> CbResult<bool> {
        let other = |x: &String| self.other_sort(ns, refs, &Declared::new(), &t.name, (x, self.kind_of(x)?));
        if self.refers_to(&t.hash).iter().any(|x| other(x).is_some()) {
            return Ok(false);
        }
        let Some(d) = self.term(&t.hash) else {
            // A type or a table, which says what is in its way.
            return Ok(part.iter().all(|n| !t.error.contains(&tick(n))));
        };
        let d = self.derived(ns, refs, &t.name, &t.hash, &d, &|_| false);
        let (pending, tables, test) = (Pending::default(), PendingTables::default(), self.kind_of(&t.hash) == Some(Kind::Test));
        self.load_callees(ns, [&d]).await?;
        self.load_reached_by(ns, &pending, &tables, base, &[&d]).await?;
        // The impls that it stays on, and the types that it follows one for which is for another now.
        let (mut older, mut lost) = (ImplsFor::new(), BTreeSet::new());
        for x in self.impls_used(&t.hash) {
            let Some((key, d)) = self.term(&x).and_then(|d| Some((impl_key(&d)?, d))) else { continue };
            match refs.follows(&t.name, &x, 0) {
                None => _ = older.insert(key, (Expr::new(ExprKind::Ref { h: x, d: None }), d)),
                Some(n) => {
                    let now = ns.get(n).and_then(|h| self.impl_for(h));
                    lost.extend(key.split_once('|').filter(|_| now.is_some_and(|now| now != key)).map(|(_, ty)| ty.to_string()));
                }
            }
        }
        let env = Env::with_base(self, ns, &pending, &tables, base).for_saved(true).with_older(older);
        let Ok(r) = check_term(&t.name, &d, test, &env) else { return Ok(false) };
        let mut types = direct_deps(&Def::Fn(Arc::new(r.def))).1;
        for (_, ty, _) in &r.plain {
            walk_type(ty, &mut |t| {
                if let Type::Named { h, .. } = t {
                    types.insert(h.clone());
                }
            });
        }
        Ok(types.is_disjoint(&lost))
    }

    /// The error of `n`, with what else it stays on the older version of.
    fn and_stays(&self, naming: &Naming, n: &str, error: &str) -> String {
        let old = self.uses_old(naming, n);
        let (told, also): (Vec<String>, Vec<String>) = old.keys().map(|n| tick(n)).partition(|n| error.contains(n));
        let more = also.len().saturating_sub(GIVEN);
        let mut names: Vec<String> = also.into_iter().take(GIVEN).collect();
        names.extend((more > 0).then(|| format!("{more} more")));
        let Some(last) = names.pop() else { return error.to_string() };
        let names = if names.is_empty() { last } else { format!("{} and {last}", names.join(", ")) };
        format!("{error}; it {}stays on the old {names}", if told.is_empty() { "" } else { "also " })
    }
}

/// Which of `changes` moved what these names hold, by number, whatever they called it then.
fn movers(changes: &[&Change], mut names: HashSet<String>) -> HashSet<usize> {
    let mut out = HashSet::new();
    for (i, c) in changes.iter().enumerate().rev() {
        for m in &c.moves {
            if m.names().iter().any(|n| names.contains(*n)) {
                out.insert(i);
                if let Move::Rename { from, .. } = m {
                    names.insert(from.clone());
                }
            }
        }
    }
    out
}
