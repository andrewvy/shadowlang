//! Change sets: a branch as a set of changes that commute (the merge requests design,
//! "Changes that commute").
//!
//! A change is what someone wrote: name moves (add a name, move it from one hash to another,
//! rename, delete) with the author, the intent and the time, the names its new definitions use
//! (`uses`: hash -> the name that held it) and the changes it depends on. It is stored at
//! `patches/<id>`, its id the hash of its record, so the same change has the same id on every
//! branch, and stores, packs, the Hub's guard and a rehash treat it like any patch:
//!
//! ```text
//! {"v":1,"kind":"change","author":"agent:a","intent":"Let authors reopen issues",
//!  "time":"2026-12-19T12:00:00.000Z",
//!  "moves":[{"op":"move","name":"board.close","from":"sh1_…","to":"sh1_…"},
//!           {"op":"add","name":"board.reopen","hash":"sh1_…"}],
//!  "uses":{"sh1_…":"board.render"},
//!  "deps":["sh1_…"]}
//! ```
//!
//! Names can share a hash, so a change also says what its definitions call one (`written`:
//! definition -> hash -> name) where that is not the name in `uses`.
//!
//! Who may look inside an opaque type (see [`crate::friends`]) moves one definition at a time:
//! `{"op":"open","type":"Email","by":"Email.show"}` lets it in, and `close` takes it off. A
//! change set treats such a pair as a name of its own, so changes that let different definitions
//! in commute. Independent changes never conflict over a pair: whoever one of them lets in is in.
//! Whatever a change takes off the list it also writes again, if only as it is, so that an
//! independent edit of it, made where it could still look inside, is held as a conflict.
//!
//! Callers are not part of a change. Wherever changes are applied, all their moves come first.
//! Then the definitions written with a name they moved, and their own new definitions where a
//! name these use holds another hash there, are re-derived against the result, once, exactly as
//! one edit with all those moves propagates to its dependents. What no longer checks keeps the
//! version it had there, or the one its change wrote, as a to-do. So the work goes by the code
//! the changes reach, not by how many they are. A rename moves whatever its name holds there,
//! and code from someone who did not know of it calls the new name. So two changes commute when
//! their moves touch different names (a rename touches both of its names): in either order they
//! give the same names, and the derived callers come from those names.
//!
//! A change depends on the changes that last moved each name it touches and each name its new
//! definitions use. A set always holds the dependencies of what it holds: it is the dependency
//! closure of its frontier (the changes nothing else in it depends on).
//!
//! A branch still points at a namespace and a head patch, and patches still log what happened
//! to the branch, with every op (callers included) for `shadow log` and name histories. A patch
//! written since change sets carries `set` ([`SetInfo`]): the frontier after it, which change
//! last moved each name (`by`, a map of names to change ids stored like a namespace, so it packs
//! and caches like one), and the conflicts held. A patch written before change sets is read as a
//! change itself (its ops without `propagate`), depending on the patch before it: today's patch
//! chains read as chained changes, and every hash and namespace they made stays as it is.
//!
//! When two changes in a set move the same name to different results and neither depends on the
//! other, the name is held as a conflict ([`Held`]): the branch keeps both candidates, the
//! namespace holds the one made first (by time, then id), and a later change that touches the
//! name depends on both and so resolves it. Writing the version that is there again resolves it
//! too. While it lasts, the name follows that one candidate and what led to it, and nothing the
//! others did to the name is applied.
//!
//! A change is taken back by another one ([`Codebase::back_out`]), which writes the names it
//! moved again as they were before, and says so (`undo`: the change, and all that was taken
//! back). So a set only grows: that a change was backed out goes where any change goes, with a
//! merge, a request or a pick, and a branch that still has the change doesn't bring it back.
//! (Before, a back-out took the change out of the branch's set, which only the branch's patch
//! says: `SetInfo::removed`.)

use crate::edit::{Arrived, Edited, PatchObj, PatchOp, Todo};
use crate::friends::{Lists, is_pair, pair};
use crate::names::{Came, Refs};
use crate::{BranchPtr, Called, CbResult, Codebase, EditResult, Naming, NsMap, Written, err, err_with, key_of, newer, obj, store_err};
use futures::future::join_all;
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_core::ast::plain_name;
use shadow_core::error::{DiagParts, ShadowError};
use shadow_core::hash::utf16_cmp;
use shadow_core::{hash_of, short_hash};
use shadow_lang::core::direct_deps;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;

/// How many objects to read from the store at once while walking a set.
const PARALLEL_READS: usize = 16;

/// How far back past a head patch written by a build without change sets to look for the set.
const LEGACY_LOOKBACK: usize = 8;

/// Previews of merges kept in memory.
const MAX_PREVIEWS: usize = 8;

/// Versions of branches to keep in memory which changes they have.
const MAX_HAD: usize = 4;
/// Changes to name in a message; the error's detail has them all.
const MAX_LISTED: usize = 10;

/// One authored name move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Move {
    Add {
        name: String,
        hash: String,
    },
    Move {
        name: String,
        from: String,
        to: String,
    },
    Rename {
        from: String,
        to: String,
        hash: String,
    },
    Delete {
        name: String,
        hash: String,
    },
    /// Let the definition `by` look inside the opaque type that was made as `type`.
    Open {
        #[serde(rename = "type")]
        ty: String,
        by: String,
    },
    /// Take it off that type's list.
    Close {
        #[serde(rename = "type")]
        ty: String,
        by: String,
    },
}

impl Move {
    /// The names this move puts in place or takes away (a rename does both). Letting someone
    /// look inside a type does neither.
    pub fn names(&self) -> Vec<&str> {
        match self {
            Move::Add { name, .. } | Move::Move { name, .. } | Move::Delete { name, .. } => vec![name],
            Move::Rename { from, to, .. } => vec![from, to],
            Move::Open { .. } | Move::Close { .. } => vec![],
        }
    }

    /// The definition this move lets look inside the type made as `made`, or no longer.
    fn lists(&self, made: &str) -> Option<&str> {
        match self {
            Move::Open { ty, by } | Move::Close { ty, by } if ty == made => Some(by),
            _ => None,
        }
    }

    /// The hash this move puts in place, if it writes a new one.
    pub fn new_hash(&self) -> Option<&str> {
        match self {
            Move::Add { hash, .. } => Some(hash),
            Move::Move { to, .. } => Some(to),
            _ => None,
        }
    }

    /// The definition this move leaves under a name, written or renamed.
    fn leaves(&self) -> Option<(&str, &str)> {
        match self {
            Move::Add { name, hash } | Move::Move { name, to: hash, .. } | Move::Rename { to: name, hash, .. } => Some((name, hash)),
            _ => None,
        }
    }

    /// A patch op as a move of a name. `propagate` ops are derived, so they are none; who may
    /// look inside what a change says itself (`Codebase::friend_moves`).
    pub fn from_op(op: &PatchOp) -> Option<Move> {
        Some(match op {
            PatchOp::Add { name, hash } => Move::Add { name: name.clone(), hash: hash.clone() },
            PatchOp::Replace { name, from, to } => Move::Move { name: name.clone(), from: from.clone(), to: to.clone() },
            PatchOp::Rename { from, to, hash } => Move::Rename { from: from.clone(), to: to.clone(), hash: hash.clone() },
            PatchOp::Delete { name, hash } => Move::Delete { name: name.clone(), hash: hash.clone() },
            PatchOp::Propagate { .. } | PatchOp::Open { .. } | PatchOp::Close { .. } => return None,
        })
    }
}

/// A change as stored at `patches/<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeRecord {
    pub v: u32,
    /// Always "change": what tells a change from a patch under `patches/`.
    pub kind: String,
    pub author: String,
    pub intent: String,
    pub time: String,
    pub moves: Vec<Move>,
    /// Hashes the definitions it wrote or renamed refer to, each with the name that held it then.
    #[serde(default)]
    pub uses: IndexMap<String, String>,
    /// What a new definition calls a hash, where that is another name than the one `uses` (or
    /// the change itself, for a hash it writes) has for it.
    #[serde(default, skip_serializing_if = "Written::is_empty")]
    pub written: Written,
    /// Ids of the changes this one depends on, in UTF-16 order.
    #[serde(default)]
    pub deps: Vec<String>,
    /// Of a change that only takes others back: which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<Undo>,
}

/// What a change says that takes others back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Undo {
    /// The change it backs out, or brings back when it isn't `out`.
    pub change: String,
    pub out: bool,
    /// All that it takes back, in UTF-16 order: that change, or what kept it out, and whatever
    /// went along.
    pub took: Vec<String>,
}

/// A change as read: a change record, or a patch from before change sets read as one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub id: String,
    /// A patch written before change sets, read as a change that depends on the patch before it.
    pub legacy: bool,
    pub author: String,
    pub intent: String,
    pub time: String,
    pub moves: Vec<Move>,
    pub uses: IndexMap<String, String>,
    #[serde(skip_serializing_if = "Written::is_empty")]
    pub written: Written,
    pub deps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo: Option<Undo>,
    /// For a patch from before change sets: the namespace it left, which names what it uses.
    #[serde(skip)]
    result: Option<String>,
}

/// What a change does to one name: its value before and after (None: no such name).
pub type Effect = (Option<String>, Option<String>);

impl Change {
    fn from_record(id: String, r: ChangeRecord) -> Change {
        let ChangeRecord { author, intent, time, moves, uses, written, deps, undo, .. } = r;
        Change { id, legacy: false, author, intent, time, moves, uses, written, deps, undo, result: None }
    }

    /// The names its moves put in place or take away, in order.
    pub fn names(&self) -> IndexSet<String> {
        self.moves.iter().flat_map(Move::names).map(str::to_string).collect()
    }

    /// The moves someone reading the change wants to know. Who may look inside a type that the
    /// change adds is part of the type as it reads, whoever it renamed looks inside as before,
    /// and one it took off a list may be written again as it was.
    pub fn told(&self) -> impl Iterator<Item = &Move> {
        let adds = |ty: &str| self.moves.iter().any(|m| matches!(m, Move::Add { name, .. } if name == plain_name(ty)));
        let renamed = |by: &str| self.moves.iter().any(|m| matches!(m, Move::Rename { from, to, .. } if from == by || to == by));
        let closed = |name: &str| self.moves.iter().any(|m| matches!(m, Move::Close { by, .. } if by == name));
        self.moves.iter().filter(move |m| match m {
            Move::Open { ty, by } | Move::Close { ty, by } => !adds(ty) && !renamed(by),
            Move::Move { name, from, to } if from == to => !closed(name) && !renamed(name),
            _ => true,
        })
    }

    /// Each name the change touches, in the order its moves touch them, with its effect. Who may
    /// look inside what is there as [`pair`]s, open or not at all.
    pub fn touches(&self) -> IndexMap<String, Effect> {
        fn put(out: &mut IndexMap<String, Effect>, name: &str, prior: Option<&str>, result: Option<&str>) {
            let e = out.entry(name.to_string()).or_insert((prior.map(str::to_string), None));
            e.1 = result.map(str::to_string);
        }
        let mut out = IndexMap::new();
        for m in &self.moves {
            match m {
                Move::Add { name, hash } => put(&mut out, name, None, Some(hash)),
                Move::Move { name, from, to } => put(&mut out, name, Some(from), Some(to)),
                Move::Rename { from, to, hash } => {
                    put(&mut out, from, Some(hash), None);
                    put(&mut out, to, None, Some(hash));
                }
                Move::Delete { name, hash } => put(&mut out, name, Some(hash), None),
                Move::Open { ty, by } => put(&mut out, &pair(ty, by), None, Some("open")),
                Move::Close { ty, by } => put(&mut out, &pair(ty, by), Some("open"), None),
            }
        }
        out
    }

