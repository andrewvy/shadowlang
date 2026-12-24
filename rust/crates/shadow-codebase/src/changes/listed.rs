//! Who may look inside an opaque type, where one side let a definition in or took it off while the
//! other gave it another name.
//!
//! A change says so by the name that the definition has there ([`crate::friends`]), but it is the
//! definition that it says it of, whatever that is called by now. A new name only takes the place
//! on the list along, which lets nobody in. So whoever brings the two together writes the list by
//! the names of then. That is one more change which knows of both, as for code that both changed
//! ([`super::both`]).

use super::undo::{Standing, Thing};
use super::{BranchSet, Change, Joined, Move};
use crate::edit::Edited;
use crate::env::{EnvBase, Pending, PendingTables};
use crate::friends::{in_pair, pair};
use crate::{CbResult, Codebase, NsMap};
use indexmap::{IndexMap, IndexSet};
use shadow_lang::typecheck::list;
use std::collections::HashSet;

/// What a change says of a definition: it may look inside a type, or it no longer may.
struct Said<'a> {
    by: &'a Change,
    /// What the change calls it.
    name: &'a str,
    open: bool,
}

/// The names that a change gives others for, each with the last one that it gives.
fn renames_in(c: &Change) -> Vec<(&str, &str)> {
    let mut out: Vec<(&str, &str)> = vec![];
    for m in &c.moves {
        let Move::Rename { from, to, .. } = m else { continue };
        match out.iter_mut().find(|(_, now)| now == from) {
            Some((_, now)) => *now = to,
            None => out.push((from, to)),
        }
    }
    out
}

/// What a change says of the definitions that may look inside the type made as `made`, but for those
/// that it only calls something else.
fn said<'a>(s: &Standing<'a>, c: &'a Change, made: &str) -> Vec<(Thing<'a>, Said<'a>)> {
    let lists: Vec<(&str, bool)> = c.moves.iter().filter_map(|m| m.lists(made).map(|by| (by, matches!(m, Move::Open { .. })))).collect();
    let along: Vec<(&str, &str)> = renames_in(c).into_iter().filter(|(from, to)| lists.contains(&(from, false)) && lists.contains(&(to, true))).collect();
    let own = lists.into_iter().filter(|(name, open)| !along.iter().any(|(from, to)| if *open { to == name } else { from == name }));
    own.filter_map(|(name, open)| Some((thing_of(s, c, name, open)?, Said { by: c, name, open }))).collect()
}

/// The definition that a change means by a name that it puts on a list, or takes off. One that an older
/// build made may not know who gave it that name.
fn thing_of<'a>(s: &Standing<'a>, c: &'a Change, name: &str, open: bool) -> Option<Thing<'a>> {
    let thing = if open { s.thing(c, name) } else { s.thing_before(c, name) };
    thing.or_else(|| s.unknown_to(c, name))
}

/// What changes say of one definition, without those that only say once more what the ones before them
/// did: whoever brings two branches together writes the list by its new name.
fn news<'s, 'a>(s: &Standing<'a>, all: &'s [Said<'a>]) -> Vec<&'s Said<'a>> {
    let mut out: Vec<&Said> = vec![];
    for x in all {
        let before: Vec<&Said> = out.iter().copied().filter(|o| s.knows(x.by, o.by)).collect();
        let last = before.iter().filter(|o| !before.iter().any(|p| p.by.id != o.by.id && s.knows(p.by, o.by)));
        if before.is_empty() || last.clone().any(|o| o.open) != x.open {
            out.push(x);
        }
    }
    out
}

/// Whom a type lets look inside by the names of now.
pub(super) struct List {
    /// What the type is called.
    ty: String,
    pub(super) now: Vec<String>,
    /// Whom others took off, by the names that they have now.
    off: Vec<String>,
}

/// Lists that name some definitions as they were called before others gave them another name.
#[derive(Default)]
pub(super) struct Lists<'a> {
    /// Each by the name that its type was made with.
    pub(super) now: IndexMap<String, List>,
    /// Whom each of these lists has already, but by a change that doesn't know of all that was said of them.
    again: HashSet<(String, String)>,
    /// The changes that say so.
    by: Vec<&'a Change>,
}

