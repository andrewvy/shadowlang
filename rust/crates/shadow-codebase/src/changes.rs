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
//! name these use holds another hash there, are re-derived against the result, exactly as one edit
//! with all those moves propagates to its dependents. So the work goes by the code the changes
//! reach, not by how many they are. What no longer checks is a to-do. It follows those of the
//! changes that it can, each of them whole (see [`parts`]), and for the rest it keeps the version
//! it had there, or the one its change wrote. A rename moves whatever its name holds there,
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
//! too. A change to code that it calls doesn't, also where the two call each other: the name only
//! follows that. While it lasts, the name follows that one candidate and what led to it, and
//! nothing the others did to the name is applied. Where the two only touch different spots of a
//! definition, the merge that brings them together writes that later change itself (see [`both`]).
//!
//! All of that goes by names, and says enough as long as each is given once and taken away once.
//! Where a name comes up twice, as two changes each gave a definition another one, or a name went to
//! something else, what counts is which definition each change was about: see [`defs`].
//!
//! The names under a library's alias go with its pin (see [`crate::pins`]): once the moves are
//! in, they are what the pin that is there exports. So a library is held as one, under its alias.
//!
//! A change is taken back by another one, which says so (`undo`, see [`undo`]). Where one side
//! took a change back, the other side's version of a name is no conflict if it was made without
//! that change. If it was made on it, it is one.

mod both;
mod defs;
mod listed;
mod parts;
pub(crate) mod settle;
mod undo;

pub use defs::GoesOn;
pub use settle::{Answer, Conflict, Say, Side, Together, Wrong};
pub use undo::Undo;

use crate::behind::uses_gone;
use crate::edit::{Arrived, PatchObj, PatchOp, Todo};
use crate::friends::{Lists, in_pair, is_pair, pair};
use crate::names::{Came, Renamed};
use crate::offer::{DocsOffer, NewNames};
use crate::{BranchPtr, Called, CbResult, Codebase, EditResult, Edited, Naming, NsMap, Written, err, err_with, is_store_err, key_of, newer, obj, store_err};
use defs::{Defs, Settles, View};
use futures::future::join_all;
use indexmap::{IndexMap, IndexSet};
use parts::Since;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_core::ast::plain_name;
use shadow_core::error::{DiagParts, ShadowError};
use shadow_core::hash::utf16_cmp;
use shadow_core::{hash_of, short_hash};
use shadow_lang::core::direct_deps;
use shadow_store::PARALLEL_READS;
use std::cell::LazyCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use undo::Standing;

/// How far back past a head patch written by a build without change sets to look for the set.
const LEGACY_LOOKBACK: usize = 8;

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
    pub(crate) fn leaves(&self) -> Option<(&str, &String)> {
        match self {
            Move::Add { name, hash } | Move::Move { name, to: hash, .. } | Move::Rename { to: name, hash, .. } => Some((name, hash)),
            _ => None,
        }
    }

    /// The definitions that its names held before and after.
    pub(crate) fn hashes(&self) -> Vec<&String> {
        match self {
            Move::Add { hash, .. } | Move::Rename { hash, .. } | Move::Delete { hash, .. } => vec![hash],
            Move::Move { from, to, .. } => vec![from, to],
            Move::Open { .. } | Move::Close { .. } => vec![],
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

    /// The names that it gives others for, each with the last one that it gives.
    fn renames(&self) -> Vec<(&str, &str)> {
        let mut out: Vec<(&str, &str)> = vec![];
        for m in &self.moves {
            let Move::Rename { from, to, .. } = m else { continue };
            match out.iter_mut().find(|(_, now)| now == from) {
                Some((_, now)) => *now = to,
                None => out.push((from, to)),
            }
        }
        out
    }

    /// The last name that it gives what was called `name`.
    fn new_name(&self, name: &str) -> Option<&str> {
        self.renames().into_iter().find(|(from, _)| *from == name).map(|(_, to)| to)
    }

    /// Each name the change touches, in the order its moves touch them, with its effect. Who may
    /// look inside what is there as [`pair`]s, open or not at all. Last the names it keeps as
    /// they are ([`Undo::kept`]).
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
        for (name, is) in self.undo.iter().flat_map(|u| &u.kept) {
            out.entry(name.clone()).or_insert_with(|| (is.clone(), is.clone()));
        }
        out
    }

    fn order_key(&self) -> (String, String) {
        (self.time.clone(), self.id.clone())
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
    /// The other changes that last moved a name, where independent ones are not in conflict
    /// ([`Moved::also`]).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub also: IndexMap<String, Vec<String>>,
    /// The changes that gave what a name holds the other names that it has too ([`Moved::beside`]).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub beside: IndexMap<String, Vec<String>>,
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
    /// The target's namespace hash now, and its newest patch.
    pub base: String,
    pub head: Option<String>,
    /// The changes the merge would add, in the order they would apply.
    pub changes: Vec<Change>,
    /// Names that one of `changes` and another change moved to different things, and that hold what
    /// both did after the merge ([`both`]). So the merge writes these itself.
    pub both: Vec<Held>,
    /// What the names of before are called after it.
    pub renamed: NewNames,
    /// Names held as conflicts after the merge that one of `changes` takes part in.
    pub held: Vec<Held>,
    /// Callers that no longer check after the merge.
    pub todos: Vec<Todo>,
    /// The target's names before and after.
    pub before: NsMap,
    pub ns: NsMap,
}

impl Preview {
    /// How the target's code becomes what it is after the merge.
    pub fn ops(&self) -> Vec<PatchOp> {
        let others = self.renamed.wrote().chain(self.both.iter().map(|h| &h.name)).cloned();
        let written = self.changes.iter().flat_map(Change::names).chain(others).collect();
        ns_ops(&self.before, &self.ns, &written, |n| self.before.written().get(n) != self.ns.written().get(n))
    }

    /// What one of `changes` wrote that has another name than the change knew, or several: by what the
    /// change called it, all names that it has after the merge.
    pub fn renamed_of(&self, change: &str) -> Option<&IndexMap<String, Vec<String>>> {
        self.renamed.wrote.get(change)
    }

    /// About how much memory it takes.
    fn bytes(&self) -> usize {
        self.before.bytes() + self.ns.bytes() + written_bytes(&(&self.changes, &self.both, &self.renamed, &self.held, &self.todos))
    }
}

/// About how much memory something takes: twice what it does as JSON.
pub(crate) fn written_bytes(it: &impl Serialize) -> usize {
    serde_json::to_vec(it).map_or(0, |json| 2 * json.len())
}

/// A branch's change set, as its head patch describes it.
#[derive(Debug, Clone, Default)]
pub struct BranchSet {
    pub heads: Vec<String>,
    pub legacy: Vec<String>,
    pub by: NsMap,
    pub also: IndexMap<String, Vec<String>>,
    pub beside: IndexMap<String, Vec<String>>,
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
        let mut out = self.movers(name).unwrap_or_else(|| self.legacy.clone());
        out.extend(self.beside.get(name).into_iter().flatten().cloned());
        out
    }

    /// Put a change on top, which has the last word on all that it touches.
    fn add(&mut self, c: &Change) {
        let touched = c.touches();
        self.heads.retain(|h| !c.deps.contains(h));
        self.heads.push(c.id.clone());
        self.heads = sorted(std::mem::take(&mut self.heads));
        self.by.extend(touched.keys().map(|n| (n.clone(), c.id.clone())));
        self.also.retain(|n, _| !touched.contains_key(n));
        self.beside.retain(|n, _| !touched.contains_key(n));
        self.held.retain(|h| !touched.contains_key(&h.name));
    }
}