    fn order_key(&self) -> (String, String) {
        (self.time.clone(), self.id.clone())
    }

    /// Whether it moved something that `other`, which it depends on, had moved. What a patch from
    /// before change sets relies on isn't kept, so that is taken to be all before it.
    fn is_on(&self, other: &Change) -> bool {
        let (mine, theirs) = (self.touches(), other.touches());
        let lets_in = |by: &String| other.moves.iter().any(|m| matches!(m, Move::Open { by: b, .. } if b == by));
        self.legacy || other.legacy || mine.keys().any(|n| theirs.contains_key(n) || lets_in(n))
    }
}

/// Whether two changes commute: their moves touch different names.
pub fn commute(a: &Change, b: &Change) -> bool {
    let names: HashSet<String> = a.touches().into_keys().collect();
    !b.touches().keys().any(|n| names.contains(n))
}

/// One candidate of a conflicted name: the change and what it leaves there (None: no such name).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub change: String,
    pub hash: Option<String>,
}

/// A name two independent changes moved to different results. The first candidate (made first,
/// by time, then id) is the one the namespace holds until a change resolves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub name: String,
    pub candidates: Vec<Candidate>,
}

/// What a patch written since change sets records about the branch's set after it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetInfo {
    /// The change this patch recorded (an edit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The frontier: the changes in the set that no other change in it depends on.
    pub heads: Vec<String>,
    /// The newest patches from before change sets in the set; a name `by` does not list was
    /// last moved by one of them or by their ancestors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy: Vec<String>,
    /// Hash of the map (stored as a namespace) from each name to the change that last moved it.
    pub by: String,
    /// The other changes that last moved a name, where independent ones left it the same.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub also: IndexMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<Held>,
    /// Changes this patch added to the set (a merge or a pick).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    /// Changes this patch removed from the set (a back-out by a build that didn't write one as a
    /// change).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

/// What a merge would do (`Codebase::preview`).
#[derive(Debug, Clone)]
pub struct Preview {
    /// The target's namespace hash now.
    pub base: String,
    /// The changes the merge would add, in the order they would apply.
    pub changes: Vec<Change>,
    /// Names held as conflicts after the merge that one of `changes` takes part in.
    pub held: Vec<Held>,
    /// Callers that no longer check after the merge.
    pub todos: Vec<Todo>,
    /// The target's names before and after.
    pub before: NsMap,
    pub ns: NsMap,
}

/// A branch's change set, as its head patch describes it.
#[derive(Debug, Clone, Default)]
pub struct BranchSet {
    pub heads: Vec<String>,
    pub legacy: Vec<String>,
    pub by: NsMap,
    pub also: IndexMap<String, Vec<String>>,
    pub held: Vec<Held>,
}

impl BranchSet {
    /// The changes that last moved `name`, when the set says.
    fn movers(&self, name: &str) -> Option<Vec<String>> {
        if let Some(h) = self.held.iter().find(|h| h.name == name) {
            return Some(h.candidates.iter().map(|c| c.change.clone()).collect());
        }
        let first = self.by.get(name)?;
        Some(std::iter::once(first).chain(self.also.get(name).into_iter().flatten()).cloned().collect())
    }

    /// The changes a new change that touches or uses `name` must depend on.
    pub fn last_moved(&self, name: &str) -> Vec<String> {
        self.movers(name).unwrap_or_else(|| self.legacy.clone())
    }
}

/// What a set of changes says of the names they moved ([`Graph::analyze`]).
#[derive(Debug, Clone, Default)]
pub struct Moved {
    /// The change that last moved each name: of several, the one made first, or for who may
    /// look inside what, one that lets them in.
    pub by: NsMap,
    /// The others that last moved it, where they left it the same.
    pub also: IndexMap<String, Vec<String>>,
    /// The names that independent changes last moved to different results.
    pub held: Vec<Held>,
}

/// Changes read from the store, with their dependencies.
#[derive(Debug, Clone, Default)]
pub struct Graph {
    pub nodes: HashMap<String, Change>,
}

