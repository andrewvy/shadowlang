//! Which definition a name stands for, where names come up twice.
//!
//! A change says what it did by name. As long as a name is given once and taken away once, that says
//! it all: whoever used it meant the one thing that ever had it. But one side may rename a definition
//! that the other one renames too, or deletes, or whose name it gives to something else. What each of
//! them did then is about the definition that they saw there, whatever has the name by now.
//!
//! So for the names that come up twice, and those that renames link them to, [`Defs`] works out what
//! each change saw under them, and from that what all of them made of each definition:
//!
//! * A definition has every name that it got, until somebody who knows of that name takes it away.
//!   What somebody does to it is done to all of these, also to those that they didn't know of. Only
//!   whoever knew it by several names does it to the one that they changed.
//! * Whoever deletes it takes away the names that they know of. If it got another one elsewhere, it
//!   goes on by that. If somebody else changed it, that is a conflict.
//! * Two definitions that get the same name are a conflict. While it lasts, the one that got it first
//!   has it, and the other goes on by the name that it had. That is also how it is settled, unless
//!   there is no such name.
//! * Code calls the definition that it was written for, by the name that this has now, or of several
//!   the one that it got first. If the definition is gone, the code stays on it, also where the name
//!   is something else's by now.

use super::undo::{self, Left, Thing};
use super::{Candidate, Change, Graph, Held, Marks, Move, Moved, Wrote};
use crate::names::{Renamed, gone_name, is_gone_name};
use crate::{Called, NsMap};
use indexmap::{IndexMap, IndexSet};
use serde::Serialize;
use shadow_core::ast::plain_name;
use shadow_core::hash::utf16_cmp;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// A definition by a name that it was given.
#[derive(Debug, Clone)]
struct Node {
    name: String,
    /// The change that gave it the name.
    by: usize,
    /// The one that has the name in one of its moves.
    said: usize,
    /// What it was before, by the names that it had then. Nothing if the change added it.
    from: Vec<usize>,
    /// Did it only keep this name, as the one that it was to get went to something else?
    kept: bool,
    /// What changes renamed it to, the one made first first.
    to: Vec<usize>,
}

/// What changes did to definitions whose names belong together.
#[derive(Debug, Clone, Default)]
struct Group {
    wrote: Vec<Did>,
    took: Vec<Did>,
    /// The changes that left out what another one wrote, and which of these that is.
    left_out: Vec<(usize, usize)>,
}

/// What a change did to a definition.
#[derive(Debug, Clone)]
struct Did {
    by: usize,
    /// What to: all names that whoever did it knew it by, now or before, as far as they left no other
    /// one of them as it was.
    to: Vec<usize>,
    /// What they wrote. None: they took it away.
    wrote: Option<Code>,
}

/// What a change wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Code {
    by: usize,
    /// The name that it wrote it under.
    name: String,
    pub(super) hash: String,
}

/// One of the things that a definition may be, or that a name may hold.
#[derive(Debug, Clone, PartialEq, Eq)]
struct May {
    node: usize,
    /// The change that says so: the one that wrote it, or gave that a new name, or took it away.
    by: usize,
    be: Option<Code>,
}

/// What some changes left of a definition.
struct Is {
    /// Several where it is in conflict.
    may: Vec<May>,
    /// The changes that whoever changes it next has to know of: none of them knows of another.
    last: Vec<usize>,
    /// One that took it away, and didn't know of this name.
    gone: Option<usize>,
}

/// What has a name.
#[derive(Debug, Clone)]
struct Has {
    node: usize,
    code: Code,
}

/// A definition that somebody deleted, and that goes on by another name which they didn't know of.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct GoesOn {
    pub name: String,
    /// What it was called where it was deleted.
    pub was: String,
    /// The change that deleted it.
    pub by: String,
}

/// What the names are for whoever knows only of some of the changes.
#[derive(Debug, Clone, Default)]
pub(super) struct View {
    known: Marks,
    has: IndexMap<String, Has>,
    /// What each definition that is there goes by.
    called: HashMap<usize, String>,
    /// The names in conflict.
    open: IndexMap<String, Vec<May>>,
    /// The changes that moved each name last.
    last: HashMap<String, Vec<usize>>,
    pub(super) goes_on: Vec<GoesOn>,
}

/// Whether a conflict between what some changes left is settled by what others took back: given all
/// changes that ever moved it, it puts the one first that counts, or leaves those out that don't.
pub(super) type Settles<'s> = dyn Fn(&[&str], &mut Vec<Candidate>) -> bool + 's;

/// Nobody took anything back.
pub(super) fn nobody(_: &[&str], _: &mut Vec<Candidate>) -> bool {
    false
}

/// The definitions whose names come up twice among some changes.
#[derive(Debug, Clone, Default)]
pub(super) struct Defs {
    /// All that ever had each name, and the group of names that it belongs to.
    names: IndexMap<String, (Vec<usize>, usize)>,
    nodes: Vec<Node>,
    groups: Vec<Group>,
    /// The changes that move any of the names, in the order they apply. Each goes by its place here.
    changes: Vec<String>,
    at: HashMap<String, usize>,
    /// When each was made.
    time: Vec<(String, String)>,
    /// What each knows of, itself among it.
    knows: Vec<Arc<Marks>>,
    /// The same of every change, also of those that move none of the names.
    known: HashMap<String, Arc<Marks>>,
    /// What all of them give.
    now: View,
}

/// The name that a move takes away, and the one that it gives.
fn given(m: &Move) -> [Option<&str>; 2] {
    match m {
        Move::Add { name, .. } => [None, Some(name)],
        Move::Delete { name, .. } => [Some(name), None],
        Move::Rename { from, to, .. } => [Some(from), Some(to)],
        _ => [None, None],
    }
}