/// What a set of changes says of the names they moved ([`Graph::analyze`]).
#[derive(Debug, Clone, Default)]
pub struct Moved {
    /// The change that last moved each name: of several, the one made first, or for who may
    /// look inside what, one that lets them in.
    pub by: NsMap,
    /// The others that last moved it, where they left it the same, or where what one of them took
    /// back is all that they differ by.
    pub also: IndexMap<String, Vec<String>>,
    /// The changes that gave what a name holds the other names that it has too. Whoever changes it by
    /// this one has to know of them, or that would be for all of its names.
    pub beside: IndexMap<String, Vec<String>>,
    /// The names that independent changes last moved to different results.
    pub held: Vec<Held>,
    /// What became of the definitions whose names come up twice.
    defs: Arc<Defs>,
}

impl Moved {
    /// From the changes that moved each name last. Where they left a name at different things,
    /// `settles` may put the one first that it follows.
    fn of(last: IndexMap<String, Vec<Candidate>>, settles: impl Fn(&str, &mut Vec<Candidate>) -> bool) -> Moved {
        let mut out = Moved::default();
        for (name, mut last) in last {
            let mut held = false;
            if is_pair(&name) {
                last.sort_by_key(|c| c.hash.is_none());
            } else if last.iter().any(|c| c.hash != last[0].hash) {
                held = !settles(&name, &mut last);
            }
            out.by.insert(name.clone(), last[0].change.clone());
            if held {
                out.held.push(Held { name, candidates: last });
            } else if last.len() > 1 {
                out.also.insert(name, last.into_iter().skip(1).map(|c| c.change).collect());
            }
        }
        out
    }
}

/// A branch with its set and its names.
type Branch<'b> = (&'b BranchPtr, &'b BranchSet, &'b NsMap);

/// A branch with changes brought to it.
struct Joined {
    g: Graph,
    /// The changes that it had.
    have: HashSet<String>,
    /// The changes that it lacked, in the order they apply.
    new: Vec<String>,
    /// Those made to have what two others did in one definition ([`both`]), which come after them.
    made: Vec<String>,
    /// All it has now, and what that gives.
    all: HashSet<String>,
    moved: Moved,
    ns: NsMap,
    todos: Vec<Todo>,
    /// What `made` put together: names that would be held without it.
    both: Vec<Held>,
    /// Is this the branch as it is, so that all its conflicts count?
    as_is: bool,
}

impl Joined {
    /// Does this conflict count: one that a change takes part in which the branch lacked?
    fn met(&self, held: &Held) -> bool {
        self.as_is || held.candidates.iter().any(|c| !self.have.contains(&c.change))
    }

    /// What has a new name since those changes came, though one of the sides deleted it.
    fn goes_on(&self) -> Vec<GoesOn> {
        let now = &self.moved.defs.all().goes_on;
        if now.is_empty() {
            return vec![];
        }
        let before = self.g.base(NsMap::new(), self.have.clone(), &BranchSet::default(), &self.moved.defs).was;
        now.iter().filter(|g| !before.goes_on.contains(g)).cloned().collect()
    }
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

    /// For each name the changes of `subset` touch, the ones that touched it last, with what each
    /// left there: none of them depends on another. More than one means independent changes
    /// moved the same name. Only what those did counts that `counts` says so of.
    fn last_moved(&self, subset: &HashSet<String>, counts: &dyn Fn(&Change) -> bool) -> IndexMap<String, Vec<Candidate>> {
        // Newest first, so every change is seen after all the changes that depend on it, each
        // passing down the names it and those above it touched.
        let mut covered: HashMap<&str, Marks> = HashMap::new();
        let mut out: IndexMap<String, Vec<Candidate>> = IndexMap::new();
        for id in self.order(subset).iter().rev() {
            let c = &self.nodes[id];
            let mut down = covered.remove(id.as_str()).unwrap_or_default();
            for (n, (_, hash)) in if counts(c) { c.touches() } else { IndexMap::new() } {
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
        let undone = subset.iter().any(|id| self.nodes[id].undo.is_some());
        let standing = LazyCell::new(|| Standing::new(self, subset));
        let by_name = |name: &str, last: &mut Vec<Candidate>| undone && standing.settles(name, last);
        self.moved(subset, &|_| true, by_name, &|movers, last| undone && standing.settles_among(movers, last))
    }

    /// What those changes of a set say that `counts` says so of. Where they left a name or a
    /// definition at different things, `by_name` and `settles` may say which of these it follows.
    fn moved(
        &self,
        subset: &HashSet<String>,
        counts: &dyn Fn(&Change) -> bool,
        by_name: impl Fn(&str, &mut Vec<Candidate>) -> bool,
        settles: &Settles,
    ) -> Moved {
        let last = self.last_moved(subset, counts);
        let mut defs = Defs::new(self, &self.order(subset), counts);
        if defs.is_empty() {
            return Moved::of(last, by_name);
        }
        let (twice, last) = last.into_iter().partition(|(n, _)| defs.has(n));
        let mut out = Moved::of(last, by_name);
        defs.tell(self, &twice, &mut out, settles);
        out.defs = Arc::new(defs);
        out
    }

    /// The names that several changes of a set last moved.
    fn contested<'a>(&self, moved: &'a Moved) -> Contested<'a> {
        let mut out = Contested { names: HashMap::new(), known: HashMap::new(), defs: &moved.defs };
        let held = moved.held.iter().map(|h| (&h.name, &h.candidates[0].change));
        let also = moved.also.keys().filter(|n| !is_pair(n)).filter_map(|n| Some((n, moved.by.get(n)?)));
        for (name, holder) in held.chain(also).filter(|(n, _)| !moved.defs.has(n)) {
            out.known.entry(holder).or_insert_with(|| self.closure([holder]));
            out.names.insert(name, holder);
        }
        out
    }

    /// What `ns`, which the changes `all` give, calls the names that were there for whoever had only
    /// the changes that some heads reach, those of a branch or those that came to it, or what both
    /// reach. And the names there of what each change wrote that came, where it had another one.
    fn new_names(&self, (all, moved, ns): (&HashSet<String>, &Moved, &NsMap), mine: &[String], theirs: &[String]) -> NewNames {
        if !all.iter().any(|id| self.nodes[id].moves.iter().any(|m| matches!(m, Move::Rename { .. }))) {
            return NewNames::default();
        }
        let contested = self.contested(moved);
        let mut renames = Renames::default();
        let order = self.order(all);
        order.iter().for_each(|id| renames.add(&self.nodes[id], &contested));
        let have = self.closure(mine);
        let mut wrote: HashMap<String, IndexMap<String, Vec<String>>> = HashMap::new();
        let by_name = order.iter().map(|id| &self.nodes[id]).flat_map(|c| {
            let writes = c.moves.iter().filter(|m| m.new_hash().is_some() && !moved.defs.moves(m)).flat_map(Move::names);
            writes.map(|n| (&c.id, n, renames.now(n, &renames.known[c.id.as_str()], ns)))
        });
        for (by, was, is) in by_name.chain(moved.defs.wrote()).filter(|(by, was, is)| was != is && !have.contains(*by) && ns.contains_key(*is)) {
            let is_now = wrote.entry(by.clone()).or_default().entry(was.to_string()).or_default();
            if !is_now.iter().any(|n| n == is) {
                is_now.push(is.to_string());
            }
        }
        let names: IndexSet<&str> = renames.all.iter().map(|l| l.name).collect();
        let now = |(known, apart): (&Marks, &Marks)| {
            let by_name = names.iter().map(|n| (n.to_string(), renames.now(n, known, ns).to_string()));
            let apart = moved.defs.view(apart.clone(), &defs::nobody, None);
            let by_def = moved.defs.names().filter_map(|n| Some((n.clone(), moved.defs.becomes(&apart, n)??.to_string())));
            by_name.chain(by_def).filter(|(was, is)| was != is && ns.contains_key(is)).collect()
        };
        let [mine, theirs] = [mine, theirs].map(|heads| (renames.known_to(heads.iter()), moved.defs.known_to(heads.iter())));
        let both = (mine.0.both(&theirs.0), mine.1.both(&theirs.1));
        NewNames { mine: now((&mine.0, &mine.1)), theirs: now((&theirs.0, &theirs.1)), since: now((&both.0, &both.1)), wrote }
    }