impl Graph {
    /// These changes and everything they depend on.
    pub fn closure<'a>(&self, roots: impl IntoIterator<Item = &'a String>) -> HashSet<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut todo: Vec<String> = roots.into_iter().cloned().collect();
        while let Some(id) = todo.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(c) = self.nodes.get(&id) {
                todo.extend(c.deps.iter().filter(|d| !seen.contains(*d)).cloned());
            }
        }
        seen
    }

    /// The canonical order of a set of changes: dependencies first, then by time, then by id.
    /// Changes that commute give the same result in any order; this one makes conflicts and
    /// the namespace a set holds while they last the same everywhere.
    pub fn order(&self, subset: &HashSet<String>) -> Vec<String> {
        let mut waiting: HashMap<&str, usize> = HashMap::new();
        let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut ready: BinaryHeap<Reverse<(String, String)>> = BinaryHeap::new();
        for id in subset {
            let c = &self.nodes[id];
            let deps: IndexSet<&String> = c.deps.iter().filter(|d| subset.contains(*d)).collect();
            for d in &deps {
                dependents.entry(d.as_str()).or_default().push(id.as_str());
            }
            if deps.is_empty() {
                ready.push(Reverse(c.order_key()));
            } else {
                waiting.insert(id.as_str(), deps.len());
            }
        }
        let mut out = Vec::with_capacity(subset.len());
        while let Some(Reverse((_, id))) = ready.pop() {
            for d in dependents.get(id.as_str()).cloned().unwrap_or_default() {
                let n = waiting.get_mut(d).expect("a waiting change");
                *n -= 1;
                if *n == 0 {
                    waiting.remove(d);
                    ready.push(Reverse(self.nodes[d].order_key()));
                }
            }
            out.push(id);
        }
        out
    }

    /// The changes of `subset` no other change in it depends on, in UTF-16 order.
    pub fn frontier(&self, subset: &HashSet<String>) -> Vec<String> {
        let depended: HashSet<&String> = subset.iter().flat_map(|id| self.nodes[id].deps.iter()).collect();
        sorted(subset.iter().filter(|id| !depended.contains(id)).cloned().collect())
    }

    /// The patches from before change sets in `subset` that no other one of them comes before.
    pub fn legacy_frontier(&self, subset: &HashSet<String>) -> Vec<String> {
        let mut below_legacy: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        for id in self.order(subset).iter().rev() {
            let c = &self.nodes[id];
            let below = below_legacy.contains(id);
            if c.legacy && !below {
                out.push(id.clone());
            }
            if c.legacy || below {
                below_legacy.extend(c.deps.iter().cloned());
            }
        }
        sorted(out)
    }

    /// The changes of `all` that build on some of them, directly or not: what they moved had been
    /// moved by one of those, or what they wrote uses a name that is there only because of those.
    /// Code that uses what one of them changed is not meant: it goes by the name.
    fn building_on(&self, some: &HashSet<String>, all: &HashSet<String>) -> HashSet<String> {
        let order = self.order(all);
        let touched: HashMap<&String, _> = order.iter().map(|id| (id, self.nodes[id].touches())).collect();
        let mut movers: HashMap<&String, Vec<&String>> = HashMap::new();
        order.iter().for_each(|id| touched[id].keys().for_each(|n| movers.entry(n).or_default().push(id)));
        let leaves = |id: &String, n: &String| touched[id][n].1.is_some();
        let mut under = some.clone();
        loop {
            let found = under.len();
            for id in &order {
                let c = &self.nodes[id];
                let on: Vec<&String> = c.deps.iter().filter(|d| under.contains(*d)).collect();
                if on.is_empty() || under.contains(id) {
                    continue;
                }
                // Whether what is called `n` after `d` was there before those that go.
                let was_there = |n: &String, d: &String| {
                    let (mut n, mut d) = (n, d);
                    while under.contains(d) {
                        let of = &self.nodes[d];
                        for m in of.moves.iter().rev() {
                            if let Move::Rename { from, to, .. } = m
                                && to == n
                            {
                                n = from;
                            }
                        }
                        match of.deps.iter().find(|d| touched.get(d).is_some_and(|t| t.contains_key(n))) {
                            Some(before) => d = before,
                            None => return false,
                        }
                    }
                    leaves(d, n)
                };
                let brought = |n: &String| {
                    let mut by = on.iter().filter(|d| touched[**d].contains_key(n)).peekable();
                    let there = || movers[n].iter().rev().find(|id| !under.contains(**id)).is_some_and(|id| leaves(id, n));
                    by.peek().is_some() && !by.any(|d| was_there(n, d)) && !there()
                };
                let mut uses = c.uses.values().chain(c.written.values().flat_map(|m| m.values()).flat_map(Called::names));
                if uses.any(brought) || on.iter().any(|d| c.is_on(&self.nodes[*d])) {
                    under.insert(id.clone());
                }
            }
            if under.len() == found {
                return under.difference(some).cloned().collect();
            }
        }
    }

    /// What these changes did to the names, all together.
    fn did(&self, changes: &HashSet<String>) -> Did {
        let mut out = Did::default();
        self.order(changes).iter().for_each(|id| out.add(&self.nodes[id]));
        out
    }

    /// The changes of a set that backed others out or brought them back.
    fn turns(&self, set: &HashSet<String>) -> Turns {
        let mut out = Turns::default();
        for id in self.order(set) {
            let c = &self.nodes[&id];
            let Some(u) = &c.undo else { continue };
            let before = self.closure(&c.deps);
            let after = out.0.iter().filter(|(t, x)| x.of == u.change && before.contains(*t)).map(|(t, _)| t.clone()).collect();
            out.0.insert(id, Turn { of: u.change.clone(), out: u.out, after, took: u.took.iter().cloned().collect() });
        }
        out
    }

    /// How a branch that has the changes `all`, and these names, loses what `gone` did.
    fn back(&self, gone: &HashSet<String>, all: &HashSet<String>, ns: &NsMap) -> CbResult<Back> {
        let cancelled = self.turns(all).cancelled(gone, all);
        let did = self.did(&gone.difference(&cancelled).cloned().collect());
        let (now, was) = (self.last_moved(all), self.last_moved(&all.difference(gone).cloned().collect()));
        let held = |last: &IndexMap<String, Vec<Candidate>>, n: &str| last.get(n).is_some_and(|c| c.iter().any(|x| x.hash != c[0].hash));
        if let Some(n) = did.names.iter().find(|n| held(&was, n)) {
            return Err(err_with(
                "conflict",
                format!("without what is to be backed out, `{n}` is changed two ways again"),
                obj(&[("name", json!(n))]),
                DiagParts::default().help(vec![shadow_core::error::Help::msg(format!("write `{n}` as it should be instead"))]),
            ));
        }
        let before = |n: &str| was.get(n).map(|c| &c[0]).filter(|c| c.hash.is_some());
        let mut here = ns.clone();
        let mut out = Back { lists: did.lists, ..Back::default() };
        // Names first: what calls these definitions keeps calling them.
        let mut renamed = did.renamed;
        renamed.retain(|to, from| here.contains_key(to) && before(from).is_some());
        let mut wrote: HashSet<&str> = did.wrote.iter().filter(|n| now[*n].first().is_some_and(|c| gone.contains(&c.change))).map(String::as_str).collect();
        let back: Vec<(String, String)> = renamed.iter().map(|(to, from)| (to.clone(), from.clone())).collect();
        for (to, from) in &back {
            if wrote.remove(to.as_str()) {
                wrote.insert(from);
            }
        }
        while !renamed.is_empty() {
            let free = renamed.iter().position(|(_, from)| !renamed.contains_key(from));
            let Some((to, from)) = free.and_then(|i| renamed.shift_remove_index(i)) else {
                let names: Vec<String> = renamed.keys().map(|n| format!("`{n}`")).collect();
                return Err(err("conflict", format!("{} traded names in what is to be backed out: rename them by hand", names.join(" and "))));
            };
            if let Some(hash) = here.shift_remove(&from) {
                out.renames.push(Move::Delete { name: from.clone(), hash });
            }
            let hash = here.shift_remove(&to).expect("a name that is there");
            here.insert(from.clone(), hash.clone());
            out.renames.push(Move::Rename { from: to, to: from, hash });
        }
        for name in did.names {
            let (is, then) = (here.get(&name).cloned(), before(&name));
            match (is, then) {
                (Some(hash), None) => out.moves.push(Move::Delete { name, hash }),
                (Some(from), Some(c)) if wrote.contains(name.as_str()) => {
                    out.wrote.insert(name.clone(), c.change.clone());
                    out.moves.push(Move::Move { name, from, to: c.hash.clone().expect("a definition") });
                }
                (None, Some(c)) => {
                    out.wrote.insert(name.clone(), c.change.clone());
                    out.moves.push(Move::Add { name, hash: c.hash.clone().expect("a definition") });
                }
                // It stays as another change left it, which one of `gone` was in conflict with.
                (is, _) if held(&now, &name) => {
                    let other = || now[&name].iter().find_map(|c| c.hash.clone());
                    out.settles.extend(
                        is.map(|h| PatchOp::Replace { name: name.clone(), from: h.clone(), to: h })
                            .or_else(|| Some(PatchOp::Delete { name: name.clone(), hash: other()? })),
                    );
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// The change of a set that `name` is gone since, whatever it was called last.
    fn taken_by(&self, set: &HashSet<String>, name: &str) -> Option<&Change> {
        let last = self.last_moved(set);
        let mut name = name.to_string();
        let mut seen = HashSet::new();
        loop {
            let c = last.get(&name)?.first().filter(|c| c.hash.is_none())?;
            let c = &self.nodes[&c.change];
            let to = c.moves.iter().find_map(|m| if let Move::Rename { from, to, .. } = m { (*from == name).then_some(to) } else { None });
            match to {
                Some(to) if seen.insert(name) => name = to.clone(),
                _ => return Some(c),
            }
        }
    }

    /// For each name the changes of `subset` touch, the ones that touched it last, with what each
    /// left there: none of them depends on another. More than one means independent changes
    /// moved the same name.
    fn last_moved(&self, subset: &HashSet<String>) -> IndexMap<String, Vec<Candidate>> {
        // Newest first, so every change is seen after all the changes that depend on it, each
        // passing down the names it and those above it touched.
        let mut covered: HashMap<&str, Marks> = HashMap::new();
        let mut out: IndexMap<String, Vec<Candidate>> = IndexMap::new();
        for id in self.order(subset).iter().rev() {
            let c = &self.nodes[id];
            let mut down = covered.remove(id.as_str()).unwrap_or_default();
            for (n, (_, hash)) in c.touches() {
                let last = out.entry(n);
                let new = down.mark(last.index());
                let last = last.or_default();
                if new {
                    last.push(Candidate { change: id.clone(), hash });
                }
            }
            let mut deps = c.deps.iter().filter(|d| subset.contains(*d)).peekable();
            while let Some(d) = deps.next() {
                let passed = if deps.peek().is_some() { down.clone() } else { std::mem::take(&mut down) };
                covered.entry(d).or_default().add(passed);
            }
        }
        out.sort_by(|a, _, b, _| utf16_cmp(a, b));
        for v in out.values_mut().filter(|v| v.len() > 1) {
            v.sort_by_key(|c| self.nodes[&c.change].order_key());
        }
        out
    }

    /// Which changes of a set last moved each name, and the conflicts among them.
    pub fn analyze(&self, subset: &HashSet<String>) -> Moved {
        let mut out = Moved::default();
        for (name, mut last) in self.last_moved(subset) {
            if is_pair(&name) {
                last.sort_by_key(|c| c.hash.is_none());
            }
            out.by.insert(name.clone(), last[0].change.clone());
            if !is_pair(&name) && last.iter().any(|c| c.hash != last[0].hash) {
                out.held.push(Held { name, candidates: last });
            } else if last.len() > 1 {
                out.also.insert(name, last.into_iter().skip(1).map(|c| c.change).collect());
            }
        }
        out
    }

    /// The names that several changes of a set last moved.
    fn contested<'a>(&self, moved: &'a Moved) -> Contested<'a> {
        let mut out = Contested::default();
        let mut of = |name: &'a str, holder: &'a String, same: bool| {
            out.known.entry(holder).or_insert_with(|| self.closure([holder]));
            out.names.insert(name, (holder, same));
        };
        for h in &moved.held {
            of(&h.name, &h.candidates[0].change, false);
        }
        for n in moved.also.keys().filter(|n| !is_pair(n)) {
            if let Some(holder) = moved.by.get(n) {
                of(n, holder, true);
            }
        }
        out
    }

    /// What a set says of who may look inside what, given which of its changes last moved each
    /// name.
    fn lists(&self, by: &NsMap) -> Lists {
        let mut out = Lists::new();
        for (name, c) in by.iter().filter(|(n, _)| is_pair(n)) {
            for m in self.nodes.get(c).into_iter().flat_map(|c| &c.moves) {
                if let Move::Open { ty, by } | Move::Close { ty, by } = m
                    && pair(ty, by) == *name
                {
                    out.entry(ty.clone()).or_default().insert(by.clone(), matches!(m, Move::Open { .. }));
                }
            }
        }
        out
    }
}

/// Which of the names, or of the renames, of a set are marked, by number.
#[derive(Clone, Default)]
struct Marks(Vec<u64>);

impl Marks {
    /// Mark one. False if it was already.
    fn mark(&mut self, i: usize) -> bool {
        if self.0.len() <= i / 64 {
            self.0.resize(i / 64 + 1, 0);
        }
        let was = self.0[i / 64];
        self.0[i / 64] |= 1 << (i % 64);
        was != self.0[i / 64]
    }

    fn has(&self, i: usize) -> bool {
        self.0.get(i / 64).is_some_and(|m| m & (1 << (i % 64)) != 0)
    }

    /// Mark what `other` marks too.
    fn add(&mut self, other: Marks) {
        let (mut all, some) = if self.0.len() < other.0.len() { (other.0, &self.0) } else { (std::mem::take(&mut self.0), &other.0) };
        all.iter_mut().zip(some).for_each(|(a, b)| *a |= b);
        self.0 = all;
    }
}

/// A change that backed another one out or brought it back, as its [`Undo`] says.
struct Turn {
    of: String,
    out: bool,
    took: HashSet<String>,
    /// The turns of the same one that came before it.
    after: HashSet<String>,
}

/// The turns of a set, in order.
#[derive(Default)]
struct Turns(IndexMap<String, Turn>);

impl Turns {
    /// The changes of a set that are taken back there, each with the turn that did it.
    fn taken_back(&self, set: &HashSet<String>) -> HashMap<&String, &String> {
        let mut out: HashMap<&String, &String> = HashMap::new();
        for (id, t) in self.0.iter().rev().filter(|(id, _)| set.contains(*id)) {
            if !out.contains_key(id) {
                t.took.iter().for_each(|c| _ = out.entry(c).or_insert(id));
            }
        }
        out
    }

    /// Those of `some` changes of a set that come to nothing together: the ones that took back
    /// only others of them, with those.
    fn cancelled(&self, some: &HashSet<String>, set: &HashSet<String>) -> HashSet<String> {
        let gone = self.taken_back(set);
        let both = self.0.iter().filter(|(id, t)| some.contains(*id) && !gone.contains_key(id) && t.took.is_subset(some));
        both.flat_map(|(id, t)| t.took.iter().chain([id])).cloned().collect()
    }

    /// The others that went along with a change where these turns of it backed it out, or where
    /// what they took back did.
    fn along(&self, turns: &HashSet<String>) -> HashSet<String> {
        let (mut todo, mut seen, mut out) = (turns.iter().collect::<Vec<_>>(), HashSet::new(), HashSet::new());
        while let Some(id) = todo.pop() {
            let Some(t) = self.0.get(id).filter(|_| seen.insert(id)) else { continue };
            for c in t.took.iter().filter(|c| **c != t.of) {
                if self.0.get(c).is_some_and(|x| x.of == t.of) {
                    todo.push(c);
                } else if t.out {
                    out.insert(c.clone());
                }
            }
        }
        out
    }

    /// Where a set has what change `id` did: in the change itself, or in the last ones that brought
    /// it back. Or, for `out`, the last ones that keep it out.
    fn last(&self, id: &str, out: bool, set: &HashSet<String>) -> HashSet<String> {
        let gone = self.taken_back(set);
        let of: Vec<(&String, &Turn)> = self.0.iter().filter(|(t, x)| x.of == id && x.out == out && set.contains(*t) && !gone.contains_key(t)).collect();
        let last = of.iter().filter(|(t, _)| !of.iter().any(|(_, x)| x.after.contains(*t)));
        let mut last: HashSet<String> = last.map(|(t, _)| t.to_string()).collect();
        if last.is_empty() && !out && !gone.contains_key(&id.to_string()) {
            last.insert(id.to_string());
        }
        last
    }
}

/// What some changes did to the names of a set, all together.
#[derive(Default)]
struct Did {
    /// The names they moved, in order.
    names: IndexSet<String>,
    /// What had a name before them and has another now: its name now, and the one it had.
    renamed: IndexMap<String, String>,
    /// The names that are there because of them.
    added: HashSet<String>,
    /// The names whose code they wrote.
    wrote: HashSet<String>,
    /// The opaque types they said who may look inside of, by the names they were made with.
    lists: HashSet<String>,
}

impl Did {
    /// What the next one of them did.
    fn add(&mut self, c: &Change) {
        for m in &c.moves {
            self.names.extend(m.names().into_iter().map(str::to_string));
            match m {
                Move::Add { name, .. } => {
                    self.renamed.shift_remove(name);
                    self.wrote.insert(name.clone());
                    self.added.insert(name.clone());
                }
                Move::Move { name, .. } => _ = self.wrote.insert(name.clone()),
                Move::Rename { from, to, .. } => {
                    let was = self.renamed.shift_remove(from).unwrap_or_else(|| from.clone());
                    if self.added.remove(from) {
                        self.added.insert(to.clone());
                    } else if was != *to {
                        self.renamed.insert(to.clone(), was);
                    }
                    if self.wrote.remove(from) {
                        self.wrote.insert(to.clone());
                    }
                }
                Move::Delete { name, .. } => {
                    self.renamed.shift_remove(name);
                    self.wrote.remove(name);
                    self.added.remove(name);
                }
                Move::Open { ty, .. } | Move::Close { ty, .. } => _ = self.lists.insert(ty.clone()),
            }
        }
    }
}

/// How a branch loses what some of its changes did.
#[derive(Default)]
struct Back {
    /// The names that go back to what had them before.
    renames: Vec<Move>,
    /// The names that are written again as they were, or go.
    moves: Vec<Move>,
    /// The changes that wrote what is there again, by name.
    wrote: IndexMap<String, String>,
    /// Names held as conflicts that go on as they are here.
    settles: Vec<PatchOp>,
    /// The opaque types that let the same definitions look inside as before.
    lists: HashSet<String>,
}

/// What a set makes of a move of one of its changes.
#[derive(Debug, PartialEq, Eq)]
enum Does {
    All,
    /// A name that independent changes gave different names, or that one gave another and one
    /// deleted: the code is there by each new name. All else follows only one of them.
    Copies,
    Nothing,
}

/// The names that independent changes of a set last moved. Each follows one of them, with the
/// changes that led there: what others did to it is left out.
#[derive(Default)]
struct Contested<'a> {
    /// The change each follows, and whether the others left it the same.
    names: HashMap<&'a str, (&'a String, bool)>,
    /// Those changes, each with all it depends on.
    known: HashMap<&'a String, HashSet<String>>,
}