/// The names that are given or taken away more than once, and those that renames link them to, each
/// with the number of its group.
fn twice<'a>(changes: &[&'a Change]) -> IndexMap<&'a str, usize> {
    let mut times: HashMap<&str, [usize; 2]> = HashMap::new();
    let mut linked: HashMap<&str, Vec<&str>> = HashMap::new();
    for m in changes.iter().flat_map(|c| &c.moves).map(given) {
        if let [Some(from), Some(to)] = m {
            linked.entry(from).or_default().push(to);
            linked.entry(to).or_default().push(from);
        }
        for (side, name) in m.into_iter().enumerate() {
            name.into_iter().for_each(|n| times.entry(n).or_default()[side] += 1);
        }
    }
    let mut first: Vec<&str> = times.into_iter().filter(|(_, n)| n.iter().any(|n| *n > 1)).map(|(name, _)| name).collect();
    first.sort_unstable();
    let (mut out, mut groups) = (IndexMap::new(), 0);
    for name in first {
        let mut due = vec![name];
        while let Some(n) = due.pop() {
            if !out.contains_key(n) {
                out.insert(n, groups);
                due.extend(linked.get(n).into_iter().flatten());
            }
        }
        groups = out.values().max().map_or(0, |last| last + 1);
    }
    out
}

impl Defs {
    /// For changes in this order, of which only what those did is looked at that `counts` says so of.
    pub(super) fn new(g: &Graph, order: &[String], counts: &dyn Fn(&Change) -> bool) -> Defs {
        let changes: Vec<&Change> = order.iter().map(|id| &g.nodes[id]).collect();
        let counted: Vec<&Change> = changes.iter().copied().filter(|c| counts(c)).collect();
        let mut out = Defs::default();
        for (name, group) in twice(&counted) {
            out.names.insert(name.to_string(), (vec![], group));
            out.groups.resize_with(out.groups.len().max(group + 1), Group::default);
        }
        if out.names.is_empty() {
            return out;
        }
        for c in changes {
            let mut knows = out.known_to(c.deps.iter());
            let kept = c.undo.iter().flat_map(|u| u.kept.keys());
            if counts(c) && c.moves.iter().flat_map(Move::names).chain(kept.map(String::as_str)).any(|n| out.has(n)) {
                knows = out.add(g, c, &knows);
            }
            out.known.insert(c.id.clone(), knows);
        }
        out
    }