    /// A version of a branch, with what its changes say of the names that come up twice by now. What the
    /// branch says of them is in `set`.
    fn base(&self, ns: NsMap, there: HashSet<String>, set: &BranchSet, defs: &Defs) -> Base {
        if defs.is_empty() {
            return Base { ns, there, ..Base::default() };
        }
        let undone = there.iter().any(|id| self.nodes[id].undo.is_some());
        let standing = LazyCell::new(|| Standing::new(self, &there));
        let was = defs.view(defs.known_in(&there), &|movers, last| undone && standing.settles_among(movers, last), None);
        let last = self.last_moved(&there, &|_| true).into_iter().filter(|(n, _)| defs.has(n)).collect();
        let mut says = Moved::default();
        defs.say(self, &was, &last, &mut says);
        let says = BranchSet { by: says.by, also: says.also, held: says.held, ..BranchSet::default() };
        let is = |set: &BranchSet, n: &str| {
            let held = set.held.iter().any(|h| h.name == n);
            set.movers(n).map(|of| (held, sorted(of)))
        };
        let old = |n: &str| says.movers(n).is_none_or(|of| of.iter().all(|c| self.nodes[c].legacy));
        let differs = |n: &&String| is(set, n).map_or(!old(n), |has| is(&says, n) != Some(has));
        let other = defs.names().filter(differs).cloned().collect();
        drop(standing);
        Base { ns, there, was, other }
    }

    /// What a set says of who may look inside what, given which of its changes last moved each
    /// name.
    fn lists(&self, by: &NsMap) -> Lists {
        let mut out = Lists::new();
        for (name, c) in by.iter().filter(|(n, _)| is_pair(n)) {
            let Some(c) = self.nodes.get(c) else { continue };
            for m in &c.moves {
                if let Move::Open { ty, by } | Move::Close { ty, by } = m
                    && pair(ty, by) == *name
                {
                    out.entry(ty.clone()).or_default().insert(by.clone(), matches!(m, Move::Open { .. }));
                }
            }
            if let (Some(is), Some((ty, by))) = (c.undo.as_ref().and_then(|u| u.kept.get(name)), in_pair(name)) {
                out.entry(ty.to_string()).or_default().insert(by.to_string(), is.is_some());
            }
        }
        out
    }
}

/// Which of the names, the renames or the changes of a set are marked, by number.
#[derive(Debug, Clone, Default)]
struct Marks(Vec<u64>);

impl Marks {
    /// The first `n`.
    fn first(n: usize) -> Marks {
        let mut out = Marks::default();
        (0..n).for_each(|i| _ = out.mark(i));
        out
    }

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

    /// What both mark.
    fn both(&self, other: &Marks) -> Marks {
        Marks(self.0.iter().zip(&other.0).map(|(a, b)| a & b).collect())
    }
}

/// What a set makes of a move of one of its changes.
#[derive(Debug, PartialEq, Eq)]
enum Does {
    /// What it says.
    All,
    /// It is about a name that comes up twice: what became of that is worked out apart ([`defs`]).
    Apart,
    Nothing,
}

/// The names that independent changes of a set last moved. Each follows one of them, with the
/// changes that led there: what others did to it is left out.
struct Contested<'a> {
    /// The change each follows.
    names: HashMap<&'a str, &'a String>,
    /// Those changes, each with all it depends on.
    known: HashMap<&'a String, HashSet<String>>,
    defs: &'a Defs,
}

impl Contested<'_> {
    fn does(&self, change: &str, m: &Move) -> Does {
        let follows = |n: &str| self.names.get(n).is_none_or(|holder| self.known[holder].contains(change));
        match m {
            m if self.defs.moves(m) => Does::Apart,
            m if m.names().into_iter().all(follows) => Does::All,
            _ => Does::Nothing,
        }
    }
}

/// What a change did to a name that was there: it renamed or deleted it.
struct Left<'a> {
    name: &'a str,
    /// The name it got instead, if any.
    to: Option<&'a str>,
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
                // What was deleted goes on by its name where that was taken back.
                Move::Add { name, .. } if c.undo.is_some() => {
                    let gone = self.of.get(name.as_str()).into_iter().flatten().rev().find(|i| self.all[**i].to.is_none());
                    if let Some(i) = gone {
                        self.all[*i].to = Some(name);
                    }
                    continue;
                }
                _ => continue,
            };
            if contested.does(&c.id, m) == Does::All {
                known.mark(self.all.len());
                self.of.entry(name).or_default().push(self.all.len());
                self.all.push(Left { name, to });
            }
        }
        self.known.insert(&c.id, known);
    }

    /// The ones that whoever has these changes knows of.
    fn known_to<'b>(&self, changes: impl Iterator<Item = &'b String>) -> Marks {
        let mut out = Marks::default();
        changes.filter_map(|c| self.known.get(c.as_str())).for_each(|k| out.add(k.clone()));
        out
    }

    /// What someone who knows only of `known` calls `name` is called in `ns`.
    fn now<'b>(&self, name: &'b str, known: &Marks, ns: &NsMap) -> &'b str
    where
        'a: 'b,
    {
        let (mut since, mut now) = (0, Some(name));
        while let Some(n) = now {
            let Some(left) = self.of.get(n).into_iter().flatten().copied().find(|i| *i >= since && !known.has(*i)) else {
                return if ns.contains_key(n) { n } else { name };
            };
            (since, now) = (left + 1, self.all[left].to);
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
    /// The change that added the definition, and as what: which one it is, whatever its name.
    since: (&'a str, &'a str),
}

impl<'a> Wrote<'a> {
    /// Which version of which definition it is.
    fn which(&self) -> [&'a str; 4] {
        [&self.by.id, self.name, self.since.0, self.since.1]
    }

    /// Is this what the same change wrote?
    fn same(&self, other: &Wrote) -> bool {
        self.by.id == other.by.id && self.name == other.name
    }
}

/// A namespace that changes are applied to, before the callers of what they move follow.
struct Step<'a> {
    ns: NsMap,
    applied: Vec<&'a Move>,
    /// The definitions the changes wrote, by the names that hold them.
    wrote: IndexMap<String, Wrote<'a>>,
    /// Did names of a library have to follow its pin?
    remounted: bool,
}