impl Contested<'_> {
    fn does(&self, change: &str, m: &Move) -> Does {
        let follows = |n: &str| self.names.get(n).is_none_or(|(holder, _)| self.known[holder].contains(change));
        match m {
            m if m.names().into_iter().all(follows) => Does::All,
            Move::Rename { from, to, .. } if follows(to) && self.names[from.as_str()].1 => Does::Copies,
            _ => Does::Nothing,
        }
    }
}

/// What a change did to a name that was there: it renamed or deleted it.
struct Left<'a> {
    name: &'a str,
    /// The name it got instead, if any.
    to: Option<&'a str>,
    /// What had the name lost it. Not where independent changes gave it different names
    /// (`Does::Copies`) and it follows another of them.
    whole: bool,
}

/// What became of the names of a namespace that it no longer has, in order. A change calls what
/// its code uses by the names of when it was written, and one of those may have got another
/// since, or on another branch.
#[derive(Default)]
struct Renames<'a> {
    all: Vec<Left<'a>>,
    /// Those of each name.
    of: HashMap<&'a str, Vec<usize>>,
    /// Those that each change made or that it depends on.
    known: HashMap<&'a str, Marks>,
}

impl<'a> Renames<'a> {
    /// Add those of a change. The ones it depends on are here.
    fn add(&mut self, c: &'a Change, contested: &Contested) {
        let mut known = self.known_to(c.deps.iter());
        for m in &c.moves {
            let (name, to) = match m {
                Move::Rename { from, to, .. } => (from, Some(to.as_str())),
                Move::Delete { name, .. } => (name, None),
                _ => continue,
            };
            let does = contested.does(&c.id, m);
            if does != Does::Nothing {
                known.mark(self.all.len());
                self.of.entry(name).or_default().push(self.all.len());
                self.all.push(Left { name, to, whole: does == Does::All });
            }
        }
        self.known.insert(&c.id, known);
    }

    /// Leave out what a change did, but not what it knew of.
    fn skip(&mut self, c: &'a Change) {
        let known = self.known_to(c.deps.iter());
        self.known.insert(&c.id, known);
    }

    /// The ones that whoever has these changes knows of.
    fn known_to<'b>(&self, changes: impl Iterator<Item = &'b String>) -> Marks {
        let mut out = Marks::default();
        changes.filter_map(|c| self.known.get(c.as_str())).for_each(|k| out.add(k.clone()));
        out
    }

    /// What someone who knows only of `known` calls `name` is called in `ns`. Where it got
    /// different names, that is the one it follows, or if that is gone by now, another.
    fn now<'b>(&self, name: &'b str, known: &Marks, ns: &NsMap) -> &'b str
    where
        'a: 'b,
    {
        let mut tried = Marks::default();
        let mut names = vec![(0, name)];
        while let Some((since, n)) = names.pop() {
            let later = |whole: bool| {
                let of = self.of.get(n).into_iter().flatten().copied();
                of.filter(move |i| *i >= since && self.all[*i].whole == whole && !known.has(*i))
            };
            let left = later(true).next();
            if left.is_none() && ns.contains_key(n) {
                return n;
            }
            let next: Vec<usize> = left.into_iter().chain(later(false)).filter(|i| tried.mark(*i)).collect();
            names.extend(next.into_iter().rev().filter_map(|i| Some((i + 1, self.all[i].to?))));
        }
        name
    }
}

/// A definition that a change wrote.
#[derive(Clone, Copy)]
struct Wrote<'a> {
    by: &'a Change,
    /// The name it wrote it under.
    name: &'a str,
}

/// A namespace that changes are applied to, before the callers of what they move follow.
struct Step<'a> {
    ns: NsMap,
    applied: Vec<&'a Move>,
    /// The definitions the changes wrote, by the names that hold them.
    wrote: IndexMap<String, Wrote<'a>>,
}

impl<'a> Step<'a> {
    fn apply(&mut self, by: &'a Change, m: &'a Move, does: &Does) {
        let whole = *does == Does::All;
        match m {
            _ if *does == Does::Nothing => return,
            Move::Add { name, hash } | Move::Move { name, to: hash, .. } => {
                self.ns.insert(name.clone(), hash.clone());
                self.wrote.insert(name.clone(), Wrote { by, name });
            }
            Move::Rename { from, to, hash } => {
                let here = if whole { self.ns.shift_remove(from) } else { None };
                let wrote = if whole { self.wrote.shift_remove(from) } else { None };
                match wrote.or(here.is_none().then_some(Wrote { by, name: to })) {
                    Some(w) => self.wrote.insert(to.clone(), w),
                    None => self.wrote.shift_remove(to),
                };
                self.ns.insert(to.clone(), here.unwrap_or_else(|| hash.clone()));
            }
            Move::Delete { name, .. } => {
                self.ns.shift_remove(name);
                self.wrote.shift_remove(name);
            }
            Move::Open { .. } | Move::Close { .. } => {}
        }
        self.applied.push(m);
    }
}

/// What an operation answers that has nothing to do on a branch.
fn nothing(branch: &BranchPtr) -> EditResult {
    EditResult {
        noop: true,
        patch: None,
        base: branch.ns.clone(),
        result: branch.ns.clone(),
        ops: vec![],
        unchanged: vec![],
        held: vec![],
        todos: vec![],
        holes: vec![],
        rebased_from: None,
        warnings: vec![],
        docs: vec![],
    }
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort_by(|a, b| utf16_cmp(a, b));
    v.dedup();
    v
}

/// The name a change's definitions are taken to call each hash by: the one in `uses`, or for a
/// hash the change writes or renames, the first name (in UTF-16 order) it puts it in.
fn names_in(moves: &[Move], uses: &IndexMap<String, String>) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    for (n, h) in moves.iter().filter_map(Move::leaves) {
        let e = out.entry(h.to_string()).or_insert_with(|| n.to_string());
        if utf16_cmp(n, e).is_lt() {
            *e = n.to_string();
        }
    }
    out.extend(uses.iter().map(|(h, n)| (h.clone(), n.clone())));
    out
}

fn is_record(v: &Value) -> bool {
    v.get("kind").and_then(Value::as_str) == Some("change")
}

fn set_info(id: &str, v: &Value) -> CbResult<Option<SetInfo>> {
    match v.get("set") {
        None | Some(Value::Null) => Ok(None),
        Some(s) => serde_json::from_value(s.clone()).map(Some).map_err(|e| err("integrity", format!("patch {} is unreadable: {e}", short_hash(id)))),
    }
}

/// The frontier of the set a patch leaves: its `set.heads`, or, for a patch from before change
/// sets, the patch itself.
fn frontier_of_patch(id: &str, v: &Value) -> CbResult<Vec<String>> {
    Ok(match set_info(id, v)? {
        Some(s) => s.heads,
        None => vec![id.to_string()],
    })
}

fn patch_of(id: &str, v: &Value) -> CbResult<PatchObj> {
    serde_json::from_value(v.clone()).map_err(|e| err("integrity", format!("patch {} is unreadable: {e}", short_hash(id))))
}

/// The moves an edit's ops make, without the callers it propagated to. A caller hashed in one
/// unit with something written (mutual recursion) is written too: its hash cannot be derived.
pub fn authored_moves(ops: &[PatchOp]) -> Vec<Move> {
    let written: HashSet<&str> = ops
        .iter()
        .filter_map(|o| match o {
            PatchOp::Add { hash, .. } => Some(hash.as_str()),
            PatchOp::Replace { to, .. } => Some(to.as_str()),
            _ => None,
        })
        .filter(|h| h.contains('.'))
        .map(key_of)
        .collect();
    ops.iter()
        .filter_map(|o| match o {
            PatchOp::Propagate { name, from, to } if to.contains('.') && written.contains(key_of(to)) => {
                Some(Move::Move { name: name.clone(), from: from.clone(), to: to.clone() })
            }
            o => Move::from_op(o),
        })
        .collect()
}

/// The ops a patch logs for a namespace moving from `before` to `after`: names moved by the
/// changes applied are written ops, the rest were derived. `reworded` says of a written one
/// whose hash is the same if it calls things by other names.
fn ns_ops(before: &NsMap, after: &NsMap, written: &HashSet<String>, reworded: impl Fn(&str) -> bool) -> Vec<PatchOp> {
    let names: IndexSet<&String> = before.keys().chain(after.keys()).collect();
    let mut ops = Vec::new();
    for n in names {
        match (before.get(n), after.get(n)) {
            (Some(b), Some(a)) if b != a => {
                let (name, from, to) = (n.clone(), b.clone(), a.clone());
                ops.push(if written.contains(n) { PatchOp::Replace { name, from, to } } else { PatchOp::Propagate { name, from, to } });
            }
            (None, Some(a)) => ops.push(PatchOp::Add { name: n.clone(), hash: a.clone() }),
            (Some(b), None) => ops.push(PatchOp::Delete { name: n.clone(), hash: b.clone() }),
            (Some(b), Some(_)) if written.contains(n) && reworded(n) => {
                ops.push(PatchOp::Replace { name: n.clone(), from: b.clone(), to: b.clone() });
            }
            _ => {}
        }
    }
    ops
}

/// Do these moves leave every other definition as it is? They do when no name they put in place
/// held something else, every name their definitions use holds what it held for the author, and
/// no hash they touch or use has two names (so nothing needs to say which one code was written with).
fn settled(before: &NsMap, after: &NsMap, applied: &[&Move], renamed: &IndexMap<String, String>, came: &Came) -> bool {
    let differs = |was: &str, is: &str| before.get(was).is_some_and(|b| after.get(is).is_some_and(|a| a != b));
    let moved = |m: &&Move| m.names().iter().any(|n| differs(n, n));
    let mut uses = came.calls.values().flatten();
    let behind = |(h, c): (&String, &Called)| match c {
        Called::By(n) => after.get(n).is_some_and(|now| now != h),
        Called::Each(_) => true,
    };
    if !before.written().is_empty() || applied.iter().any(moved) || renamed.iter().any(|(was, is)| differs(was, is)) || uses.any(behind) {
        return false;
    }
    let touched: HashSet<&str> = applied
        .iter()
        .flat_map(|m| match m {
            Move::Add { hash, .. } | Move::Delete { hash, .. } => vec![hash.as_str()],
            Move::Rename { to, hash, .. } => std::iter::once(hash).chain(after.get(to)).map(String::as_str).collect(),
            Move::Move { from, to, .. } => vec![from.as_str(), to.as_str()],
            Move::Open { .. } | Move::Close { .. } => vec![],
        })
        .chain(came.calls.values().flat_map(|m| m.keys()).map(String::as_str))
        .collect();
    let alone = |ns: &NsMap| {
        let mut seen = HashSet::new();
        ns.values().filter(|h| touched.contains(h.as_str())).all(|h| seen.insert(h))
    };
    alone(before) && alone(after)
}