    /// What whoever has some changes, and all that these depend on, knows of.
    pub(super) fn known_to<'c>(&self, changes: impl Iterator<Item = &'c String>) -> Arc<Marks> {
        let mut all: Vec<&Arc<Marks>> = vec![];
        for known in changes.filter_map(|c| self.known.get(c)) {
            if !all.iter().any(|k| Arc::ptr_eq(k, known)) {
                all.push(known);
            }
        }
        match all[..] {
            [] => Arc::default(),
            [one] => one.clone(),
            _ => {
                let mut out = Marks::default();
                all.into_iter().for_each(|k| out.add(Marks::clone(k)));
                Arc::new(out)
            }
        }
    }

    /// What whoever has just these changes knows of.
    pub(super) fn known_in(&self, changes: &HashSet<String>) -> Marks {
        let mut out = Marks::default();
        changes.iter().filter_map(|c| self.at.get(c)).for_each(|i| _ = out.mark(*i));
        out
    }

    /// Is this one of the names?
    pub(super) fn has(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    /// Does this move one of the names?
    pub(super) fn moves(&self, m: &Move) -> bool {
        !self.names.is_empty() && m.names().iter().any(|n| self.has(n))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Add a change that knows only of these before it, with what each of its moves did.
    fn add(&mut self, g: &Graph, c: &Change, before: &Marks) -> Arc<Marks> {
        let i = self.changes.len();
        let mut known = before.clone();
        known.mark(i);
        self.changes.push(c.id.clone());
        self.at.insert(c.id.clone(), i);
        self.time.push(c.order_key());
        self.knows.push(Arc::new(known));
        for m in &c.moves {
            let mut had = match m {
                Move::Add { name, .. } | Move::Move { name, .. } | Move::Delete { name, .. } if self.has(name) => self.by_name(g, i, before, name),
                _ => vec![],
            };
            match m {
                m if !self.moves(m) => {}
                Move::Add { name, hash } | Move::Move { name, to: hash, .. } => {
                    let mut is = if matches!(m, Move::Add { .. }) { self.is_to_get(name, i) } else { self.take(name, i) };
                    if is.is_empty() {
                        // What was deleted is there again.
                        had.extend(if c.undo.is_some() { self.last_gone(name, i) } else { None });
                        is = vec![self.give((name, i), i, had)];
                    }
                    self.done(i, is, Some(Code { by: i, name: name.clone(), hash: hash.clone() }));
                }
                Move::Rename { from, to, hash } => {
                    let is = self.take(from, i);
                    let there = self.is_to_get(to, i);
                    if !there.is_empty() {
                        self.done(i, there, None);
                    }
                    let was = if c.undo.is_some() { self.last_gone(to, i) } else { None };
                    let new = self.give((to, i), i, is.iter().copied().chain(was).collect());
                    if is.is_empty() {
                        self.done(i, vec![new], Some(Code { by: i, name: to.clone(), hash: hash.clone() }));
                    }
                    self.goes_along(i, &is, new);
                }
                Move::Delete { name, .. } => {
                    let is = self.take(name, i);
                    if !is.is_empty() {
                        self.done(i, is, None);
                    }
                }
                Move::Open { .. } | Move::Close { .. } => {}
            }
        }
        for (name, is) in c.undo.iter().flat_map(|u| &u.kept) {
            let here = if self.has(name) { self.take(name, i) } else { vec![] };
            let Some(first) = here.first() else { continue };
            match is.as_ref().map(|h| self.kept(*first, before, h)) {
                Some(None) => {}
                wrote => self.done(i, here, wrote.flatten()),
            }
        }
        self.knows[i].clone()
    }

    /// Give a definition a name, which that change said, and which was these before.
    fn give(&mut self, (name, said): (&str, usize), by: usize, from: Vec<usize>) -> usize {
        let new = self.nodes.len();
        self.nodes.push(Node { name: name.to_string(), by, said, from: from.clone(), kept: false, to: vec![] });
        self.names[name].0.push(new);
        for was in from {
            let mut to = std::mem::take(&mut self.nodes[was].to);
            to.push(new);
            to.sort_by(|a, b| self.time[self.nodes[*a].by].cmp(&self.time[self.nodes[*b].by]));
            self.nodes[was].to = to;
        }
        new
    }

    /// What change `i` did before to what one of these is by its new name is done to that too.
    fn goes_along(&mut self, i: usize, was: &[usize], new: usize) {
        let group = self.group(new);
        let Group { wrote, took, .. } = &mut self.groups[group];
        let its = wrote.iter_mut().chain(took).filter(|d| d.by == i && d.to.iter().any(|n| was.contains(n)));
        its.for_each(|d| d.to.push(new));
    }

    fn done(&mut self, by: usize, to: Vec<usize>, wrote: Option<Code>) {
        let group = self.group(to[0]);
        let to = self.known_as(to, &self.knows[by]);
        let group = &mut self.groups[group];
        if wrote.is_some() { &mut group.wrote } else { &mut group.took }.push(Did { by, to, wrote });
    }

    /// What change `i` finds under a name, to do something to it. Another definition that was to get
    /// the name keeps the one that it goes by.
    fn take(&mut self, name: &str, i: usize) -> Vec<usize> {
        let known = self.knows[i].clone();
        let here = self.alive(name, &known);
        if here.len() == 1 || here.is_empty() && !self.may_go_by(name, &known) {
            return here;
        }
        let view = self.view(Marks::clone(&known), &nobody, Some(self.names[name].1));
        let goes_by = |n: usize| self.goes_by(&view, n).filter(|(_, by)| *by != name);
        let (others, mut is): (Vec<_>, Vec<_>) = here.into_iter().map(|n| (n, goes_by(n))).partition(|(_, by)| by.is_some());
        let mut is: Vec<usize> = is.drain(..).map(|(n, _)| n).collect();
        for (other, by) in others {
            let Some((n, by)) = by else { continue };
            let said = if n == other { self.nodes[other].from[0] } else { n };
            let keeps = self.give((by, self.nodes[said].said), i, vec![other]);
            self.nodes[keeps].kept = true;
            self.goes_along(i, &[other], keeps);
        }
        // What the name holds comes first.
        let first = view.has.get(name).map(|h| h.node);
        is.sort_by_key(|n| Some(*n) != first);
        if is.is_empty() {
            is.extend(first);
        }
        is
    }

    /// What was to get a name that change `i` gives to something else. Nothing had it for whoever made that,
    /// so this was a conflict, and they may not know why something else goes by another name.
    fn is_to_get(&mut self, name: &str, i: usize) -> Vec<usize> {
        if self.alive(name, &self.knows[i]).is_empty() { vec![] } else { self.take(name, i) }
    }

    /// Whoever saw no name come up twice went by the names alone: if somebody changed a definition that
    /// had another name by then, that was a conflict, by the older name. What change `i` did to that
    /// leaves out what they had changed, and goes on from what this returns, if the definition was gone.
    fn by_name(&mut self, g: &Graph, i: usize, before: &Marks, name: &str) -> Vec<usize> {
        let Some((was, others)) = self.went_by_name(g, before, name) else { return vec![] };
        let group = self.group(was);
        self.groups[group].left_out.extend(others.into_iter().map(|at| (i, at)));
        let known = self.knows[i].clone();
        let ends = self.ends(was, &known);
        if ends.iter().all(|n| self.is_gone(*n, &known)) { ends } else { vec![] }
    }

    /// Was there such a conflict by this name for whoever knows only of `known`, and saw no name come up
    /// twice? The definition that had the name, and what was done to it beside the new name.
    fn went_by_name(&self, g: &Graph, known: &Marks, name: &str) -> Option<(usize, Vec<usize>)> {
        let mut nodes = self.names[name].0.iter().copied().filter(|n| known.has(self.nodes[*n].by));
        let (Some(was), None) = (nodes.next(), nodes.next()) else { return None };
        let gave = self.nodes[was].to.iter().map(|to| self.nodes[*to].by).find(|by| known.has(*by))?;
        let apart = |one: usize, other: usize| !self.knows[one].has(other) && !self.knows[other].has(one);
        let wrote = self.groups[self.group(was)].wrote.iter().enumerate();
        let others: Vec<usize> = wrote.filter(|(_, d)| known.has(d.by) && apart(gave, d.by) && d.to.contains(&was)).map(|(at, _)| at).collect();
        let there = || (0..self.changes.len()).filter(|x| known.has(*x)).map(|x| &g.nodes[&self.changes[x]]).collect::<Vec<_>>();
        (!others.is_empty() && !twice(&there()).contains_key(name)).then_some((was, others))
    }

    /// What was changed by whoever left a name as it is: what it held for those who know only of `before`.
    fn kept(&self, n: usize, before: &Marks, hash: &str) -> Option<Code> {
        let may = self.is(n, before, &nobody).map(|is| is.may).unwrap_or_default();
        let codes = || may.iter().filter_map(|m| m.be.as_ref());
        codes().find(|c| c.hash == hash).or(codes().next()).cloned()
    }

    /// Those with this name for whoever knows only of the changes `known`, whatever it holds.
    fn alive(&self, name: &str, known: &Marks) -> Vec<usize> {
        let Some((nodes, _)) = self.names.get(name) else { return vec![] };
        nodes.iter().copied().filter(|n| self.is_here(*n, known) && !self.is_gone(*n, known)).collect()
    }

    /// Did a definition get this name, and no other one since, as far as `known` goes?
    fn is_here(&self, n: usize, known: &Marks) -> bool {
        known.has(self.nodes[n].by) && !self.nodes[n].to.iter().any(|to| known.has(self.nodes[*to].by))
    }

    /// May a definition go by this name that was to get another one, which something else has?
    fn may_go_by(&self, name: &str, known: &Marks) -> bool {
        let to = self.names[name].0.iter().flat_map(|n| &self.nodes[*n].to);
        let mut to = to.filter(|to| self.is_here(**to, known));
        to.any(|to| self.alive(&self.nodes[*to].name, known).len() > 1)
    }

    /// The last definition with this name that change `i` knows to be gone.
    fn last_gone(&self, name: &str, i: usize) -> Option<usize> {
        let known = &self.knows[i];
        self.names[name].0.iter().copied().rfind(|n| self.is_here(*n, known) && self.is_gone(*n, known))
    }

    fn is_gone(&self, n: usize, known: &Marks) -> bool {
        let took = |d: &Did| known.has(d.by) && self.is_to(d, n);
        self.groups[self.group(n)].took.iter().any(took) && self.is(n, known, &nobody).is_none()
    }

    fn group(&self, n: usize) -> usize {
        self.names[&self.nodes[n].name].1
    }

    /// Was this done to a definition by this name too? It was if whoever did it knew it by one that
    /// it had before.
    fn is_to(&self, d: &Did, n: usize) -> bool {
        self.nearest(n, &self.knows[d.by]).iter().any(|n| d.to.contains(n))
    }

    /// What a definition is for whoever knows only of the changes `known`: this name, or what it had
    /// before that.
    fn nearest(&self, n: usize, known: &Marks) -> Vec<usize> {
        let (mut out, mut due) = (vec![], vec![n]);
        while let Some(n) = due.pop() {
            match known.has(self.nodes[n].by) {
                true => out.push(n),
                false => due.extend(&self.nodes[n].from),
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// These, and all that they were before, as far as nothing else has come of that for whoever knows
    /// only of `known`.
    fn known_as(&self, mut these: Vec<usize>, known: &Marks) -> Vec<usize> {
        let (its, mut next) = (these.clone(), 0);
        while let Some(n) = these.get(next).copied() {
            for was in &self.nodes[n].from {
                if !these.contains(was) && self.become_of(*was, known).iter().all(|n| its.contains(n)) {
                    these.push(*was);
                }
            }
            next += 1;
        }
        these
    }

    /// All that is there of a definition for whoever knows only of `known`.
    fn become_of(&self, n: usize, known: &Marks) -> Vec<usize> {
        self.ends(n, known).into_iter().filter(|n| !self.is_gone(*n, known)).collect()
    }

    /// The last names that a definition got, whether it is there or not.
    fn ends(&self, n: usize, known: &Marks) -> Vec<usize> {
        if self.is_here(n, known) {
            return vec![n];
        }
        let to = self.nodes[n].to.iter().filter(|to| known.has(self.nodes[**to].by));
        to.flat_map(|to| self.ends(*to, known)).collect()
    }

    /// The changes that gave a definition its other names, for whoever knows only of `known`.
    fn others(&self, n: usize, known: &Marks) -> BTreeSet<usize> {
        let (mut out, mut due) = (BTreeSet::new(), vec![n]);
        while let Some(was) = due.pop() {
            out.extend(self.ends(was, known).into_iter().filter(|end| *end != n).flat_map(|end| self.givers(end, &|_| true)));
            due.extend(&self.nodes[was].from);
        }
        out
    }

    /// The changes that gave a definition this name, and those that it had before, as far as these count.
    fn givers(&self, n: usize, counts: &dyn Fn(&Node) -> bool) -> BTreeSet<usize> {
        let (mut out, mut due) = (BTreeSet::new(), vec![n]);
        while let Some(n) = due.pop() {
            let node = &self.nodes[n];
            out.extend(counts(node).then_some(node.by));
            due.extend(&node.from);
        }
        out
    }

    /// Those of some changes that none of the others knows of, the one made first first.
    fn last(&self, of: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let mut out: Vec<usize> = vec![];
        for i in of.into_iter().collect::<BTreeSet<_>>().into_iter().rev() {
            if !out.iter().any(|o| self.knows[*o].has(i)) {
                out.push(i);
            }
        }
        out.sort_by(|a, b| self.time[*a].cmp(&self.time[*b]));
        out
    }

    /// What is there of a definition by this name for whoever knows only of the changes `known`. None if
    /// it is gone.
    fn is(&self, n: usize, known: &Marks, settles: &Settles) -> Option<Is> {
        let Group { wrote, took, left_out } = &self.groups[self.group(n)];
        let counts = |d: &&Did| known.has(d.by) && self.is_to(d, n);
        let is_in = |at: &usize| !left_out.iter().any(|(by, out)| out == at && known.has(*by));
        let every: Vec<(usize, &Did)> = wrote.iter().enumerate().filter(|(_, d)| counts(d)).collect();
        let wrote: Vec<&Did> = every.iter().filter(|(at, _)| is_in(at)).map(|(_, d)| *d).collect();
        let took: Vec<&Did> = took.iter().filter(counts).collect();
        let movers: IndexSet<usize> = wrote.iter().chain(&took).map(|d| d.by).collect();
        let gave = self.givers(n, &|_| true);
        let named = self.givers(n, &|n| !n.kept);
        let knows = |one: usize, other: usize| one != other && self.knows[one].has(other);
        // Whoever changed it or gave it a name after it was deleted has it back.
        let is_back = |d: &&Did| wrote.iter().map(|w| &w.by).chain(&named).any(|by| knows(*by, d.by));
        let took: Vec<&Did> = took.into_iter().filter(|d| !is_back(d)).collect();
        let is_known = |by: usize| took.iter().any(|d| d.by == by || knows(d.by, by));
        let mut apart: Vec<&Did> = wrote.iter().copied().filter(|w| !is_known(w.by)).collect();
        // Whoever left it as those knew it who took it away changed nothing of that.
        let of = |by: Vec<usize>| -> HashSet<&str> {
            every.iter().filter(|(_, w)| by.contains(&w.by)).filter_map(|(_, w)| Some(w.wrote.as_ref()?.hash.as_str())).collect()
        };
        let seen = |took: &&Did| of(self.last(every.iter().map(|(_, w)| w.by).filter(|by| knows(took.by, *by))));
        let as_seen = of(self.last(apart.iter().map(|w| w.by))).iter().all(|is| took.iter().any(|took| seen(took).contains(is)));
        if as_seen {
            apart.clear();
        }
        if !apart.is_empty() && !took.is_empty() && named.iter().all(|by| is_known(*by)) && self.goes_on_as(n, &took, &apart, known) {
            return None;
        }
        let last = self.last(movers.iter().chain(&gave).copied());
        // The last thing that each change did is what counts.
        let left_by = |did: Vec<&Did>| {
            let its: HashMap<usize, &Did> = did.into_iter().map(|d| (d.by, d)).collect();
            let mut may: Vec<May> = self.last(its.keys().copied()).into_iter().map(|by| May { node: n, by, be: its[&by].wrote.clone() }).collect();
            if differ(&may) {
                let movers: Vec<&str> = movers.iter().map(|by| self.changes[*by].as_str()).collect();
                let mut left: Vec<Candidate> = may.iter().map(|m| self.candidate(m)).collect();
                let settled = settles(&movers, &mut left);
                left.truncate(if settled { 1 } else { left.len() });
                may.retain(|m| left.iter().any(|c| c.change == self.changes[m.by]));
            }
            may
        };
        let mut may = match took.is_empty() || apart.is_empty() {
            true => vec![],
            // Somebody else changed it.
            false => left_by(wrote.iter().chain(&took).copied().collect()),
        };
        let mut gone = None;
        if may.iter().all(|m| m.be.is_none()) {
            if !took.is_empty() && named.iter().all(|by| is_known(*by)) {
                return None;
            }
            gone = took.first().map(|d| d.by);
            may = left_by(wrote.iter().filter(|w| took.is_empty() || as_seen || is_known(w.by)).copied().collect());
        }
        // One that somebody renamed since is there because of that.
        for m in &mut may {
            m.by = last.iter().copied().find(|by| named.contains(by) && knows(*by, m.by)).unwrap_or(m.by);
        }
        Some(Is { may, last, gone })
    }

    /// Is a definition there by another name too, which nobody knew of who took this one away? What
    /// others did to it meanwhile is told by that one then.
    fn goes_on_as(&self, n: usize, took: &[&Did], apart: &[&Did], known: &Marks) -> bool {
        let group = self.group(n);
        let mut others = self.names.values().filter(|(_, of)| *of == group).flat_map(|(nodes, _)| nodes).filter(|m| **m != n && self.is_here(**m, known));
        others.any(|m| {
            let goes_on = took.iter().all(|d| self.is_to(d, *m) && !self.knows[d.by].has(self.nodes[*m].by));
            goes_on && apart.iter().all(|w| self.is_to(w, *m))
        })
    }

    fn candidate(&self, m: &May) -> Candidate {
        Candidate { change: self.changes[m.by].clone(), hash: m.be.as_ref().map(|c| c.hash.clone()) }
    }

    /// The names for whoever knows only of the changes `known`, all of them or those of a group.
    pub(super) fn view(&self, known: Marks, settles: &Settles, group: Option<usize>) -> View {
        let mut out = View { known, ..View::default() };
        let mut others: Vec<(usize, Is)> = vec![];
        for (name, (nodes, _)) in self.names.iter().filter(|(_, (_, of))| group.is_none_or(|group| group == *of)) {
            let here = nodes.iter().copied().filter(|n| self.is_here(*n, &out.known));
            let mut here: Vec<(usize, Is)> = here.filter_map(|n| Some((n, self.is(n, &out.known, settles)?))).collect();
            if here.is_empty() {
                continue;
            }
            self.once_more(&mut here);
            let mut may: Vec<May> = here.iter().flat_map(|(_, is)| &is.may).cloned().collect();
            may.sort_by(|a, b| self.time[a.by].cmp(&self.time[b.by]));
            let first = may[0].clone();
            let is_same = |m: &May| m.node == first.node || m.be.as_ref().map(|c| &c.hash) == first.be.as_ref().map(|c| &c.hash);
            let is_first = |is: &Is| is.may.is_empty() || is.may.iter().any(is_same);
            out.last.insert(name.clone(), self.last(here.iter().flat_map(|(_, is)| &is.last).copied()));
            for (n, is) in here {
                if let Some(by) = is.gone {
                    let of = self.groups[self.group(n)].took.iter().find(|d| d.by == by && self.is_to(d, n));
                    let was = of.map(|d| self.nodes[d.to[0]].name.clone()).unwrap_or_default();
                    out.goes_on.push(GoesOn { name: name.clone(), was, by: self.changes[by].clone() });
                }
                match self.nodes[n].from.is_empty() || is_first(&is) {
                    true => _ = out.called.insert(n, name.clone()),
                    false => others.push((n, is)),
                }
            }
            if let Some(code) = first.be {
                out.has.insert(name.clone(), Has { node: first.node, code });
            }
            if differ(&may) {
                out.open.insert(name.clone(), once(may));
            }
        }
        // What was to get a name that something else has goes by the one that it had.
        others.sort_by(|(_, a), (_, b)| self.time[a.may[0].by].cmp(&self.time[b.may[0].by]));
        for (n, Is { may, last, .. }) in others {
            let had = &self.nodes[self.nodes[n].from[0]].name;
            if out.last.contains_key(had) || self.is_by(&out, n).is_some() {
                out.called.insert(n, self.nodes[n].name.clone());
                continue;
            }
            out.called.insert(n, had.clone());
            out.last.insert(had.clone(), last);
            if let Some(code) = may[0].be.clone() {
                out.has.insert(had.clone(), Has { node: n, code });
            }
            if differ(&may) {
                out.open.insert(had.clone(), once(may));
            }
        }
        out
    }

    /// Several may have got one name from the same definition, each from somebody who didn't know of the
    /// others. What was done to it by one of these goes for all of them, so one that has nothing but what
    /// is known there has nothing to say.
    fn once_more(&self, here: &mut [(usize, Is)]) {
        for i in 0..here.len() {
            let is_known = |(o, is): &(usize, Is)| {
                let known = |m: &May| {
                    let Some(code) = &m.be else { return false };
                    let to_it = self.groups[self.group(*o)].wrote.iter().any(|d| d.by == code.by && d.wrote.as_ref() == Some(code) && self.is_to(d, *o));
                    to_it && is.may.iter().any(|by| by.be.as_ref().is_some_and(|c| c.by != code.by && self.knows[c.by].has(code.by)))
                };
                here[i].1.may.iter().all(known)
            };
            if here.iter().enumerate().any(|(o, other)| o != i && is_known(other)) {
                here[i].1.may.clear();
            }
        }
    }

    /// What a definition is called there: of several names the one that it got first, but not one that
    /// something else has if there is another.
    fn called<'b>(&self, view: &'b View, n: usize) -> Option<&'b str> {
        self.goes_by(view, n).map(|(_, name)| name)
    }

    /// The same, with the definition by that name. Where that name is gone or something else has it, another
    /// one that it got elsewhere counts.
    fn goes_by<'b>(&self, view: &'b View, n: usize) -> Option<(usize, &'b str)> {
        self.is_by(view, n).or_else(|| self.first_by(view, n, &|_, _| true))
    }

    /// The first of its names that it has there, with nothing else in its place.
    fn is_by<'b>(&self, view: &'b View, n: usize) -> Option<(usize, &'b str)> {
        self.first_by(view, n, &|n, name| view.has.get(name).is_some_and(|h| h.node == n || self.is_kin(h.node, n)))
    }

    fn first_by<'b>(&self, view: &'b View, n: usize, counts: &dyn Fn(usize, &str) -> bool) -> Option<(usize, &'b str)> {
        let mut due = vec![n];
        while let Some(n) = due.pop() {
            match view.called.get(&n) {
                Some(name) if counts(n, name) => return Some((n, name)),
                Some(_) => {}
                None => due.extend(self.nodes[n].to.iter().rev()),
            }
        }
        self.nodes[n].from.iter().find_map(|was| self.first_by(view, *was, counts))
    }

    /// Did these come from one definition?
    fn is_kin(&self, one: usize, other: usize) -> bool {
        let all = |n: usize| {
            let (mut out, mut next) = (vec![n], 0);
            while let Some(n) = out.get(next) {
                let from = self.nodes[*n].from.iter().filter(|was| !out.contains(was)).copied().collect::<Vec<_>>();
                out.extend(from);
                next += 1;
            }
            out
        };
        let of = all(one);
        all(other).iter().any(|n| of.contains(n))
    }

    /// Does this name hold the definition that a change added, and as what? None if the name comes up once.
    pub(super) fn is_now(&self, name: &str, (added, as_what): Thing) -> Option<bool> {
        let (_, group) = self.names.get(name)?;
        let is = |n: &usize| self.changes[self.nodes[*n].by] == added && self.nodes[*n].name == as_what;
        let first = self.names.get(as_what).filter(|(_, of)| of == group).and_then(|(nodes, _)| nodes.iter().copied().find(is));
        let has = self.now.has.get(name).map(|h| h.node);
        Some(first.is_some_and(|first| has.is_some_and(|has| self.is_kin(first, has))))
    }

    /// The definition that a name is for whoever knows only of the changes `known`, or was.
    fn meant(&self, name: &str, known: &Marks) -> Option<usize> {
        let (nodes, group) = self.names.get(name)?;
        let here = self.alive(name, known);
        if here.len() != 1 && (!here.is_empty() || self.may_go_by(name, known)) {
            let view = self.view(known.clone(), &nobody, Some(*group));
            if let Some(has) = view.has.get(name) {
                return Some(has.node);
            }
        }
        here.first().copied().or_else(|| nodes.iter().copied().rfind(|n| known.has(self.nodes[*n].by)))
    }

    /// What `ns` calls the thing that whoever made `change` calls `name`. If it is gone while something
    /// else has the name there, that is a name that nothing has.
    pub(super) fn now_in(&self, name: &str, change: &str, ns: &NsMap) -> String {
        let known = self.known.get(change);
        let n = known.and_then(|known| if is_gone_name(name) { self.was_gone(name, known) } else { self.meant(name, known) });
        match n.map(|n| self.called(&self.now, n)) {
            Some(Some(now)) => now.to_string(),
            Some(None) if ns.contains_key(name) => gone_name(name),
            _ => name.to_string(),
        }
    }

    /// The same, but where whoever made that change knew of no other name, by the first of those which it
    /// has, as far as it is the same by both.
    pub(super) fn as_one(&self, name: &str, change: &str, ns: &NsMap) -> String {
        let now = self.now_in(name, change, ns);
        let known = self.known.get(change);
        let Some((known, mut n)) = known.and_then(|known| Some((known, self.meant(name, known)?))) else { return now };
        while let [was] = self.nodes[n].from[..]
            && self.ends(was, known).len() == 1
        {
            n = was;
        }
        let is = |name: &str| self.now.has.get(name).map(|h| &h.code);
        self.called(&self.now, n).filter(|first| is(first) == is(&now)).map_or(now, str::to_string)
    }

    /// The definition with this name ([`gone_name`]) that was gone for whoever knows only of the changes
    /// `known`, and that code was left on. None if there were several.
    fn was_gone(&self, name: &str, known: &Marks) -> Option<usize> {
        let (nodes, _) = self.names.get(plain_name(name))?;
        let gone = nodes.iter().copied().filter(|n| known.has(self.nodes[*n].by) && self.become_of(*n, known).is_empty());
        let gone: IndexMap<Vec<usize>, usize> = gone.map(|n| (self.ends(n, known), n)).collect();
        if gone.len() == 1 { gone.into_values().next() } else { None }
    }

    /// Work out what all of the changes give, and say it: `last` are the ones that moved each name last,
    /// as far as the names tell.
    pub(super) fn tell(&mut self, g: &Graph, last: &IndexMap<String, Vec<Candidate>>, out: &mut Moved, settles: &Settles) {
        self.now = self.view(Marks::first(self.changes.len()), settles, None);
        self.say(g, &self.now, last, out);
    }

    /// Say what some of the changes give.
    pub(super) fn say(&self, g: &Graph, view: &View, last: &IndexMap<String, Vec<Candidate>>, out: &mut Moved) {
        for name in self.names.keys() {
            let by_name = last.get(name).into_iter().flatten().map(|c| self.at[&c.change]);
            let mut movers = self.last(by_name.chain(view.last.get(name).into_iter().flatten().copied()));
            let others = self.last(self.beside(g, view, name, &movers));
            let others = others.into_iter().filter(|i| !movers.iter().any(|m| self.knows[*m].has(*i)));
            let others: Vec<String> = others.map(|i| self.changes[i].clone()).collect();
            if !others.is_empty() {
                out.beside.insert(name.clone(), others);
            }
            let Some(may) = view.open.get(name) else {
                let wrote = view.has.get(name).map(|h| h.code.by);
                movers.sort_by_key(|i| wrote.is_some_and(|by| !self.knows[*i].has(by)));
                let mut movers = movers.into_iter().map(|i| self.changes[i].clone());
                let Some(first) = movers.next() else { continue };
                out.by.insert(name.clone(), first);
                let others: Vec<String> = movers.collect();
                if !others.is_empty() {
                    out.also.insert(name.clone(), others);
                }
                continue;
            };
            // Whoever settles it has to know of all that was done to the name.
            let mut candidates: Vec<Candidate> = may.iter().map(|m| self.candidate(m)).collect();
            for i in movers.into_iter().filter(|i| may.iter().all(|m| m.by != *i)) {
                let change = self.changes[i].clone();
                match g.nodes[&change].touches().swap_remove(name) {
                    Some((_, hash)) => candidates.push(Candidate { change, hash }),
                    None => out.beside.entry(name.clone()).or_default().push(change),
                }
            }
            out.by.insert(name.clone(), candidates[0].change.clone());
            out.held.push(Held { name: name.clone(), candidates });
        }
        out.held.sort_by(|a, b| utf16_cmp(&a.name, &b.name));
        out.also.sort_by(|a, _, b, _| utf16_cmp(a, b));
        out.beside.sort_by(|a, _, b, _| utf16_cmp(a, b));
    }

    /// What whoever does something to a name has to know of besides the changes that moved it last, or
    /// it would be read as something else.
    fn beside(&self, g: &Graph, view: &View, name: &str, movers: &[usize]) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let has = view.has.get(name).map(|h| h.node);
        let here: BTreeSet<usize> = self.names[name].0.iter().copied().filter(|n| self.is_here(*n, &view.known)).chain(has).collect();
        for n in &here {
            // Its other names: this would be for all of them.
            out.extend(self.others(*n, &view.known));
            // What has the name that it was to get: it would have that one.
            let new = &self.nodes[*n].name;
            // Or, where it is not there by this name, the one that it had.
            let had = self.nodes[*n].from.first().filter(|_| new == name && has != Some(*n)).map(|was| &self.nodes[*was].name);
            if let Some(other) = had.or((new != name).then_some(new)) {
                out.extend(self.alive(other, &view.known).into_iter().flat_map(|n| self.givers(n, &|_| true)));
            }
        }
        if has.is_none() && !view.open.contains_key(name) {
            // That names come up twice: this would settle a conflict.
            let mut known = Marks::default();
            movers.iter().chain(&out).for_each(|i| known.add(Marks::clone(&self.knows[*i])));
            if self.went_by_name(g, &known, name).is_some() {
                out.extend(self.why_twice(g, view, name));
            }
        }
        out
    }

    /// Changes that make this name one that comes up twice.
    fn why_twice(&self, g: &Graph, view: &View, name: &str) -> BTreeSet<usize> {
        let there: Vec<(usize, &Change)> = (0..self.changes.len()).filter(|i| view.known.has(*i)).map(|i| (i, &g.nodes[&self.changes[i]])).collect();
        let moves = || there.iter().flat_map(|(i, c)| c.moves.iter().map(move |m| (*i, given(m))));
        // From this name on, by the renames that link it to others, up to one that does by itself.
        let mut from: IndexMap<&str, Option<(&str, usize)>> = IndexMap::from([(name, None)]);
        let mut next = 0;
        while let Some((at, _)) = from.get_index(next) {
            let at = *at;
            let of = |side: usize| moves().filter(|(_, m)| m[side] == Some(at)).map(|(i, _)| i).collect::<Vec<_>>();
            if let Some([one, other, ..]) = [0, 1].map(of).iter().find(|of| of.len() > 1).map(|of| &of[..]) {
                let mut out = BTreeSet::from([*one, *other]);
                let mut at = at;
                while let Some((was, by)) = from[at] {
                    out.insert(by);
                    at = was;
                }
                return out;
            }
            for (i, m) in moves() {
                let to = match m {
                    [Some(was), Some(is)] if was == at => is,
                    [Some(was), Some(is)] if is == at => was,
                    _ => continue,
                };
                from.entry(to).or_insert(Some((at, i)));
            }
            next += 1;
        }
        BTreeSet::new()
    }

    /// The names that come up twice.
    pub(super) fn names(&self) -> impl Iterator<Item = &String> {
        self.names.keys()
    }

    /// What all of the changes give.
    pub(super) fn all(&self) -> &View {
        &self.now
    }

    /// What a name holds there, as the change of `g` left it that wrote it, and its hash.
    pub(super) fn holds<'g, 'v>(&self, g: &'g Graph, view: &'v View, name: &str) -> Option<(Wrote<'g>, &'v str)> {
        let h = view.has.get(name)?;
        // Which one it is, whatever its name: where it got several, the first one goes on being it.
        let mut n = h.node;
        while let Some(was) = self.nodes[n].from.first() {
            if self.nodes[*was].to.iter().find(|to| view.known.has(self.nodes[**to].by)) != Some(&n) {
                break;
            }
            n = *was;
        }
        let change = |i: usize| &g.nodes[&self.changes[i]];
        let name_in = |i: usize, name: &str| change(i).moves.iter().flat_map(Move::names).find(|n| *n == name).expect("a name that it moved");
        let since = (change(self.nodes[n].by).id.as_str(), name_in(self.nodes[n].said, &self.nodes[n].name));
        Some((Wrote { by: change(h.code.by), name: name_in(h.code.by, &h.code.name), since }, &h.code.hash))
    }

    /// What each change wrote: the change, the name that it wrote it under, and one that this has by now.
    pub(super) fn wrote(&self) -> impl Iterator<Item = (&String, &str, &str)> {
        self.now.has.iter().flat_map(|(name, h)| {
            let its = self.groups[self.group(h.node)].wrote.iter().filter(|d| self.is_to(d, h.node));
            its.filter_map(|d| Some((&self.changes[d.by], d.wrote.as_ref()?.name.as_str(), name.as_str())))
        })
    }

    /// What a name in conflict may hold, as the changes of `g` left it: each with the one that says so.
    /// None: it took that away.
    pub(super) fn sides<'g>(&self, g: &'g Graph, name: &str) -> Vec<(&'g Change, Option<Left<'g>>)> {
        self.now.open.get(name).into_iter().flatten().map(|m| self.left(g, m)).collect()
    }

    /// What that was for whoever has only the changes that each of some sides knows of: nothing if they
    /// are different definitions which are to have one name.
    pub(super) fn before<'g>(&self, g: &'g Graph, name: &str, sides: &[Vec<&Change>]) -> Vec<(&'g Change, Option<Left<'g>>)> {
        let known = sides.iter().map(|by| Marks::clone(&self.known_to(by.iter().map(|c| &c.id)))).reduce(|a, b| a.both(&b)).unwrap_or_default();
        let mut is = self.now.open.get(name).into_iter().flatten().map(|m| self.nearest(m.node, &known));
        let was = is.next().unwrap_or_default();
        if is.any(|other| other != was) {
            return vec![];
        }
        let mut may: Vec<May> = was.into_iter().filter_map(|n| self.is(n, &known, &nobody)).flat_map(|is| is.may).collect();
        may.sort_by(|a, b| self.time[a.by].cmp(&self.time[b.by]));
        once(may).iter().map(|m| self.left(g, m)).collect()
    }

    fn left<'g>(&self, g: &'g Graph, m: &May) -> (&'g Change, Option<Left<'g>>) {
        let change = |i: usize| &g.nodes[&self.changes[i]];
        let (by, code) = (change(m.by), m.be.as_ref());
        let code = code.map(|c| undo::Code { by: change(c.by), name: c.name.clone(), hash: c.hash.clone() });
        (by, code.map(|code| Left { by, name: code.name.clone(), hash: code.hash.clone(), code }))
    }

    /// The names that what a name in conflict may hold ever had.
    pub(super) fn names_with(&self, name: &str) -> IndexSet<&str> {
        let (mut out, mut due) = (IndexSet::new(), self.now.open.get(name).into_iter().flatten().map(|m| m.node).collect::<Vec<_>>());
        while let Some(n) = due.pop() {
            out.insert(self.nodes[n].name.as_str());
            due.extend(&self.nodes[n].from);
        }
        out
    }

    /// What code of the namespace `before` calls by the names that come up twice, by what they are in
    /// `ns`: `was` is what they were.
    pub(super) fn renamed(&self, before: &NsMap, was: &View, ns: &NsMap, out: &mut Renamed) {
        // Code that is left on something says so, whatever has the name.
        let kept: HashSet<&String> = before.written().values().flat_map(|m| m.values()).flat_map(Called::names).collect();
        for name in kept.into_iter().filter(|n| !before.contains_key(*n) && self.has(plain_name(n))) {
            match self.was_gone(name, &was.known).and_then(|n| self.called(&self.now, n)) {
                Some(now) => _ = out.gone.insert(name.clone(), now.to_string()),
                None if ns.contains_key(name) => _ = out.gone.insert(name.clone(), gone_name(name)),
                None => {}
            }
        }
        for name in self.names.keys().filter(|n| before.contains_key(*n)) {
            match self.becomes(was, name) {
                Some(Some(now)) if now == name => {}
                Some(Some(now)) if !out.names.values().any(|n| n == now) => _ = out.names.insert(name.clone(), now.to_string()),
                Some(Some(now)) => _ = out.gone.insert(name.clone(), now.to_string()),
                Some(None) if ns.get(name).is_some_and(|is| before.get(name) != Some(is)) => _ = out.gone.insert(name.clone(), gone_name(name)),
                _ => {}
            }
        }
    }

    /// The changes that a branch, whose names are these, has to be made again without, as they don't
    /// count any more among all of them, and whether it was made with one that did. Code went on to what
    /// that one left.
    pub(super) fn undone(&self, was: &View) -> (HashSet<&String>, bool) {
        let [before, now] = [was, &self.now].map(|view| self.idle(view));
        let idle = |(by, _): &&(usize, Option<&str>)| was.known.has(*by);
        let mut out: HashSet<&String> = now.iter().filter(idle).map(|(by, _)| &self.changes[*by]).collect();
        let mut any = now.iter().filter(idle).any(|is| !before.contains(is));
        // Code that knew it by an older name went on to one of several, and that is another one by now.
        for n in (0..self.nodes.len()).filter(|n| was.known.has(self.nodes[*n].by) && !self.is_here(*n, &was.known)) {
            let is_other = |to: usize| self.called(&self.now, to) != self.called(&self.now, n);
            let to = self.nodes[n].to.iter().filter(|to| was.known.has(self.nodes[**to].by) && is_other(**to));
            out.extend(to.map(|to| &self.changes[self.nodes[*to].by]));
            any |= self.goes_by(was, n).is_some_and(|(to, _)| is_other(to));
        }
        // Code that calls one of several which were to have a name went on to the one that got it, and
        // they go by different names now.
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        let goes_by = was.called.keys().filter_map(|n| Some((*n, self.goes_by(was, *n)?.1)));
        goes_by.for_each(|(n, name)| by_name.entry(name).or_default().push(n));
        for (name, its) in by_name {
            if its.iter().any(|n| self.called(&self.now, *n) != self.called(&self.now, its[0])) {
                let has = was.has.get(name).map(|h| h.node);
                out.extend(its.into_iter().filter(|n| Some(*n) != has).map(|n| &self.changes[self.nodes[n].by]));
                any = true;
            }
        }
        (out, any)
    }

    /// Those that don't count for what a name in conflict holds, as whoever left it that didn't know of
    /// them, each with what that is called by now.
    fn idle(&self, view: &View) -> HashSet<(usize, Option<&str>)> {
        let mut out = HashSet::new();
        for (name, may) in &view.open {
            for n in may.iter().map(|m| m.node).filter(|n| view.called.get(n) == Some(name)) {
                let Group { wrote, took, .. } = &self.groups[self.group(n)];
                let others = wrote.iter().chain(took).filter(|d| view.known.has(d.by) && !self.knows[may[0].by].has(d.by) && self.is_to(d, n));
                out.extend(others.map(|d| (d.by, self.called(&self.now, n))));
            }
        }
        out
    }

    /// What that is called by now which a name is there, or was, and None if it is gone. None if
    /// nothing there ever had the name.
    pub(super) fn becomes(&self, view: &View, name: &str) -> Option<Option<&str>> {
        let is = view.has.get(name).map(|h| h.node);
        let n = is.or_else(|| self.meant(name, &view.known))?;
        Some(self.called(&self.now, n))
    }
}

/// These without what one before says already. Where one change says several, as it gave them a new name
/// all at once, it is told by who wrote each.
fn once(may: Vec<May>) -> Vec<May> {
    let mut out: Vec<May> = vec![];
    for m in may {
        if !out.iter().any(|o| o.be == m.be && (m.be.is_some() || o.by == m.by)) {
            out.push(m);
        }
    }
    let by: Vec<usize> = out.iter().map(|m| m.by).collect();
    for m in &mut out {
        if let Some(code) = m.be.as_ref().filter(|_| by.iter().filter(|by| **by == m.by).count() > 1) {
            m.by = code.by;
        }
    }
    out
}

/// Do these say different things?
fn differ(may: &[May]) -> bool {
    let hash = |m: &May| m.be.as_ref().map(|c| c.hash.clone());
    may.iter().any(|m| hash(m) != hash(&may[0]))
}