impl Codebase {
    /// The changes that gave `name` to what had another one before. Whoever depends on them knows of
    /// all that was said of it by that.
    pub(super) async fn renamers(&self, set: &BranchSet, name: &str) -> CbResult<Vec<String>> {
        let (mut out, mut seen) = (vec![], HashSet::new());
        let mut next = set.movers(name).unwrap_or_default();
        while !next.is_empty() {
            let mut before = vec![];
            for c in self.get_changes(&next).await? {
                if c.moves.iter().any(|m| matches!(m, Move::Rename { to, .. } if to == name)) {
                    out.push(c.id);
                } else if c.moves.iter().any(|m| matches!(m, Move::Move { name: n, .. } if n == name)) {
                    // A change depends on whoever moved the name before.
                    before.extend(c.deps.into_iter().filter(|d| seen.insert(d.clone())));
                }
            }
            next = before;
        }
        Ok(out)
    }

    /// The lists that change where they go by the definitions that the changes say it of, whatever
    /// these are called in `ns`. Whoever settles a conflict about a definition says this too, so until then
    /// it stays as it is, or is as if somebody had, if it is to be `settled`.
    pub(super) async fn lists_by_name<'a>(&mut self, j: &'a Joined, ns: &NsMap, settled: bool) -> CbResult<Lists<'a>> {
        let mut out = Lists::default();
        let pairs: Vec<(&str, &str)> = j.moved.by.keys().filter_map(|n| in_pair(n)).collect();
        let listed: HashSet<&str> = pairs.iter().map(|(_, by)| *by).collect();
        let renames = |c: &Change| renames_in(c).iter().any(|(from, to)| listed.contains(from) || listed.contains(to));
        if listed.is_empty() || !j.all.iter().any(|c| renames(&j.g.nodes[c])) {
            return Ok(out);
        }
        let s = Standing::new(&j.g, &j.all);
        let last = |name: &str| -> Vec<&Change> {
            let also = j.moved.also.get(name).into_iter().flatten();
            j.moved.by.get(name).into_iter().chain(also).filter_map(|c| j.g.nodes.get(c)).collect()
        };
        let new = |c: &Change| !j.have.contains(&c.id);
        let apart = |a: &Change, b: &Change| !s.knows(a, b) && !s.knows(b, a);
        for (made, t) in self.load_opaque_types(ns).await? {
            let movers = s.movers_of(pairs.iter().filter(|(ty, _)| *ty == made).map(|(ty, by)| pair(ty, by)));
            let mut of: IndexMap<Thing, Vec<Said>> = IndexMap::new();
            for (thing, x) in movers.into_iter().flat_map(|c| said(&s, c, &made)) {
                of.entry(thing).or_default().push(x);
            }
            // The definitions that others, who don't know what was said of them, gave another name,
            // each with the names it has by now if it may look inside.
            let mut across: IndexMap<Thing, Vec<String>> = IndexMap::new();
            let (mut again, mut off): (Vec<String>, Vec<String>) = (vec![], vec![]);
            for (thing, all) in of {
                let names = s.names_with(all[0].name);
                let gives = |c: &&Change| renames_in(c).iter().any(|(_, to)| names.contains(*to) && s.thing(c, to) == Some(thing));
                let given: Vec<&Change> = s.movers_of(names.iter().cloned()).into_iter().filter(gives).collect();
                let by: Vec<&Change> = all.iter().map(|x| x.by).chain(given.iter().copied()).collect();
                let all = news(&s, &all);
                if !by.iter().copied().any(new) || !all.iter().any(|x| given.iter().any(|r| apart(x.by, r))) {
                    continue;
                }
                let open = all.iter().filter(|x| !all.iter().any(|o| o.by.id != x.by.id && s.knows(o.by, x.by))).any(|x| x.open);
                let holds = |n: &String| j.moved.defs.is_now(n, thing).unwrap_or_else(|| last(n).first().and_then(|c| s.thing(c, n)) == Some(thing));
                let mut names: Vec<String> = names.iter().filter(|n| ns.contains_key(*n) && holds(n)).cloned().collect();
                if !open {
                    off.append(&mut names);
                }
                let is_known = |n: &&String| {
                    let last = last(&pair(&made, n));
                    by.iter().all(|by| last.iter().any(|c| c.id == by.id || s.knows(c, by)))
                };
                again.extend(names.iter().filter(|n| !is_known(n)).cloned());
                across.insert(thing, names);
                out.by.extend(by);
            }
            let held = |n: &String| !settled && ns.contains_key(n) && j.moved.held.iter().any(|h| h.name == *n);
            // A name that is on the list for another definition too, or for one that nothing tells of, stays.
            let is_of_others = |c: &&Change, n: &String| {
                let open = c.moves.iter().any(|m| matches!(m, Move::Open { .. }) && m.lists(&made) == Some(n.as_str()));
                open && !thing_of(&s, c, n, true).is_some_and(|thing| across.contains_key(&thing))
            };
            let stays = |n: &String| {
                let last = last(&pair(&made, n));
                last.is_empty() || last.iter().any(|c| is_of_others(c, n))
            };
            let stay = t.friends.iter().filter(|n| held(n) || stays(n));
            let now: IndexSet<&String> = stay.chain(across.values().flatten()).collect();
            off.retain(|n| !held(n) && !now.contains(n));
            if !again.is_empty() || !off.is_empty() || now.len() != t.friends.len() || t.friends.iter().any(|n| !now.contains(n)) {
                out.now.insert(made.clone(), List { ty: t.name, now: now.into_iter().cloned().collect(), off });
            }
            out.again.extend(again.into_iter().map(|n| (made.clone(), n)));
        }
        Ok(out)
    }

    /// The change by `author` that writes these lists. None if there is nothing to say. A definition
    /// that is there only because somebody renamed what others took away keeps what it needs.
    ///
    /// It also says once more who is on a list by a new name already, where whoever let it in didn't know
    /// of all that others said of it. So whoever takes it off later knows of that.
    pub(super) async fn write_lists(&mut self, j: &Joined, author: &str) -> CbResult<Option<Change>> {
        let Lists { now, again, by } = self.lists_by_name(j, &j.ns, false).await?;
        let (mut before, mut after) = (j.ns.clone(), j.ns.clone());
        now.iter().for_each(|(made, list)| after.set_friends(made, list.now.clone()));
        let was = self.opaque_types(&j.ns);
        let (pending, tables, base) = (Pending::default(), PendingTables::default(), EnvBase::new(self, &after));
        let mut types = vec![];
        for (made, List { ty, now: mut list, off }) in now {
            let friends = &was[&made].friends;
            for n in friends.iter().chain(&off) {
                let Some(h) = j.ns.get(n).filter(|_| !list.contains(n)) else { continue };
                if self.check_stored(n, h, &after, &pending, &tables, &base).await?.is_err() {
                    list.push(n.clone());
                }
            }
            let without: Vec<String> = friends.iter().filter(|n| !again.contains(&(made.clone(), n.to_string()))).cloned().collect();
            if list.len() != without.len() || list.iter().any(|n| !without.contains(n)) {
                types.push(ty);
            }
            before.set_friends(&made, without);
            after.set_friends(&made, list);
        }
        if types.is_empty() {
            return Ok(None);
        }
        let Joined { g, all, moved, .. } = j;
        let set = BranchSet {
            heads: vec![],
            legacy: g.legacy_frontier(all),
            by: moved.by.clone(),
            also: moved.also.clone(),
            beside: moved.beside.clone(),
            held: moved.held.clone(),
        };
        let r = Edited { ns: after, on: Standing::new(g, all).newest(by.into_iter()), ..Edited::default() };
        let (title, time) = (format!("Keep who may look inside {}", list(&types)), (self.clock)());
        Ok(Some(self.change_of(&set, &before, &r, author, &title, &time).await?))
    }
}