/// A page of a branch's changes, newest first.
#[derive(Debug, Clone, Serialize)]
pub struct ChangeList {
    pub branch: String,
    pub changes: Vec<Change>,
    /// Conflicts the branch holds.
    pub held: Vec<Held>,
    /// The branch has more changes than were listed.
    pub more: bool,
}

impl Codebase {
    async fn raw_patch(&self, id: &str) -> CbResult<Value> {
        let o = self.store.get(&format!("patches/{id}")).await.map_err(store_err)?;
        let Some(o) = o else { return Err(err("missing", format!("change {} is not in the store", short_hash(id)))) };
        let v: Value = serde_json::from_str(&o.body).map_err(|e| err("integrity", format!("patch {} is unreadable: {e}", short_hash(id))))?;
        // Who wrote a change decides whether a branch rule asks for approval: read it only as hashed.
        if !shadow_core::hash::hashes_to(id, &v) {
            return Err(err("integrity", format!("change {} in the store does not hash to its key; refusing to read it", short_hash(id))));
        }
        ShadowError::check_form(&v, 1, format!("change {}", short_hash(id)))?;
        Ok(v)
    }

    /// Read these patches or change records (those not read yet), a few at a time.
    async fn read_raws(&self, raws: &mut HashMap<String, Value>, ids: Vec<String>) -> CbResult<()> {
        let ids: Vec<String> = sorted(ids).into_iter().filter(|i| !raws.contains_key(i)).collect();
        for chunk in ids.chunks(PARALLEL_READS) {
            let reads = join_all(chunk.iter().map(|id| async move { (id.clone(), self.raw_patch(id).await) })).await;
            for (id, r) in reads {
                raws.insert(id, r?);
            }
        }
        Ok(())
    }

    /// A change from its stored body; a patch from before change sets needs its parent's too.
    fn change_from_raw(id: &str, v: &Value, raws: &HashMap<String, Value>) -> CbResult<Change> {
        if is_record(v) {
            // It is as it was written: `raw_patch` compared it with its hash. Leaving a part out
            // could merge something else than its author wrote.
            let r: ChangeRecord = serde_json::from_value(v.clone()).map_err(|e| {
                let mut e2 = newer(format!("change {} has a part that", short_hash(id)));
                e2.notes.push(e.to_string());
                e2
            })?;
            return Ok(Change::from_record(id.to_string(), r));
        }
        let p = patch_of(id, v)?;
        if p.set.is_some() {
            return Err(err("integrity", format!("{} is a patch that records changes, not a change", short_hash(id))));
        }
        let deps = match &p.parent {
            None => vec![],
            Some(par) => frontier_of_patch(par, raws.get(par).ok_or_else(|| err("internal", "internal: parent not read"))?)?,
        };
        Ok(Change {
            id: id.to_string(),
            legacy: true,
            author: p.author,
            intent: p.intent,
            time: p.time,
            moves: p.ops.iter().filter_map(Move::from_op).collect(),
            uses: IndexMap::new(),
            written: Written::new(),
            deps,
            undo: None,
            result: Some(p.result),
        })
    }

    /// One change by id.
    pub async fn get_change(&self, id: &str) -> CbResult<Change> {
        let mut raws = HashMap::new();
        self.read_raws(&mut raws, vec![id.to_string()]).await?;
        if !is_record(&raws[id])
            && let Some(par) = raws[id].get("parent").and_then(Value::as_str).map(str::to_string)
        {
            self.read_raws(&mut raws, vec![par]).await?;
        }
        Self::change_from_raw(id, &raws[id], &raws)
    }

    /// Every change these reach (themselves and their dependencies, all the way down).
    pub async fn explore(&self, roots: &[String]) -> CbResult<Graph> {
        self.explore_past(roots, &HashSet::new()).await
    }

    /// Every change these reach but those in `have`, which holds all that its own depend on.
    async fn explore_past(&self, roots: &[String], have: &HashSet<String>) -> CbResult<Graph> {
        let mut g = Graph::default();
        let mut raws: HashMap<String, Value> = HashMap::new();
        let mut wave: Vec<String> = sorted(roots.iter().filter(|r| !have.contains(*r)).cloned().collect());
        while !wave.is_empty() {
            self.read_raws(&mut raws, wave.clone()).await?;
            let parents: Vec<String> =
                wave.iter().filter(|id| !is_record(&raws[*id])).filter_map(|id| raws[id].get("parent").and_then(Value::as_str).map(str::to_string)).collect();
            self.read_raws(&mut raws, parents).await?;
            let mut next = Vec::new();
            for id in &wave {
                let c = Self::change_from_raw(id, &raws[id], &raws)?;
                next.extend(c.deps.iter().filter(|d| !have.contains(*d) && !g.nodes.contains_key(*d)).cloned());
                g.nodes.insert(id.clone(), c);
            }
            wave = sorted(next).into_iter().filter(|d| !g.nodes.contains_key(d)).collect();
        }
        Ok(g)
    }

    /// The changes at the top of a branch's change set. The rest of the set ([`Codebase::branch_set`])
    /// is as long as the branch has names, and most questions need only these.
    pub async fn branch_heads(&mut self, ptr: &BranchPtr) -> CbResult<Vec<String>> {
        match &ptr.head {
            Some(head) => frontier_of_patch(head, &self.raw_patch(head).await?),
            None => Ok(vec![]),
        }
    }

    /// A branch's change set, as its head patch describes it.
    pub async fn branch_set(&mut self, ptr: &BranchPtr) -> CbResult<BranchSet> {
        let Some(head) = &ptr.head else { return Ok(BranchSet::default()) };
        let v = self.raw_patch(head).await?;
        if let Some(info) = set_info(head, &v)? {
            let by = self.get_ns(&info.by).await?;
            return Ok(BranchSet { heads: info.heads, legacy: info.legacy, by, also: info.also, held: info.held });
        }
        // A patch from before change sets heads the branch: it is a change that depends on
        // everything before it. A build without change sets may have written it over a set, so
        // look a little way back for one.
        let mut later: IndexMap<String, String> = IndexMap::new();
        let mut cur = Some((head.clone(), v));
        for _ in 0..=LEGACY_LOOKBACK {
            let Some((id, v)) = cur.take() else { break };
            if let Some(info) = set_info(&id, &v)? {
                let mut by = self.get_ns(&info.by).await?;
                for (n, c) in &later {
                    by.insert(n.clone(), c.clone());
                }
                let held = info.held.into_iter().filter(|h| !later.contains_key(&h.name)).collect();
                let also = info.also.into_iter().filter(|(n, _)| !later.contains_key(n)).collect();
                return Ok(BranchSet { heads: vec![head.clone()], legacy: vec![head.clone()], by, also, held });
            }
            let p = patch_of(&id, &v)?;
            for m in p.ops.iter().filter_map(Move::from_op) {
                for n in m.names() {
                    later.entry(n.to_string()).or_insert(id.clone());
                }
            }
            if let Some(par) = &p.parent {
                cur = Some((par.clone(), self.raw_patch(par).await?));
            }
        }
        Ok(BranchSet { heads: vec![head.clone()], legacy: vec![head.clone()], ..BranchSet::default() })
    }

    /// Hashes the new definitions of these moves refer to, each with the name that holds it in
    /// the first of `nss` that has it (the first in UTF-16 order if several do). Hashes the same
    /// moves write are left out.
    async fn uses_of(&mut self, moves: &[Move], nss: &[&NsMap]) -> CbResult<IndexMap<String, String>> {
        let new: Vec<String> = moves.iter().filter_map(|m| m.new_hash().map(str::to_string)).collect();
        // Only what the new definitions use directly is read.
        self.load_shallow(new.iter()).await?;
        let own: HashSet<&str> = new.iter().map(|h| key_of(h)).collect();
        let revs: Vec<HashMap<&str, &str>> = nss
            .iter()
            .map(|ns| {
                let mut rev: HashMap<&str, &str> = HashMap::new();
                for (n, h) in ns.iter() {
                    let e = rev.entry(h.as_str()).or_insert(n.as_str());
                    if utf16_cmp(n, e) == std::cmp::Ordering::Less {
                        *e = n.as_str();
                    }
                }
                rev
            })
            .collect();
        let mut out: IndexMap<String, String> = IndexMap::new();
        for h in &new {
            let (terms, types) = direct_deps(&self.def(h));
            for x in terms.iter().chain(types.iter()) {
                if own.contains(key_of(x)) {
                    continue;
                }
                if let Some(n) = revs.iter().find_map(|r| r.get(x.as_str())) {
                    out.insert(x.clone(), n.to_string());
                }
            }
        }
        out.sort_by(|a, _, b, _| utf16_cmp(a, b));
        Ok(out)
    }

    /// What the definitions that these moves write or rename call a hash, as `ns` (which they left)
    /// has it, where a reader of the change would take it for another name.
    fn written_in(&self, moves: &[Move], uses: &IndexMap<String, String>, ns: &NsMap) -> Written {
        let naming = Naming::new(self, ns);
        let taken = names_in(moves, uses);
        let mut out = Written::new();
        for (n, h) in moves.iter().filter_map(Move::leaves) {
            if naming.is_library(n) {
                continue;
            }
            let (terms, types) = direct_deps(&self.def(h));
            for x in terms.into_iter().chain(types).chain(self.members_used(h)) {
                let names: Option<Vec<String>> = naming.called(n, &x).into_iter().map(|w| w.map(str::to_string)).collect();
                let Some(mut names) = names else { continue };
                if taken.get(&x).is_some_and(|t| names.iter().all(|w| w == t)) {
                    continue;
                }
                let called = if names.iter().all(|w| *w == names[0]) { Called::By(names.swap_remove(0)) } else { Called::Each(names) };
                out.entry(n.to_string()).or_default().insert(x, called);
            }
        }
        out.sort_by(|a, _, b, _| utf16_cmp(a, b));
        out.values_mut().for_each(|m| m.sort_by(|a, _, b, _| utf16_cmp(a, b)));
        out
    }