impl<'a> Step<'a> {
    fn new(ns: NsMap) -> Step<'a> {
        Step { ns, applied: vec![], wrote: IndexMap::new(), remounted: false }
    }

    fn apply(&mut self, by: &'a Change, m: &'a Move, does: &Does) {
        match m {
            _ if *does == Does::Nothing => return,
            _ if *does == Does::Apart => {}
            Move::Add { name, hash } | Move::Move { name, to: hash, .. } => {
                let before = self.wrote.get(name).filter(|_| matches!(m, Move::Move { .. }));
                let since = before.map_or((by.id.as_str(), name.as_str()), |w| w.since);
                self.ns.insert(name.clone(), hash.clone());
                self.wrote.insert(name.clone(), Wrote { by, name, since });
            }
            Move::Rename { from, to, hash } => {
                let here = self.ns.shift_remove(from);
                let wrote = self.wrote.shift_remove(from);
                match wrote.or(here.is_none().then_some(Wrote { by, name: to, since: (&by.id, to) })) {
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

    /// Have the names that come up twice hold what became of their definitions, and say how they differ
    /// from before. What the namespace had of them, with all that they call followed, is as its changes
    /// say in `was`, but for the `other` names.
    fn put_apart(&mut self, g: &'a Graph, defs: &Defs, was: &View, other: &HashSet<String>) -> Vec<Move> {
        let before: Vec<(&String, Option<String>)> = defs.names().map(|n| (n, self.ns.get(n).cloned())).collect();
        let as_there = before.iter().filter(|(n, _)| !other.contains(*n));
        let there: HashMap<_, &String> = as_there.filter_map(|(n, is)| Some((defs.holds(g, was, n)?.0.which(), is.as_ref()?))).collect();
        for name in defs.names() {
            let Some((wrote, hash)) = defs.holds(g, defs.all(), name) else {
                self.ns.shift_remove(name);
                continue;
            };
            if let Some(is) = there.get(&wrote.which()) {
                self.ns.insert(name.clone(), is.to_string());
            } else {
                self.ns.insert(name.clone(), hash.to_string());
                self.wrote.insert(name.clone(), wrote);
            }
        }
        let moves = before.into_iter().filter_map(|(name, was)| match (was, self.ns.get(name)) {
            (Some(from), Some(to)) => (from != *to).then(|| Move::Move { name: name.clone(), from, to: to.clone() }),
            (Some(hash), None) => Some(Move::Delete { name: name.clone(), hash }),
            (None, is) => is.map(|hash| Move::Add { name: name.clone(), hash: hash.clone() }),
        });
        moves.collect()
    }

    /// Have a name hold what `p` says, whatever the changes made of it.
    fn place(&mut self, p: &'a Placed<'a>) {
        match &p.is {
            Some((is, m)) => {
                self.ns.insert(p.name.clone(), is.code.hash.clone());
                self.wrote.insert(p.name.clone(), Wrote { by: is.code.by, name: &is.code.name, since: (&is.by.id, &is.name) });
                self.applied.push(m);
            }
            None => {
                self.ns.shift_remove(&p.name);
                self.wrote.shift_remove(&p.name);
            }
        }
    }
}

/// A version of a branch that more changes come to.
#[derive(Default)]
struct Base {
    ns: NsMap,
    /// The changes that it has.
    there: HashSet<String>,
    /// What these say of the names that come up twice by now, and the ones of which it has something
    /// else: whoever worked that out knew less, or went by the names alone.
    was: View,
    other: HashSet<String>,
}

/// What a name holds that is in conflict, while it is worked out what it should ([`both`]).
struct Placed<'a> {
    name: String,
    /// A version that a change left, maybe under another name, and that as a move.
    is: Option<(undo::Left<'a>, Move)>,
}

/// What the merge of a branch is called that brings these changes.
fn merge_of(branch: &str, cs: &[&Change]) -> String {
    let first = cs.first().map(|c| c.intent.as_str()).unwrap_or_default();
    let more = if cs.len() > 1 { format!(" and {} more", cs.len() - 1) } else { String::new() };
    format!("Merge {branch}: {first}{more}")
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
        both: vec![],
        goes_on: vec![],
        renamed: NewNames::default(),
        held: vec![],
        todos: vec![],
        holes: vec![],
        rebased_from: None,
        warnings: vec![],
        docs: vec![],
        doc_map: String::new(),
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
/// held something else, nothing that they took away has no name now, every name their definitions
/// use holds what it held for the author, no hash they touch or use has two names (so nothing
/// needs to say which one code was written with), and nothing is kept of what code calls them.
fn settled(before: &NsMap, after: &NsMap, applied: &[&Move], renamed: &Renamed, came: &Came) -> bool {
    let Renamed { names: renamed, gone } = renamed;
    if !gone.is_empty() {
        return false;
    }
    let differs = |was: &str, is: &str| before.get(was).is_some_and(|b| after.get(is).is_some_and(|a| a != b));
    let moved = |m: &&Move| m.names().iter().any(|n| differs(n, n));
    let gone = |m: &&Move| m.names().iter().any(|n| before.contains_key(*n) && !after.contains_key(*n) && !renamed.contains_key(*n));
    let mut uses = came.calls.values().flatten();
    let behind = |(h, c): (&String, &Called)| match c {
        Called::By(n) => after.get(n) != Some(h),
        Called::Each(_) => true,
    };
    if applied.iter().any(|m| moved(m) || gone(m)) || renamed.iter().any(|(was, is)| differs(was, is)) || uses.any(behind) {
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
    let names: HashSet<&str> = applied.iter().flat_map(|m| m.names()).collect();
    let said = |(of, m): (&String, &IndexMap<String, Called>)| {
        names.contains(of.as_str()) || m.iter().any(|(h, c)| touched.contains(h.as_str()) || c.names().iter().any(|n| names.contains(n.as_str())))
    };
    alone(before) && alone(after) && !before.written().iter().any(said)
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
        let body = self.store.get_body(&format!("patches/{id}")).await.map_err(store_err)?;
        let Some(body) = body else { return Err(err("missing", format!("change {} is not in the store", short_hash(id)))) };
        let v: Value = serde_json::from_str(&body).map_err(|e| err("integrity", format!("patch {} is unreadable: {e}", short_hash(id))))?;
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
        let mut one = self.get_changes(&[id.to_string()]).await?;
        Ok(one.remove(0))
    }

    /// These changes, in this order, read together.
    pub async fn get_changes(&self, ids: &[String]) -> CbResult<Vec<Change>> {
        self.changes_from(&mut HashMap::new(), ids).await
    }

    /// These changes, in this order. `raws`: what was read of the store so far, by id.
    async fn changes_from(&self, raws: &mut HashMap<String, Value>, ids: &[String]) -> CbResult<Vec<Change>> {
        self.read_raws(raws, ids.to_vec()).await?;
        let parent = |id: &String| raws[id].get("parent").and_then(Value::as_str).map(str::to_string);
        let parents: Vec<String> = ids.iter().filter(|id| !is_record(&raws[*id])).filter_map(parent).collect();
        self.read_raws(raws, parents).await?;
        ids.iter().map(|id| Self::change_from_raw(id, &raws[id], raws)).collect()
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
            let mut next = Vec::new();
            for c in self.changes_from(&mut raws, &wave).await? {
                next.extend(c.deps.iter().filter(|d| !have.contains(*d) && !g.nodes.contains_key(*d)).cloned());
                g.nodes.insert(c.id.clone(), c);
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
            return Ok(BranchSet { heads: info.heads, legacy: info.legacy, by, also: info.also, beside: info.beside, held: info.held });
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
                let [also, beside] = [info.also, info.beside].map(|of| of.into_iter().filter(|(n, _)| !later.contains_key(n)).collect());
                return Ok(BranchSet { heads: vec![head.clone()], legacy: vec![head.clone()], by, also, beside, held });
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
        mut set: BranchSet,
        cur_ns: &NsMap,
        r: &crate::Edited,
        author: &str,
        intent: &str,
        time: &str,
    ) -> CbResult<SetInfo> {
        let c = self.change_of(&set, cur_ns, r, author, intent, time).await?;
        set.add(&c);
        let BranchSet { heads, legacy, by, also, beside, held } = set;
        let by = self.put_ns(&by);
        Ok(SetInfo { change: Some(c.id), heads, legacy, by, also, beside, held, ..SetInfo::default() })
    }

    /// What an edit of `cur_ns` wrote as a change that comes after those of `set`. Its record goes
    /// out with the next `flush`.
    async fn change_of(&mut self, set: &BranchSet, cur_ns: &NsMap, r: &Edited, author: &str, intent: &str, time: &str) -> CbResult<Change> {
        // What only follows, in one cycle with something written, stays the conflict that it is.
        let held = |o: &PatchOp| matches!(o, PatchOp::Propagate { name, .. } if set.held.iter().any(|h| h.name == *name));
        let ops: Vec<PatchOp> = r.ops.iter().filter(|o| !held(o)).cloned().collect();
        let mut moves: Vec<Move> = Vec::new();
        for m in authored_moves(&ops) {
            // Renaming a conflicted name settles it on the version that is here.
            if let Move::Rename { from, hash, .. } = &m
                && set.held.iter().any(|h| h.name == *from)
            {
                moves.push(Move::Move { name: from.clone(), from: hash.clone(), to: hash.clone() });
            }
            moves.push(m);
        }
        // What a merge writes says itself which names it settles.
        if r.on.is_empty() {
            moves.splice(0..0, self.names_back(set, cur_ns, &moves).await?);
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
        if rec.undo.is_some() {
            let moved = Change::from_record(String::new(), ChangeRecord { undo: None, ..rec.clone() }).touches();
            rec.undo.iter_mut().for_each(|u| u.kept.retain(|n, _| !moved.contains_key(n)));
        }
        let touched: Vec<String> = Change::from_record(String::new(), rec.clone()).touches().into_keys().collect();
        let mut deps: Vec<String> = Vec::new();
        let written: IndexSet<&str> = rec.moves.iter().filter(|m| m.new_hash().is_some()).flat_map(Move::names).collect();
        let named = rec.written.iter().filter(|(of, _)| written.contains(of.as_str())).flat_map(|(_, m)| m.values()).flat_map(Called::names);
        for n in touched.iter().filter(|n| !is_pair(n)).chain(&used).chain(named) {
            deps.extend(set.last_moved(n));
        }
        // One of several that were to get a name goes by the one that it had. Whoever says what has the
        // name knows what was done to it by that.
        for h in set.held.iter().filter(|h| r.on.is_empty() && touched.contains(&h.name)) {
            let gave = self.renamers(set, &h.name).await?;
            for m in self.get_changes(&gave).await?.iter().flat_map(|c| &c.moves) {
                if let Move::Rename { from, to, .. } = m
                    && *to == h.name
                {
                    deps.extend(set.last_moved(from));
                }
            }
        }
        // Who may look inside a type: whoever said so before of the same definition, also by a name
        // that it had then, and the type. What a definition written here may look inside, it may
        // because someone said so.
        for (made, t) in self.opaque_types(&r.ns) {
            let listed: Vec<&str> = rec.moves.iter().filter_map(|m| m.lists(&made)).collect();
            if !listed.is_empty() {
                deps.extend(set.last_moved(&t.name));
            }
            // What a merge writes says itself what it builds on.
            for by in listed.iter().filter(|_| r.on.is_empty()) {
                deps.extend(self.renamers(set, by).await?);
            }
            let moved: Vec<String> = listed.into_iter().map(|by| pair(&made, by)).collect();
            let used = t.friends.iter().filter(|f| written.contains(f.as_str())).map(|f| pair(&made, f));
            deps.extend(moved.into_iter().chain(used).filter_map(|p| set.movers(&p)).flatten());
        }
        deps.extend(r.on.iter().cloned());
        rec.deps = sorted(deps);
        let body = serde_json::to_value(&rec).expect("change json");
        let id = hash_of(&body);
        self.put_object(format!("patches/{id}"), body.to_string());
        Ok(Change::from_record(id, rec))
    }

    /// Where `moves` settle conflicts of things that one side calls something else. A conflict is told by
    /// the name that both sides had, so what `ns` has by that takes the new name back first, unless they
    /// write it by the new one alone.
    async fn names_back(&self, set: &BranchSet, ns: &NsMap, moves: &[Move]) -> CbResult<Vec<Move>> {
        let writes = |name: &str| moves.iter().any(|m| matches!(m, Move::Add { name: n, .. } | Move::Move { name: n, .. } if n == name));
        let mut out = vec![];
        for h in set.held.iter().filter(|h| moves.iter().any(|m| m.names().contains(&h.name.as_str()))) {
            let Some((from, hash)) = self.new_name(set, h).await? else { continue };
            if !ns.contains_key(&from) && (writes(&h.name) || !writes(&from)) {
                out.push(Move::Rename { from, to: h.name.clone(), hash });
            }
        }
        Ok(out)
    }

    /// What one side calls the thing that a conflict is about, if that gave it another name, and what it
    /// is there.
    pub(crate) async fn new_name(&self, set: &BranchSet, h: &Held) -> CbResult<Option<(String, String)>> {
        let away: Vec<String> = h.candidates.iter().filter(|c| c.hash.is_none()).map(|c| c.change.clone()).collect();
        let (mut last, mut names) = (self.get_changes(&away).await?, IndexSet::from([h.name.clone()]));
        // It may have got more than one since.
        while let Some(to) = last.iter().find_map(|c| c.new_name(names.last()?)).map(str::to_string) {
            if !names.insert(to.clone()) {
                return Ok(None);
            }
            last = self.get_changes(&set.movers(&to).unwrap_or_default()).await?;
        }
        let name = names.pop().filter(|n| *n != h.name);
        Ok(name.and_then(|n| last.iter().find_map(|c| c.touches().swap_remove(&n)?.1).map(|hash| (n, hash))))
    }

    /// What a patch records of the set `target`, but for the changes it added or removed.
    fn info_of(&mut self, g: &Graph, target: &HashSet<String>, moved: Moved) -> SetInfo {
        let Moved { by, also, beside, held, .. } = moved;
        let by = self.put_ns(&by);
        SetInfo { heads: g.frontier(target), legacy: g.legacy_frontier(target), by, also, beside, held, ..SetInfo::default() }
    }

    /// Hashes a patch from before change sets refers to, named as in the namespace it left.
    async fn legacy_uses(&mut self, c: &Change) -> CbResult<IndexMap<String, String>> {
        let Some(result) = &c.result else { return Ok(IndexMap::new()) };
        let ns = self.get_ns(result).await?;
        self.uses_of(&c.moves, &[&ns]).await
    }

    /// Apply changes, in this order, to what a branch had: all their moves, then once the callers of
    /// what they moved, and their own new definitions where a name these use holds another hash here. A
    /// move on a held name is applied only for the candidate the namespace holds. `moved` is what
    /// [`Graph::analyze`] says of the whole set, but for what `placed` says.
    async fn apply_changes(&mut self, base: Base, order: &[String], g: &Graph, (moved, placed): (&Moved, &[Placed<'_>])) -> CbResult<(NsMap, Vec<Todo>)> {
        let Base { ns: before, there, was, other } = base;
        let defs = &*moved.defs;
        let contested = g.contested(moved);
        let mut renames = Renames::default();
        let renames_any = || there.iter().any(|id| g.nodes[id].moves.iter().any(|m| matches!(m, Move::Rename { .. })));
        if !placed.is_empty() || !defs.is_empty() || renames_any() {
            g.order(&there).iter().for_each(|id| renames.add(&g.nodes[id], &contested));
        }
        let known = renames.known_to(there.iter());
        // Read together what is read for each change.
        self.load_shallow(order.iter().flat_map(|id| &g.nodes[id].moves).filter_map(Move::new_hash)).await?;
        let mut step = Step::new(before.clone());
        for id in order {
            let c = &g.nodes[id];
            c.moves.iter().for_each(|m| step.apply(c, m, &contested.does(&c.id, m)));
            renames.add(c, &contested);
        }
        placed.iter().for_each(|p| step.place(p));
        let apart = step.put_apart(g, defs, &was, &other);
        step.applied.extend(&apart);
        let moves: Vec<&Move> = order.iter().flat_map(|id| &g.nodes[id].moves).chain(&apart).collect();
        self.remount_step(&before, &mut step, &moves, &moved.held).await?;
        let now = |c: &Change, n: &str| match defs.has(n) {
            true => defs.now_in(n, &c.id, &step.ns),
            false => renames.now(n, &renames.known[c.id.as_str()], &step.ns).to_string(),
        };
        let came = self.came(&step.ns, &step.wrote, &now).await?;
        let gone = renames.all.iter().map(|l| l.name).filter(|n| before.contains_key(*n));
        let names = gone.map(|n| (n.to_string(), renames.now(n, &known, &step.ns).to_string())).filter(|(was, now)| was != now).collect();
        let mut renamed = Renamed { names, gone: IndexMap::new() };
        defs.renamed(&before, &was, &step.ns, &mut renamed);
        self.follow(before, step, (renamed, came), g, moved, Some(&there)).await
    }

    /// Put the names of the libraries in order that a step moved ([`Codebase::remount`]).
    async fn remount_step(&mut self, before: &NsMap, step: &mut Step<'_>, moves: &[&Move], held: &[Held]) -> CbResult<()> {
        step.remounted = self.remount(before, &mut step.ns, moves, held).await?;
        step.wrote.retain(|n, _| step.ns.contains_key(n) && !self.is_pinned(&step.ns, n));
        Ok(())
    }

    /// Have the callers follow what changes moved: `step` is where their moves took `before`,
    /// where they `renamed` some, with code that calls things as `came` says. `moved` is what the
    /// changes that count say of the names they moved. Of several changes, code may follow only some
    /// (see [`parts`]): `there` are the ones that `before` has.
    async fn follow(
        &mut self,
        before: NsMap,
        step: Step<'_>,
        (renamed, came): (Renamed, Came),
        g: &Graph,
        moved: &Moved,
        there: Option<&HashSet<String>>,
    ) -> CbResult<(NsMap, Vec<Todo>)> {
        let Step { mut ns, applied, remounted, wrote } = step;
        let mut lists = g.lists(&moved.by);
        for m in &applied {
            if let Move::Open { ty, .. } | Move::Close { ty, .. } = m {
                lists.entry(ty.clone()).or_default();
            }
        }
        self.check_met(&before, &ns, &applied, &moved.held).await?;
        self.bring_friends(&before, &mut ns, &applied, &lists).await?;
        let quiet = !remounted && settled(&before, &ns, &applied, &renamed, &came) && !self.moves_impls(&before, &ns, &applied, &came).await?;
        if quiet && !came.calls.keys().filter_map(|n| ns.get(n)).any(|h| self.points_at_others(h)) {
            return Ok((ns, vec![]));
        }
        let mut arrived = Arrived { before: &before, renamed, came, stays: Default::default() };
        let r = match there {
            Some(there) => self.derive_in_parts(&ns, &mut arrived, &Since { g, there, wrote: &wrote }).await?,
            None => self.derive_callers(&ns, &arrived).await?,
        };
        let Edited { ns, mut todos, stranded, .. } = r;
        self.check_left(&ns, g, &moved.held, &stranded).await?;
        for s in stranded {
            if todos.iter().all(|t| t.name != s.name) {
                let same = ns.iter().find(|(_, h)| **h == s.hash).map(|(n, _)| format!(". `{n}` has the same code")).unwrap_or_default();
                let error = format!("{}{same}", uses_gone(&s.uses));
                todos.push(Todo { hash: ns[&s.name].clone(), name: s.name, error });
            }
        }
        Ok((ns, todos))
    }

    /// [`Graph::analyze`], where a library is held as one: by its alias.
    async fn analyze(&mut self, g: &Graph, set: &HashSet<String>) -> CbResult<Moved> {
        let mut moved = g.analyze(set);
        self.hold_pins_whole(g, &mut moved.held).await?;
        Ok(moved)
    }

    /// The definitions that changes wrote, with what they call the hashes they refer to: `now` says
    /// what that is by now which a change calls something.
    async fn came(&mut self, ns: &NsMap, wrote: &IndexMap<String, Wrote<'_>>, now: &(dyn Fn(&Change, &str) -> String + Sync)) -> CbResult<Came> {
        let mut out = Came::default();
        // What each change calls things.
        let mut says: HashMap<&str, HashMap<String, String>> = HashMap::new();
        for (name, w) in wrote {
            if !says.contains_key(w.by.id.as_str()) {
                says.insert(&w.by.id, self.says(w.by).await?);
            }
            self.load_shallow([&ns[name]]).await?;
            out.calls.insert(name.clone(), self.calls_of(w, (name, &ns[name]), &says[w.by.id.as_str()], now));
        }
        Ok(out)
    }

    /// The name a change's definitions are taken to call each hash by ([`names_in`]).
    async fn says(&mut self, c: &Change) -> CbResult<HashMap<String, String>> {
        let uses = if c.legacy { self.legacy_uses(c).await? } else { c.uses.clone() };
        Ok(names_in(&c.moves, &uses))
    }

    /// What the definition `h` that a change wrote, and that is called `name` by now, calls the
    /// hashes it refers to: see [`Codebase::came`], and [`Codebase::says`]. It has to be loaded.
    fn calls_of(
        &self,
        w: &Wrote,
        (name, h): (&str, &String),
        says: &HashMap<String, String>,
        now: &dyn Fn(&Change, &str) -> String,
    ) -> HashMap<String, Called> {
        let now = |n: &String| now(w.by, n);
        let (terms, types) = direct_deps(&self.def(h));
        let mut calls = HashMap::from([(h.clone(), Called::By(name.to_string()))]);
        for x in terms.into_iter().chain(types).chain(self.members_used(h)) {
            let called = match w.by.written.get(w.name).and_then(|m| m.get(&x)) {
                Some(Called::Each(ns)) => Called::Each(ns.iter().map(now).collect()),
                Some(Called::By(n)) => Called::By(now(n)),
                None => match says.get(&x) {
                    Some(n) => Called::By(now(n)),
                    None => continue,
                },
            };
            calls.insert(x, called);
        }
        calls
    }

    /// The namespace a set of changes gives, applied from nothing (tests and checks; a branch
    /// applies only what it adds to the namespace it has).
    pub async fn materialize(&mut self, heads: &[String]) -> CbResult<NsMap> {
        let g = self.explore(heads).await?;
        let all = g.closure(heads);
        let order = g.order(&all);
        let moved = self.analyze(&g, &all).await?;
        let r = self.apply_changes(Base::default(), &order, &g, (&moved, &[])).await;
        if r.is_err() {
            self.unsent.clear();
        }
        let (ns, _) = r?;
        self.flush().await?;
        Ok(ns)
    }

    /// A change by its whole id, the first digits of that (with a `#` before them or without), or
    /// the id of a patch that recorded it.
    pub async fn change_id(&self, r: &str) -> CbResult<String> {
        let digits = r.strip_prefix('#').or_else(|| (r.len() >= 4 && r.bytes().all(|b| b.is_ascii_hexdigit())).then_some(r));
        let full = match digits {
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
        let mut seen: HashSet<String> = set.heads.iter().cloned().collect();
        let mut next = set.heads;
        let mut queue: BTreeMap<(String, String), Change> = BTreeMap::new();
        let mut out = Vec::new();
        loop {
            queue.extend(self.get_changes(&next).await?.into_iter().map(|c| ((c.time.clone(), c.id.clone()), c)));
            if out.len() >= limit {
                break;
            }
            let Some((_, newest)) = queue.pop_last() else { break };
            next = newest.deps.iter().filter(|d| seen.insert(d.to_string())).cloned().collect();
            out.push(newest);
        }
        Ok(ChangeList { branch: branch.to_string(), changes: out, held: set.held, more: !queue.is_empty() })
    }

    /// The conflicts a branch holds.
    pub async fn held(&mut self, branch: &str) -> CbResult<Vec<Held>> {
        let Some((ptr, _)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
        // The newest patch has them, unless it is from before change sets.
        if let Some(head) = &ptr.head
            && let Some(info) = set_info(head, &self.raw_patch(head).await?)?
        {
            return Ok(info.held);
        }
        Ok(self.branch_set(&ptr).await?.held)
    }

    /// Merge one branch into another: add the changes `from` has and `into` lacks to `into`'s
    /// set. Nothing is replayed or rewritten; callers are derived on the result, and a name both
    /// sides moved independently is held as a conflict instead of refusing the merge.
    pub async fn merge(&mut self, from: &str, into: &str, author: &str) -> CbResult<EditResult> {
        let Some((src, _)) = self.get_branch(from).await? else { return Err(err("missing", format!("no branch named '{from}'"))) };
        let docs = self.docs_offer(from, into).await?;
        let heads = self.branch_heads(&src).await?;
        let name = from.to_string();
        let r = self.bring(into, &heads, author, &move |cs: &[&Change]| merge_of(&name, cs)).await?;
        Ok(self.bring_docs(r, [from, into], docs.as_ref()).await?.0)
    }

    /// Add the changes `heads` reach (and what they depend on) to branch `into`, and the docs that
    /// came with them: a merge of exactly what a request offered, whatever its branch `from` holds
    /// now. The branch's doc maps before and after come along. None if `into` has moved on since
    /// `seen`: then it could do something else than that.
    pub async fn merge_offered(
        &mut self,
        [from, into]: [&str; 2],
        heads: &[String],
        docs: Option<&DocsOffer>,
        (author, intent): (&str, &str),
        seen: &Preview,
    ) -> CbResult<Option<(EditResult, [String; 2])>> {
        let Some((dst, etag)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
        if dst.head != seen.head {
            return Ok(None);
        }
        let intent = intent.to_string();
        let Some(r) = self.bring_onto((into, &dst, &etag), heads, author, &move |_: &[&Change]| intent.clone()).await? else { return Ok(None) };
        self.bring_docs(r, [from, into], docs).await.map(Some)
    }

    /// The docs of a merge, whose code is where it goes.
    async fn bring_docs(&mut self, mut r: EditResult, [from, into]: [&str; 2], docs: Option<&DocsOffer>) -> CbResult<(EditResult, [String; 2])> {
        if let Some(d) = docs.filter(|_| r.noop) {
            r.renamed = self.names_since([from, into], d).await?;
        }
        let maps = self.merge_docs(docs, into, &mut r).await?;
        if let Some(d) = docs {
            // All is merged already: without the note, the next merge looks at more docs.
            self.note_merged(from, into, &d.map).await.ok();
        }
        Ok((r, maps))
    }

    /// [`Graph::new_names`] for a branch that has all changes of another one.
    pub(crate) async fn new_names(&mut self, dst: &BranchPtr, src: &BranchPtr) -> CbResult<NewNames> {
        let (mine, theirs) = (self.branch_heads(dst).await?, self.branch_heads(src).await?);
        let g = self.explore(&mine).await?;
        let all = g.closure(&mine);
        let (moved, ns) = (self.analyze(&g, &all).await?, self.get_ns(&dst.ns).await?);
        Ok(g.new_names((&all, &moved, &ns), &mine, &theirs))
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

    /// Every change a branch has.
    async fn changes_on(&mut self, branch: &BranchPtr) -> CbResult<Arc<HashSet<String>>> {
        let Some(head) = &branch.head else { return Ok(Arc::default()) };
        let key = format!("changes at {head}");
        if let Some(had) = self.known(&key) {
            return Ok(had);
        }
        let heads = self.branch_heads(branch).await?;
        let had: Arc<HashSet<String>> = Arc::new(self.explore(&heads).await?.nodes.into_keys().collect());
        self.remember(&key, had.clone(), had.iter().map(|id| 2 * id.len()).sum());
        Ok(had)
    }

    /// The changes that adding what `heads` reach to branch `into` would bring, in the order they
    /// would apply: those [`Codebase::preview`] lists, without trying the merge. Only what the
    /// branch lacks is read, but for the first question about it.
    pub async fn incoming(&mut self, into: &str, heads: &[String]) -> CbResult<Vec<Change>> {
        let Some((dst, _)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
        let key = hash_of(&json!(["incoming", heads, dst.head]));
        if let Some(changes) = self.known::<Vec<Change>>(&key) {
            return Ok(changes.to_vec());
        }
        let have = self.changes_on(&dst).await?;
        let mut g = self.explore_past(heads, &have).await?;
        let order = g.order(&g.nodes.keys().cloned().collect());
        let changes: Vec<Change> = order.iter().filter_map(|id| g.nodes.remove(id)).collect();
        self.remember(&key, Arc::new(changes.clone()), written_bytes(&changes));
        Ok(changes)
    }

    /// What adding the changes `incoming` reaches to branch `into` would do, without writing
    /// anything: the changes it would bring (in the order they would apply), the names held as
    /// conflicts on the result that a brought change takes part in, and the namespace after.
    /// Answers are kept: someone reading a review asks for the same one many times.
    pub async fn preview(&mut self, into: &str, incoming: &[String]) -> CbResult<Preview> {
        let Some((dst, _)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
        let key = hash_of(&json!(["preview", incoming, dst.ns, dst.head]));
        if let Some(p) = self.known::<Preview>(&key) {
            return Ok(Preview::clone(&p));
        }
        let p = self.preview_onto(&dst, incoming).await?;
        self.remember(&key, Arc::new(p.clone()), p.bytes());
        Ok(p)
    }

    async fn preview_onto(&mut self, dst: &BranchPtr, incoming: &[String]) -> CbResult<Preview> {
        let set = self.branch_set(dst).await?;
        let before = self.get_ns(&dst.ns).await?;
        let joined = self.join((dst, &set, &before), incoming, "").await;
        // Derived callers stay in the cache, for showing them; nothing is written.
        self.unsent.clear();
        let Some(j) = joined? else {
            let (changes, both, renamed, held, todos) = Default::default();
            return Ok(Preview { base: dst.ns.clone(), head: dst.head.clone(), changes, both, renamed, held, todos, ns: before.clone(), before });
        };
        let renamed = j.g.new_names((&j.all, &j.moved, &j.ns), &set.heads, incoming);
        let held = j.moved.held.iter().filter(|h| j.met(h)).cloned().collect();
        let changes = j.new.iter().map(|id| j.g.nodes[id].clone()).collect();
        Ok(Preview { base: dst.ns.clone(), head: dst.head.clone(), changes, both: j.both, renamed, held, todos: j.todos, ns: j.ns, before })
    }

    /// A branch with the changes that `incoming` reaches. Where one of them and another change of
    /// the set each did something to a name that goes together, `author` puts it together. None if
    /// the branch has them all. What is to be stored waits for the next `flush`, also when this
    /// fails.
    async fn join(&mut self, on: Branch<'_>, incoming: &[String], author: &str) -> CbResult<Option<Joined>> {
        let heads = &on.1.heads;
        let g = self.explore(&[heads, incoming].concat()).await?;
        let all = g.closure(heads.iter().chain(incoming));
        if all.len() == g.closure(heads).len() {
            return Ok(None);
        }
        let mut joined = self.with_all(on, g, all.clone(), vec![]).await?;
        let (made, both) = self.put_together(on, &joined, author).await?;
        if !made.is_empty() {
            // What follows those names follows what they are now.
            match self.with_all(on, joined.g.clone(), all.clone(), made).await {
                Ok(j) => joined = Joined { both, ..j },
                Err(e) if is_store_err(&e) => return Err(e),
                // All that was in the way is a conflict, and stays one.
                Err(_) => {}
            }
        }
        let Some(lists) = self.write_lists(&joined, author).await? else { return Ok(Some(joined)) };
        let Joined { g, made, both, .. } = joined;
        let made = made.iter().map(|id| g.nodes[id].clone()).chain([lists]).collect();
        Ok(Some(Joined { both, ..self.with_all(on, g, all, made).await? }))
    }

    /// A branch with all of these changes, some of which it has, and then the ones just `made`.
    async fn with_all(&mut self, on: Branch<'_>, mut g: Graph, mut all: HashSet<String>, made: Vec<Change>) -> CbResult<Joined> {
        let have = g.closure(&on.1.heads);
        let new = g.order(&all.difference(&have).cloned().collect());
        let ids: Vec<String> = made.iter().map(|c| c.id.clone()).collect();
        all.extend(ids.iter().cloned());
        g.nodes.extend(made.into_iter().map(|c| (c.id.clone(), c)));
        let moved = self.analyze(&g, &all).await?;
        let base = self.ready_for(on, &have, &g, &moved).await?;
        let (ns, todos) = self.add_changes(base, &g, &all, (&moved, &[])).await?;
        Ok(Joined { g, have, new, made: ids, all, moved, ns, todos, both: vec![], as_is: false })
    }

    /// A branch as it is.
    async fn as_is(&mut self, (_, set, ns): Branch<'_>) -> CbResult<Joined> {
        let g = self.explore(&set.heads).await?;
        let all = g.closure(&set.heads);
        let moved = self.analyze(&g, &all).await?;
        let (have, ns) = (all.clone(), ns.clone());
        Ok(Joined { g, have, new: vec![], made: vec![], all, moved, ns, todos: vec![], both: vec![], as_is: true })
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
            self.merge_docs(None, into, &mut r).await?;
        }
        Ok(r)
    }

    /// Add the changes `incoming` reaches to branch `into`'s set.
    async fn bring(&mut self, into: &str, incoming: &[String], author: &str, intent_of: &(dyn Fn(&[&Change]) -> String + Send + Sync)) -> CbResult<EditResult> {
        for _ in 0..8 {
            let Some((dst, etag)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
            if let Some(r) = self.bring_onto((into, &dst, &etag), incoming, author, intent_of).await? {
                return Ok(r);
            }
        }
        Err(err("contention", format!("branch '{into}' is too contended; try again")))
    }

    /// Add them to this version of the branch. None if it isn't the branch's newest any more.
    async fn bring_onto(
        &mut self,
        (into, dst, etag): (&str, &BranchPtr, &str),
        incoming: &[String],
        author: &str,
        intent_of: &(dyn Fn(&[&Change]) -> String + Send + Sync),
    ) -> CbResult<Option<EditResult>> {
        let set = self.branch_set(dst).await?;
        let before = self.get_ns(&dst.ns).await?;
        let joined = self.join((dst, &set, &before), incoming, author).await.inspect_err(|_| self.unsent.clear())?;
        let Some(joined) = joined else { return Ok(Some(nothing(dst))) };
        self.land((into, etag), (dst, &set, &before), incoming, joined, author, intent_of).await
    }

    /// Have a branch be what it is with the changes that came to it, those that `incoming` reaches.
    /// None if it moved meanwhile.
    async fn land(
        &mut self,
        (into, etag): (&str, &str),
        (dst, set, before): Branch<'_>,
        incoming: &[String],
        joined: Joined,
        author: &str,
        intent_of: &(dyn Fn(&[&Change]) -> String + Send + Sync),
    ) -> CbResult<Option<EditResult>> {
        let goes_on = joined.goes_on();
        let Joined { g, new, made, all, moved, ns, todos, both, .. } = joined;
        let renamed = g.new_names((&all, &moved, &ns), &set.heads, incoming);
        let written: HashSet<String> = new.iter().chain(&made).flat_map(|id| g.nodes[id].names()).chain(renamed.wrote().cloned()).collect();
        let mut ops = ns_ops(before, &ns, &written, |n| before.written().get(n) != ns.written().get(n));
        ops.extend(self.list_ops(before, &ns, &renamed.mine).await?);
        let cs: Vec<&Change> = new.iter().map(|id| &g.nodes[id]).collect();
        let info = SetInfo { added: new.iter().chain(&made).cloned().collect(), ..self.info_of(&g, &all, moved) };
        let r = self.move_branch(into, dst, etag, ns, ops, todos, author, intent_of(&cs), info).await?;
        Ok(r.map(|r| EditResult { both, goes_on, renamed, ..r }))
    }

    /// The newest version of a branch with no changes but these, and the changes it has.
    async fn newest_within(&mut self, branch: &BranchPtr, changes: &HashSet<String>, g: &Graph) -> CbResult<Option<(BranchPtr, HashSet<String>)>> {
        let mut p = branch.head.clone();
        while let Some(h) = p {
            let v = self.raw_patch(&h).await?;
            let there = g.closure(&frontier_of_patch(&h, &v)?);
            if there.is_subset(changes) {
                return Ok(Some((BranchPtr { ns: patch_of(&h, &v)?.result, head: Some(h), ..branch.clone() }, there)));
            }
            p = v.get("parent").and_then(Value::as_str).map(str::to_string);
        }
        Ok(None)
    }

    /// The version of a branch to apply more changes to: the branch as it is, but where a name follows
    /// another change now than the one it followed (`moved` is what all of them say). What that one did
    /// has to be undone, so the branch is made again from its newest version before it.
    async fn ready_for(&mut self, (branch, set, ns): Branch<'_>, have: &HashSet<String>, g: &Graph, moved: &Moved) -> CbResult<Base> {
        let there = Moved { by: set.by.clone(), also: set.also.clone(), held: set.held.clone(), defs: moved.defs.clone(), ..Moved::default() };
        let (before, after) = (g.contested(&there), g.contested(moved));
        let base = g.base(ns.clone(), have.clone(), set, &moved.defs);
        let (undone, any) = moved.defs.undone(&base.was);
        if !any && !have.iter().any(|id| g.nodes[id].moves.iter().any(|m| before.does(id, m) != after.does(id, m))) {
            return Ok(base);
        }
        let counts = |id: &str, m| before.does(id, m) != Does::Nothing && after.does(id, m) != Does::Nothing;
        let whole = |id: &&String| !undone.contains(id) && g.nodes[*id].moves.iter().all(|m| counts(id, m));
        let mut whole: HashSet<String> = have.iter().filter(whole).cloned().collect();
        while let Some((ptr, there)) = self.newest_within(branch, &whole, g).await? {
            let set = if moved.defs.is_empty() { BranchSet::default() } else { self.branch_set(&ptr).await? };
            let base = g.base(self.get_ns(&ptr.ns).await?, there, &set, &moved.defs);
            // That one may have something to undo as well.
            let (undone, any) = moved.defs.undone(&base.was);
            let left = whole.len();
            whole = base.there.iter().filter(|id| !undone.contains(id)).cloned().collect();
            if !any {
                return Ok(base);
            } else if whole.len() == left {
                break;
            }
        }
        Ok(Base::default())
    }

    /// Apply the changes `set` has and a branch, as `ready_for` gives it, lacks.
    async fn add_changes(&mut self, base: Base, g: &Graph, set: &HashSet<String>, moved: (&Moved, &[Placed<'_>])) -> CbResult<(NsMap, Vec<Todo>)> {
        let rest: HashSet<String> = set.difference(&base.there).cloned().collect();
        self.apply_changes(base, &g.order(&rest), g, moved).await
    }

    async fn has_change(&mut self, branch: &str, id: &str) -> CbResult<bool> {
        let Some((ptr, _)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
        Ok(self.changes_on(&ptr).await?.contains(id))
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
            both: vec![],
            goes_on: vec![],
            renamed: NewNames::default(),
            held: vec![],
            todos,
            holes: vec![],
            rebased_from: None,
            warnings: vec![],
            docs: vec![],
            doc_map: String::new(),
        }))
    }
}