    /// Record what an edit wrote as a change on top of the branch's set. Returns the set after
    /// it; the change record and the `by` map go out with the next `flush`.
    pub(crate) async fn record_change(
        &mut self,
        set: BranchSet,
        cur_ns: &NsMap,
        r: &crate::Edited,
        author: &str,
        intent: &str,
        time: &str,
    ) -> CbResult<SetInfo> {
        let mut moves: Vec<Move> = Vec::new();
        for m in authored_moves(&r.ops) {
            // Renaming a conflicted name settles it on the version that is here.
            if let Move::Rename { from, hash, .. } = &m
                && set.held.iter().any(|h| h.name == *from)
            {
                moves.push(Move::Move { name: from.clone(), from: hash.clone(), to: hash.clone() });
            }
            moves.push(m);
        }
        let lists = self.friend_moves(cur_ns, &r.ns, &set.by);
        for m in &lists {
            let Move::Close { ty, by } = m else { continue };
            let (Some(from), Some(to)) = (cur_ns.get(by), r.ns.get(by)) else { continue };
            if self.is_pinned(&r.ns, by) || moves.iter().any(|m| m.names().contains(&by.as_str())) {
                continue;
            }
            // Written again as it is, it would stay without anyone having said so.
            if set.held.iter().any(|h| h.name == *by) {
                return Err(err_with(
                    "conflict",
                    format!("`{by}` cannot be taken off the list of `{}`: it is held as a conflict", plain_name(ty)),
                    obj(&[("name", json!(by))]),
                    DiagParts::default().help(vec![shadow_core::error::Help::msg(format!("write `{by}` again in the same edit, which resolves it"))]),
                ));
            }
            moves.push(Move::Move { name: by.clone(), from: from.clone(), to: to.clone() });
        }
        moves.extend(lists);
        let mut uses = self.uses_of(&moves, &[&r.ns, cur_ns]).await?;
        let used: Vec<String> = uses.values().cloned().collect();
        // What it renamed is code that others may lack too, but none that this change relies on.
        let renamed = |m: &Move| if let Move::Rename { to, hash, .. } = m { Some(Move::Add { name: to.clone(), hash: hash.clone() }) } else { None };
        let renamed: Vec<Move> = moves.iter().filter_map(renamed).collect();
        for (h, n) in self.uses_of(&renamed, &[&r.ns, cur_ns]).await? {
            uses.entry(h).or_insert(n);
        }
        uses.sort_by(|a, _, b, _| utf16_cmp(a, b));
        let written = self.written_in(&moves, &uses, &r.ns);
        let (author, intent, time) = (author.to_string(), intent.to_string(), time.to_string());
        let mut rec = ChangeRecord { v: 1, kind: "change".into(), author, intent, time, moves, uses, written, deps: vec![], undo: r.undo.clone() };
        let touched: Vec<String> = Change::from_record(String::new(), rec.clone()).touches().into_keys().collect();
        let mut deps: Vec<String> = Vec::new();
        let written: IndexSet<&str> = rec.moves.iter().filter(|m| m.new_hash().is_some()).flat_map(Move::names).collect();
        let named = rec.written.iter().filter(|(of, _)| written.contains(of.as_str())).flat_map(|(_, m)| m.values()).flat_map(Called::names);
        for n in touched.iter().filter(|n| !is_pair(n)).chain(&used).chain(named) {
            deps.extend(set.last_moved(n));
        }
        // Who may look inside a type: whoever said so before of the same definition, and the
        // type. What a definition written here may look inside, it may because someone said so.
        for (made, t) in self.opaque_types(&r.ns) {
            let moved: Vec<String> = rec.moves.iter().filter_map(|m| m.lists(&made)).map(|by| pair(&made, by)).collect();
            if !moved.is_empty() {
                deps.extend(set.last_moved(&t.name));
            }
            let used = t.friends.iter().filter(|f| written.contains(f.as_str())).map(|f| pair(&made, f));
            deps.extend(moved.into_iter().chain(used).filter_map(|p| set.movers(&p)).flatten());
        }
        // Wherever it goes, what it takes back is there too.
        deps.extend(rec.undo.iter().flat_map(|u| u.took.iter().cloned()));
        rec.deps = sorted(deps);
        let body = serde_json::to_value(&rec).expect("change json");
        let id = hash_of(&body);
        self.put_object(format!("patches/{id}"), body.to_string());
        let mut heads: Vec<String> = set.heads.iter().filter(|h| !rec.deps.contains(h)).cloned().collect();
        heads.push(id.clone());
        let mut by = set.by.clone();
        for n in &touched {
            by.insert(n.clone(), id.clone());
        }
        let held = set.held.into_iter().filter(|h| !touched.contains(&h.name)).collect();
        let also = set.also.into_iter().filter(|(n, _)| !touched.contains(n)).collect();
        let by = self.put_ns(&by);
        Ok(SetInfo { change: Some(id), heads: sorted(heads), legacy: set.legacy, by, also, held, added: vec![], removed: vec![] })
    }

    /// What a patch records of the set `target`, but for the changes it added or removed.
    fn info_of(&mut self, g: &Graph, target: &HashSet<String>, moved: Moved) -> SetInfo {
        let Moved { by, also, held } = moved;
        let by = self.put_ns(&by);
        SetInfo { heads: g.frontier(target), legacy: g.legacy_frontier(target), by, also, held, ..SetInfo::default() }
    }

    /// Hashes a patch from before change sets refers to, named as in the namespace it left.
    async fn legacy_uses(&mut self, c: &Change) -> CbResult<IndexMap<String, String>> {
        let Some(result) = &c.result else { return Ok(IndexMap::new()) };
        let ns = self.get_ns(result).await?;
        self.uses_of(&c.moves, &[&ns]).await
    }

    /// Apply changes, in this order, to a namespace that has the changes `there`: all their moves,
    /// then once the callers of what they moved, and their own new definitions where a name these
    /// use holds another hash here. A move on a held name is applied only for the candidate the
    /// namespace holds. `moved` is what [`Graph::analyze`] says of the whole set.
    pub(crate) async fn apply_changes(
        &mut self,
        before: NsMap,
        order: &[String],
        g: &Graph,
        there: &HashSet<String>,
        moved: &Moved,
    ) -> CbResult<(NsMap, Vec<Todo>)> {
        let contested = g.contested(moved);
        let lists = g.lists(&moved.by);
        let mut renames = Renames::default();
        if there.iter().any(|id| g.nodes[id].moves.iter().any(|m| matches!(m, Move::Rename { .. }))) {
            g.order(there).iter().for_each(|id| renames.add(&g.nodes[id], &contested));
        }
        let known = renames.known_to(there.iter());
        // Read together what is read for each change.
        self.load_shallow(order.iter().flat_map(|id| &g.nodes[id].moves).filter_map(Move::new_hash)).await?;
        let mut step = Step { ns: before.clone(), applied: vec![], wrote: IndexMap::new() };
        for id in order {
            let c = &g.nodes[id];
            c.moves.iter().for_each(|m| step.apply(c, m, &contested.does(&c.id, m)));
            renames.add(c, &contested);
        }
        let came = self.came(&step.ns, &step.wrote, &renames).await?;
        let gone = renames.all.iter().map(|l| l.name).filter(|n| before.contains_key(*n));
        let renamed = gone.map(|n| (n.to_string(), renames.now(n, &known, &step.ns).to_string())).filter(|(was, now)| was != now).collect();
        self.follow(before, step, renamed, came, &lists).await
    }

    /// Have the callers follow what changes moved: `step` is where their moves took `before`,
    /// where they `renamed` some, with code that calls things as `came` says.
    async fn follow(&mut self, before: NsMap, step: Step<'_>, renamed: IndexMap<String, String>, came: Came, lists: &Lists) -> CbResult<(NsMap, Vec<Todo>)> {
        let Step { mut ns, applied, .. } = step;
        self.bring_friends(&before, &mut ns, &applied, lists).await?;
        if settled(&before, &ns, &applied, &renamed, &came) && !self.moves_impls(&ns, &applied, &came).await? {
            return Ok((ns, vec![]));
        }
        let e = self.derive_callers(&ns, Arrived { before: &before, renamed, came }).await?;
        Ok((e.ns, e.todos))
    }

    /// The definitions that changes wrote, with what they call the hashes they refer to by now.
    async fn came(&mut self, ns: &NsMap, wrote: &IndexMap<String, Wrote<'_>>, renames: &Renames<'_>) -> CbResult<Came> {
        let mut out = Came::default();
        // What each change calls things.
        let mut says: HashMap<&str, HashMap<String, String>> = HashMap::new();
        for (name, w) in wrote {
            let c = w.by;
            if !says.contains_key(c.id.as_str()) {
                let uses = if c.legacy { self.legacy_uses(c).await? } else { c.uses.clone() };
                says.insert(&c.id, names_in(&c.moves, &uses));
            }
            let (names, known) = (&says[c.id.as_str()], &renames.known[c.id.as_str()]);
            let now = |n: &String| renames.now(n, known, ns).to_string();
            let h = &ns[name];
            self.load_shallow([h]).await?;
            let (terms, types) = direct_deps(&self.def(h));
            let mut calls = HashMap::from([(h.clone(), Called::By(name.clone()))]);
            for x in terms.into_iter().chain(types).chain(self.members_used(h)) {
                let called = match c.written.get(w.name).and_then(|m| m.get(&x)) {
                    Some(Called::Each(ns)) => Called::Each(ns.iter().map(now).collect()),
                    Some(Called::By(n)) => Called::By(now(n)),
                    None => match names.get(&x) {
                        Some(n) => Called::By(now(n)),
                        None => continue,
                    },
                };
                calls.insert(x, called);
            }
            out.calls.insert(name.clone(), calls);
        }
        Ok(out)
    }

    /// The namespace a set of changes gives, applied from nothing (tests and checks; a branch
    /// applies only what it adds to the namespace it has).
    pub async fn materialize(&mut self, heads: &[String]) -> CbResult<NsMap> {
        let g = self.explore(heads).await?;
        let all = g.closure(heads);
        let order = g.order(&all);
        let r = self.apply_changes(NsMap::new(), &order, &g, &HashSet::new(), &g.analyze(&all)).await;
        if r.is_err() {
            self.unsent.clear();
        }
        let (ns, _) = r?;
        self.flush().await?;
        Ok(ns)
    }

    /// A change by full id, `#prefix`, or the id of a patch that recorded it.
    pub async fn change_id(&self, r: &str) -> CbResult<String> {
        let full = match r.strip_prefix('#') {
            Some(p) => {
                // A prefix of the hex, in any hash version the store may hold (sh1_ before a rehash, sh2_ after).
                let mut keys: Vec<String> = vec![];
                for v in shadow_core::hash::VERSIONS {
                    keys.extend(
                        self.store.list(&format!("patches/{}_{p}", v.name)).await.map_err(store_err)?.into_iter().map(|k| k["patches/".len()..].to_string()),
                    );
                }
                match keys.len() {
                    1 => keys[0].clone(),
                    0 => return Err(err("missing", format!("no change {r}"))),
                    n => return Err(err("missing", format!("{r} matches {n} changes and patches; give more of the hash"))),
                }
            }
            None => r.to_string(),
        };
        let v = self.raw_patch(&full).await?;
        match set_info(&full, &v)? {
            Some(SetInfo { change: Some(c), .. }) => Ok(c),
            Some(_) => Err(err("missing", format!("{} is a merge or a back-out, not a change; `shadow changes` lists the changes", short_hash(&full)))),
            None => Ok(full),
        }
    }

    /// A branch's changes, newest first (by time), at most `limit`.
    pub async fn changes(&mut self, branch: &str, limit: usize) -> CbResult<ChangeList> {
        let Some((ptr, _)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
        let set = self.branch_set(&ptr).await?;
        let mut queue: BinaryHeap<(String, String)> = BinaryHeap::new();
        let mut seen: HashSet<String> = HashSet::new();
        for h in &set.heads {
            let c = self.get_change(h).await?;
            seen.insert(h.clone());
            queue.push((c.time.clone(), h.clone()));
        }
        let mut out = Vec::new();
        while out.len() < limit {
            let Some((_, id)) = queue.pop() else { break };
            let c = self.get_change(&id).await?;
            for d in &c.deps {
                if seen.insert(d.clone()) {
                    let dc = self.get_change(d).await?;
                    queue.push((dc.time.clone(), d.clone()));
                }
            }
            out.push(c);
        }
        Ok(ChangeList { branch: branch.to_string(), changes: out, held: set.held, more: !queue.is_empty() })
    }

    /// The conflicts a branch holds.
    pub async fn held(&mut self, branch: &str) -> CbResult<Vec<Held>> {
        let Some((ptr, _)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
        Ok(self.branch_set(&ptr).await?.held)
    }

    /// Merge one branch into another: add the changes `from` has and `into` lacks to `into`'s
    /// set. Nothing is replayed or rewritten; callers are derived on the result, and a name both
    /// sides moved independently is held as a conflict instead of refusing the merge.
    pub async fn merge(&mut self, from: &str, into: &str, author: &str) -> CbResult<EditResult> {
        let Some((src, _)) = self.get_branch(from).await? else { return Err(err("missing", format!("no branch named '{from}'"))) };
        let heads = self.branch_heads(&src).await?;
        let name = from.to_string();
        let mut r = self
            .bring(into, &heads, author, &move |cs: &[&Change]| {
                let first = cs.first().map(|c| c.intent.as_str()).unwrap_or_default();
                let more = if cs.len() > 1 { format!(" and {} more", cs.len() - 1) } else { String::new() };
                format!("Merge {name}: {first}{more}")
            })
            .await?;
        if !r.noop {
            r.docs = self.merge_docs(Some(from), into, &r.result, &r.ops).await?;
        }
        Ok(r)
    }

    /// Add the changes `heads` reach (and what they depend on) to branch `into`: a merge of
    /// exactly what a request offered, whatever its branch holds now.
    pub async fn merge_heads(&mut self, into: &str, heads: &[String], author: &str, intent: &str) -> CbResult<EditResult> {
        let intent = intent.to_string();
        self.bring(into, heads, author, &move |_: &[&Change]| intent.clone()).await
    }

    /// The changes a branch pointer moving from `old` to `new` would add, as stored (a branch
    /// rule checks who wrote them).
    pub async fn landing(&mut self, old: Option<&BranchPtr>, new: &BranchPtr) -> CbResult<Vec<Change>> {
        let new_heads = self.branch_heads(new).await?;
        let old_heads = match old {
            Some(o) => self.branch_heads(o).await?,
            None => vec![],
        };
        let roots: Vec<String> = old_heads.iter().chain(&new_heads).cloned().collect();
        let g = self.explore(&roots).await?;
        let have = g.closure(&old_heads);
        let new: HashSet<String> = g.closure(&new_heads).into_iter().filter(|c| !have.contains(c)).collect();
        Ok(g.order(&new).iter().map(|id| g.nodes[id].clone()).collect())
    }

    /// Every change a branch has. The last few answers are kept.
    async fn changes_on(&mut self, branch: &BranchPtr) -> CbResult<Arc<HashSet<String>>> {
        let Some(head) = &branch.head else { return Ok(Arc::default()) };
        if let Some((_, had)) = self.had.iter().find(|(h, _)| h == head) {
            return Ok(had.clone());
        }
        let heads = self.branch_heads(branch).await?;
        let had: Arc<HashSet<String>> = Arc::new(self.explore(&heads).await?.nodes.into_keys().collect());
        if self.had.len() == MAX_HAD {
            self.had.remove(0);
        }
        self.had.push((head.clone(), had.clone()));
        Ok(had)
    }

    /// The changes that adding what `heads` reach to branch `into` would bring, in the order they
    /// would apply: those [`Codebase::preview`] lists, without trying the merge. Only what the
    /// branch lacks is read, but for the first question about it.
    pub async fn incoming(&mut self, into: &str, heads: &[String]) -> CbResult<Vec<Change>> {
        let Some((dst, _)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
        let have = self.changes_on(&dst).await?;
        let mut g = self.explore_past(heads, &have).await?;
        let order = g.order(&g.nodes.keys().cloned().collect());
        Ok(order.iter().filter_map(|id| g.nodes.remove(id)).collect())
    }

    /// What adding the changes `incoming` reaches to branch `into` would do, without writing
    /// anything: the changes it would bring (in the order they would apply), the names held as
    /// conflicts on the result that a brought change takes part in, and the namespace after.
    /// The last few answers are kept: someone reading a review asks for the same one many times.
    pub async fn preview(&mut self, into: &str, incoming: &[String]) -> CbResult<Preview> {
        let Some((dst, _)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
        let of = (dst.ns.clone(), dst.head.clone(), incoming.to_vec());
        if let Some(i) = self.previews.iter().position(|(k, _)| *k == of) {
            let kept = self.previews.remove(i);
            self.previews.push(kept.clone());
            return Ok(kept.1);
        }
        let p = self.preview_onto(&dst, incoming).await?;
        if self.previews.len() == MAX_PREVIEWS {
            self.previews.remove(0);
        }
        self.previews.push((of, p.clone()));
        Ok(p)
    }

    async fn preview_onto(&mut self, dst: &BranchPtr, incoming: &[String]) -> CbResult<Preview> {
        let dst_set = self.branch_set(dst).await?;
        let roots: Vec<String> = dst_set.heads.iter().chain(incoming.iter()).cloned().collect();
        let g = self.explore(&roots).await?;
        let have = g.closure(&dst_set.heads);
        let new: HashSet<String> = g.closure(incoming).into_iter().filter(|c| !have.contains(c)).collect();
        let dst_ns = self.get_ns(&dst.ns).await?;
        if new.is_empty() {
            return Ok(Preview { base: dst.ns.clone(), changes: vec![], held: vec![], todos: vec![], ns: dst_ns.clone(), before: dst_ns });
        }
        let target: HashSet<String> = have.union(&new).cloned().collect();
        let order = g.order(&new);
        let moved = g.analyze(&target);
        let base = self.ready_for((dst, &dst_set, &dst_ns), &have, &g, &moved).await?;
        let applied = self.add_changes(base, &g, &target, &moved).await;
        // Derived callers stay in the cache, for showing them; nothing is written.
        self.unsent.clear();
        let (ns, todos) = applied?;
        let held = moved.held.into_iter().filter(|h| h.candidates.iter().any(|c| new.contains(&c.change))).collect();
        let changes = order.iter().map(|id| g.nodes[id].clone()).collect();
        Ok(Preview { base: dst.ns.clone(), changes, held, todos, ns, before: dst_ns })
    }

    /// Add one change (and whatever it depends on that the branch lacks) to a branch. One that
    /// was backed out there is brought back.
    pub async fn pick(&mut self, change: &str, into: &str, author: &str) -> CbResult<EditResult> {
        let id = self.change_id(change).await?;
        if self.has_change(into, &id).await? {
            return self.turn(&id, into, true, false, author).await;
        }
        let mut r = self
            .bring(into, std::slice::from_ref(&id), author, &|cs: &[&Change]| {
                let main = cs.iter().find(|c| c.id == id).map(|c| c.intent.as_str()).unwrap_or_default();
                let with = if cs.len() > 1 { format!(" and {} that it needs", cs.len() - 1) } else { String::new() };
                format!("Pick \"{main}\"{with}")
            })
            .await?;
        if !r.noop {
            r.docs = self.merge_docs(None, into, &r.result, &r.ops).await?;
        }
        Ok(r)
    }

    /// Add the changes `incoming` reaches to branch `into`'s set.
    async fn bring(&mut self, into: &str, incoming: &[String], author: &str, intent_of: &(dyn Fn(&[&Change]) -> String + Send + Sync)) -> CbResult<EditResult> {
        for _ in 0..8 {
            let Some((dst, etag)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
            let dst_set = self.branch_set(&dst).await?;
            let roots: Vec<String> = dst_set.heads.iter().chain(incoming.iter()).cloned().collect();
            let g = self.explore(&roots).await?;
            let have = g.closure(&dst_set.heads);
            let new: HashSet<String> = g.closure(incoming).into_iter().filter(|c| !have.contains(c)).collect();
            if new.is_empty() {
                return Ok(nothing(&dst));
            }
            let target: HashSet<String> = have.union(&new).cloned().collect();
            let order = g.order(&new);
            let moved = g.analyze(&target);
            let dst_ns = self.get_ns(&dst.ns).await?;
            let base = self.ready_for((&dst, &dst_set, &dst_ns), &have, &g, &moved).await?;
            let applied = self.add_changes(base, &g, &target, &moved).await;
            let (ns, todos) = match applied {
                Ok(x) => x,
                Err(e) => {
                    self.unsent.clear();
                    return Err(e);
                }
            };
            let written: HashSet<String> = order.iter().flat_map(|id| g.nodes[id].names()).collect();
            let mut ops = ns_ops(&dst_ns, &ns, &written, |n| dst_ns.written().get(n) != ns.written().get(n));
            ops.extend(self.list_ops(&dst_ns, &ns).await?);
            let cs: Vec<&Change> = order.iter().map(|id| &g.nodes[id]).collect();
            let info = SetInfo { added: order.clone(), ..self.info_of(&g, &target, moved) };
            if let Some(r) = self.move_branch(into, &dst, &etag, ns, ops, todos, author, intent_of(&cs), info).await? {
                return Ok(r);
            }
        }
        Err(err("contention", format!("branch '{into}' is too contended; try again")))
    }

    /// The newest version of a branch with no changes but these, and the set it has.
    async fn newest_within(&mut self, branch: &BranchPtr, changes: &HashSet<String>, g: &Graph) -> CbResult<(NsMap, HashSet<String>)> {
        let mut p = branch.head.clone();
        while let Some(h) = p {
            let v = self.raw_patch(&h).await?;
            let set = g.closure(&frontier_of_patch(&h, &v)?);
            if set.is_subset(changes) {
                return Ok((self.get_ns(&patch_of(&h, &v)?.result).await?, set));
            }
            p = v.get("parent").and_then(Value::as_str).map(str::to_string);
        }
        Ok((NsMap::new(), HashSet::new()))
    }

    /// The version of a branch to apply more changes to, and the changes it has: the branch as it
    /// is, but where a name follows another change now than the one it followed (`moved` is what
    /// all of them say). What that one did has to be undone, so the branch is made again from its
    /// newest version before it.
    async fn ready_for(
        &mut self,
        (branch, there, ns): (&BranchPtr, &BranchSet, &NsMap),
        have: &HashSet<String>,
        g: &Graph,
        moved: &Moved,
    ) -> CbResult<(NsMap, HashSet<String>)> {
        let there = Moved { by: there.by.clone(), also: there.also.clone(), held: there.held.clone() };
        let (before, after) = (g.contested(&there), g.contested(moved));
        if !have.iter().any(|id| g.nodes[id].moves.iter().any(|m| before.does(id, m) != after.does(id, m))) {
            return Ok((ns.clone(), have.clone()));
        }
        let whole = |id: &&String| g.nodes[*id].moves.iter().all(|m| before.does(id, m) == Does::All && after.does(id, m) == Does::All);
        let whole: HashSet<String> = have.iter().filter(whole).cloned().collect();
        self.newest_within(branch, &whole, g).await
    }

    /// Apply the changes `set` has and a branch, as `ready_for` gives it, lacks.
    async fn add_changes(&mut self, (base, there): (NsMap, HashSet<String>), g: &Graph, set: &HashSet<String>, moved: &Moved) -> CbResult<(NsMap, Vec<Todo>)> {
        let rest: HashSet<String> = set.difference(&there).cloned().collect();
        self.apply_changes(base, &g.order(&rest), g, &there, moved).await
    }

    async fn has_change(&mut self, branch: &str, id: &str) -> CbResult<bool> {
        let Some((ptr, _)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
        Ok(self.changes_on(&ptr).await?.contains(id))
    }

    /// Take back what a change did to a branch: the names it moved are what they were without it
    /// again, as they would be written now, and what calls them follows. A change of its own does
    /// that, so it goes wherever the branch's changes go, and backing that one out brings the
    /// first one back. Changes that build on it are backed out too when `with_dependents`;
    /// otherwise they are listed and nothing changes.
    pub async fn back_out(&mut self, change: &str, branch: &str, with_dependents: bool, author: &str) -> CbResult<EditResult> {
        let id = self.change_id(change).await?;
        if !self.has_change(branch, &id).await? {
            return Err(err("missing", format!("change {} is not on '{branch}'", short_hash(&id))));
        }
        self.turn(&id, branch, false, with_dependents, author).await
    }

    /// Have the names of a branch as change `id`, which it has, left them (`keep`), or as they
    /// would be without it.
    async fn turn(&mut self, id: &str, branch: &str, keep: bool, with_dependents: bool, author: &str) -> CbResult<EditResult> {
        for _ in 0..8 {
            let Some((dst, etag)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
            let set = self.branch_set(&dst).await?;
            let g = self.explore(&set.heads).await?;
            let all = g.closure(&set.heads);
            let turns = g.turns(&all);
            // Of one that backed a change out, or brought it back, it is that change that counts.
            let (id, backed_out) = turns.0.get(id).map_or((id, false), |t| (&t.of, t.out));
            let on = keep != backed_out;
            let (c, short) = (&g.nodes[id], short_hash(id));
            let taken_back = turns.taken_back(&all);
            let undo = turns.last(id, on, &all);
            if undo.is_empty() {
                let by = taken_back.get(&c.id).map(|t| (&g.nodes[*t], turns.0[*t].of != *id));
                let already = if keep { "" } else { " already" };
                return match by {
                    Some((t, true)) => {
                        let t_short = short_hash(&t.id);
                        let msg = format!("{short} is backed out of '{branch}'{already}, along with a change it builds on: {t_short} {}", t.intent);
                        let help = format!("bring them back together: `shadow back-out {t_short} --on {branch}`");
                        let help = if keep { vec![shadow_core::error::Help::msg(help)] } else { vec![] };
                        Err(err_with("usage", msg, obj(&[]), DiagParts::default().help(help)))
                    }
                    _ if keep => Ok(nothing(&dst)),
                    by => Err(err("usage", format!("{short} is {} '{branch}' already: {}", if by.is_some() { "backed out of" } else { "on" }, c.intent))),
                };
            }
            let above = g.building_on(&undo, &all);
            let gone: HashSet<String> = undo.union(&above).cloned().collect();
            // One that was taken back is no reason to ask, nor is what did that.
            let cancelled = turns.cancelled(&gone, &all);
            let above: HashSet<String> = above.into_iter().filter(|c| !taken_back.contains_key(c) && !cancelled.contains(c)).collect();
            let (n, builds) = (above.len(), if above.len() == 1 { "builds" } else { "build" });
            if n > 0 && !with_dependents {
                let list: Vec<&Change> = g.order(&above).iter().map(|d| &g.nodes[d]).collect();
                let mut lines: Vec<String> = list.iter().take(MAX_LISTED).map(|c| format!("{} {}", short_hash(&c.id), c.intent)).collect();
                if n > MAX_LISTED {
                    lines.push(format!("and {} more", n - MAX_LISTED));
                }
                let detail: Vec<Value> = list.iter().map(|c| json!({ "change": c.id, "intent": c.intent })).collect();
                let help = if keep {
                    let out = undo.iter().map(|u| short_hash(u)).min().unwrap_or_default();
                    format!("back them out too: `shadow back-out {out} --on {branch} --with-dependents`")
                } else {
                    "back them out too with `--with-dependents`".into()
                };
                let (s, says, what) = (if n == 1 { "" } else { "s" }, if on { "bring back" } else { "back out" }, if on { "its back-out" } else { "it" });
                return Err(err_with(
                    "dependents",
                    format!("cannot {says} {short}: {n} change{s} on '{branch}' {builds} on {what}: {}", lines.join("; ")),
                    obj(&[("dependents", Value::Array(detail))]),
                    DiagParts::default().help(vec![shadow_core::error::Help::msg(help)]),
                ));
            }
            // Those that went along with it before do so again.
            let mut with = turns.along(&undo);
            with.retain(|c| taken_back.get(c).is_none_or(|t| undo.contains(*t)));
            if !on {
                with.extend(above.iter().cloned());
            }
            let need = |n: usize| if n == 1 { "needs" } else { "need" };
            let mut title = format!("{} \"{}\"", if on { "Bring back" } else { "Back out" }, c.intent);
            if !with.is_empty() {
                title += &format!(" and {} that {} it", with.len(), need(with.len()));
            }
            if on && n > 0 {
                title += &format!(" without {n} that {} it gone", need(n));
            }
            let undo = Undo { change: id.to_string(), out: !on, took: sorted(undo.union(&above).cloned().collect()) };
            let ns = self.get_ns(&dst.ns).await?;
            let made = self.without(branch, ns, set, &g, &all, &gone, author, &title, undo).await;
            let Some((r, info)) = made.inspect_err(|_| self.unsent.clear())? else { return Ok(nothing(&dst)) };
            if let Some(mut r) = self.move_branch(branch, &dst, &etag, r.ns, r.ops, r.todos, author, title, info).await? {
                r.docs = self.merge_docs(None, branch, &r.result, &r.ops).await?;
                return Ok(r);
            }
        }
        Err(err("contention", format!("branch '{branch}' is too contended; try again")))
    }

    /// The change that takes back what the changes `gone` did to a branch, and the names after
    /// it. None if they did nothing that others didn't do, too.
    #[allow(clippy::too_many_arguments)]
    async fn without(
        &mut self,
        branch: &str,
        ns: NsMap,
        set: BranchSet,
        g: &Graph,
        all: &HashSet<String>,
        gone: &HashSet<String>,
        author: &str,
        intent: &str,
        undo: Undo,
    ) -> CbResult<Option<(Edited, SetInfo)>> {
        let back = g.back(gone, all, &ns)?;
        let moves = back.renames.iter().chain(&back.moves).cloned().collect();
        let (author, intent, time) = (author.to_string(), intent.to_string(), (self.clock)());
        let (uses, written, deps) = (IndexMap::new(), Written::new(), set.heads.clone());
        let c = Change::from_record(String::new(), ChangeRecord { v: 1, kind: "change".into(), author, intent, time, moves, uses, written, deps, undo: None });
        let mut step = Step { ns: ns.clone(), applied: vec![], wrote: IndexMap::new() };
        c.moves.iter().for_each(|m| step.apply(&c, m, &Does::All));

        // What is there again calls things as whoever wrote it did, by the names that those have
        // now without what is taken back, here or by one of the others.
        let left: HashSet<String> = all.difference(gone).cloned().collect();
        let (others, turns) = (g.analyze(&left), g.turns(&left));
        let (contested, taken_back) = (g.contested(&others), turns.taken_back(&left));
        let mut names = Renames::default();
        for c in g.order(all).iter().map(|id| &g.nodes[id]) {
            if gone.contains(&c.id) || taken_back.contains_key(&c.id) { names.skip(c) } else { names.add(c, &contested) }
        }
        for (name, by) in &back.wrote {
            step.wrote.insert(name.clone(), Wrote { by: &g.nodes[by], name });
        }
        let came = self.came(&step.ns, &step.wrote, &names).await?;
        if let Some((of, name)) = came.lost(&step.ns) {
            let by = g.taken_by(all, name);
            let since = by.map(|c| format!(" since {} {}", short_hash(&c.id), c.intent)).unwrap_or_default();
            let help = by.map(|c| shadow_core::error::Help::msg(format!("back that out first: `shadow back-out {} --on {branch}`", short_hash(&c.id))));
            return Err(err_with(
                "conflict",
                format!("`{of}` would call `{name}` again, which is gone{since}"),
                obj(&[("name", json!(of)), ("uses", json!(name))]),
                DiagParts::default().help(help.into_iter().collect()),
            ));
        }
        // Who may look inside a type is what the others say of it.
        let mut lists = g.lists(&others.by);
        back.lists.iter().for_each(|ty| _ = lists.entry(ty.clone()).or_default());
        step.applied.extend(gone.iter().flat_map(|id| &g.nodes[id].moves).filter(|m| matches!(m, Move::Open { .. } | Move::Close { .. })));
        let renamed: Vec<(String, String)> =
            back.renames.iter().filter_map(|m| if let Move::Rename { from, to, .. } = m { Some((from.clone(), to.clone())) } else { None }).collect();
        let (after, todos) = self.follow(ns.clone(), step, renamed.iter().cloned().collect(), came, &lists).await?;

        let mut ops: Vec<PatchOp> = vec![];
        let mut before = ns.clone();
        for m in back.renames {
            match m {
                Move::Rename { from, to, hash } => {
                    before.shift_remove(&from);
                    before.insert(to.clone(), hash.clone());
                    ops.push(PatchOp::Rename { from, to, hash });
                }
                Move::Delete { name, hash } => {
                    before.shift_remove(&name);
                    ops.push(PatchOp::Delete { name, hash });
                }
                _ => {}
            }
        }
        let (was, is) = (Refs::new(self.naming(&ns), renamed.iter().cloned().collect(), Came::default()), self.naming(&after));
        ops.extend(ns_ops(&before, &after, &back.wrote.into_keys().collect(), |n| self.reworded(&was, &is, n)));
        ops.extend(back.settles);
        if ns.friends != after.friends {
            let (was, is) = (self.load_opaque_types(&ns).await?, self.load_opaque_types(&after).await?);
            ops.extend(self.friend_ops(&was, &is, &renamed));
        }
        if ops.is_empty() {
            return Ok(None);
        }
        let r = Edited { ns: after, ops, todos, undo: Some(undo), ..Edited::default() };
        let info = self.record_change(set, &ns, &r, &c.author, &c.intent, &c.time).await?;
        Ok(Some((r, info)))
    }

    /// Write the patch for a set operation and move the branch with compare-and-swap. None if
    /// the branch moved meanwhile (the caller retries against it).
    #[allow(clippy::too_many_arguments)]
    async fn move_branch(
        &mut self,
        branch: &str,
        dst: &BranchPtr,
        etag: &str,
        ns: NsMap,
        ops: Vec<PatchOp>,
        todos: Vec<Todo>,
        author: &str,
        intent: String,
        info: SetInfo,
    ) -> CbResult<Option<EditResult>> {
        let ns_hash = self.put_ns(&ns);
        let patch = PatchObj {
            v: 1,
            base: dst.ns.clone(),
            result: ns_hash.clone(),
            parent: dst.head.clone(),
            author: author.to_string(),
            intent,
            time: (self.clock)(),
            ops: ops.clone(),
            todos: todos.clone(),
            holes: vec![],
            rebased_from: None,
            set: Some(info),
        };
        let pv = serde_json::to_value(&patch).expect("patch json");
        let ph = hash_of(&pv);
        self.put_object(format!("patches/{ph}"), pv.to_string());
        self.flush().await?;
        let ptr = BranchPtr { v: 1, ns: ns_hash.clone(), head: Some(ph.clone()), seq: dst.seq + 1 };
        let ok = self.store.put_if_match(&format!("refs/ns/{branch}"), &serde_json::to_string(&ptr).expect("ptr json"), Some(etag)).await.map_err(store_err)?;
        if ok.is_none() {
            return Ok(None);
        }
        Ok(Some(EditResult {
            noop: false,
            patch: Some(ph),
            base: dst.ns.clone(),
            result: ns_hash,
            ops,
            unchanged: vec![],
            held: vec![],
            todos,
            holes: vec![],
            rebased_from: None,
            warnings: vec![],
            docs: vec![],
        }))
    }
}
