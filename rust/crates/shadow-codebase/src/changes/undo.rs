//! Taking changes back.
//!
//! Another change does that ([`Codebase::back_out`]): it writes the names as they are without the
//! one it takes back, and says that this one is out ([`Undo`]). So a set only grows. That a change
//! was backed out goes where any change goes, with a merge, a request or a pick, and a branch that
//! still has the old change doesn't bring it back.
//!
//! What these say decides which changes of a set are in effect ([`Standing`]), and a set's names
//! are what the changes in effect give. To take one back is to work out the names without it, as
//! if nobody had made it, and to write those that differ.
//!
//! Some changes can't stay without another. They moved the same name after it, so what it did is
//! part of what they wrote, or their code calls something that is only there because of it. Those
//! are listed, and go along if whoever asks says so. A change that comes back brings the ones it
//! was made on, and whatever moved the same names while it was out has to go for it.
//!
//! (Before there was [`Undo`], a back-out took the change out of the branch's set, which only the
//! branch's patch says: `SetInfo::removed`.)

use super::defs::{View, nobody};
use super::{BranchSet, Candidate, Change, Graph, MAX_LISTED, Marks, Move, Moved, SetInfo, Step, Wrote, nothing, ns_ops, sorted};
use crate::edit::{Edited, PatchOp};
use crate::friends::is_pair;
use crate::names::{Came, Refs, Renamed};
use crate::{Called, CbResult, Codebase, EditResult, NsMap, err, err_with, obj};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_core::ast::plain_name;
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_core::hash::utf16_cmp;
use shadow_core::short_hash;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

/// What a change says that takes others back, or puts some in effect again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Undo {
    /// The change it is about. All others go along with that one.
    pub change: String,
    /// The changes that are out from here on, in UTF-16 order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out: Vec<String>,
    /// The ones that had been out and are in effect again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub back: Vec<String>,
    /// The names that those moved and that stay as they are, with what each holds (None: there is
    /// no such name). This has the last word on them, as on the names it moves.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub kept: IndexMap<String, Option<String>>,
}

/// Which definition something is, whatever it is called: the change that added it, and as what.
pub(super) type Thing<'a> = (&'a str, &'a str);

/// A definition as a change left it.
#[derive(Clone)]
pub(super) struct Left<'a> {
    pub(super) by: &'a Change,
    pub(super) name: String,
    pub(super) hash: String,
    /// The code as the one wrote it that did, where that one only gave it a name.
    pub(super) code: Code<'a>,
}

/// The code of a definition: the change that wrote it, what that called it, and its hash there.
#[derive(Clone)]
pub(super) struct Code<'a> {
    pub(super) by: &'a Change,
    pub(super) name: String,
    pub(super) hash: String,
}

impl<'a> Left<'a> {
    /// What a change wrote.
    pub(super) fn wrote(by: &'a Change, name: String, hash: String) -> Left<'a> {
        Left { by, name: name.clone(), hash: hash.clone(), code: Code { by, name, hash } }
    }
}

/// A set of changes in the order they apply, and which of them are in effect. Each goes by its
/// place in that order here.
pub(super) struct Standing<'a> {
    g: &'a Graph,
    set: &'a HashSet<String>,
    order: Vec<&'a Change>,
    at: HashMap<&'a str, usize>,
    deps: Vec<Vec<usize>>,
    /// Of those it was asked of: the changes they depend on, all the way down, and themselves.
    known: Vec<OnceLock<Marks>>,
    /// Of a change that was ever taken back, who said so or brought it back (true), in order.
    said: HashMap<usize, Vec<(usize, bool)>>,
    /// The changes that moved each name.
    movers: HashMap<String, Vec<usize>>,
    /// The ones among them that added it, took it away or gave it to something else.
    placers: HashMap<&'a str, Vec<usize>>,
    /// The changes that let a definition look inside a type.
    let_in: HashMap<&'a str, Vec<usize>>,
    all: Marks,
    /// Those in effect. One that only takes others back is none of them.
    now: Marks,
}

impl<'a> Standing<'a> {
    pub(super) fn new(g: &'a Graph, set: &'a HashSet<String>) -> Standing<'a> {
        let order: Vec<&Change> = g.order(set).iter().map(|id| &g.nodes[id]).collect();
        let at: HashMap<&str, usize> = order.iter().enumerate().map(|(i, c)| (c.id.as_str(), i)).collect();
        let deps = order.iter().map(|c| c.deps.iter().filter_map(|d| at.get(d.as_str()).copied()).collect()).collect();
        let known = order.iter().map(|_| OnceLock::new()).collect();
        let (said, movers, placers, let_in) = Default::default();
        let (all, now) = (Marks::first(order.len()), Marks::default());
        let mut out = Standing { g, set, order, at, deps, known, said, movers, placers, let_in, all, now };
        for (i, c) in out.order.iter().enumerate() {
            c.touches().into_keys().for_each(|n| out.movers.entry(n).or_default().push(i));
            for m in &c.moves {
                match m {
                    Move::Add { .. } | Move::Rename { .. } | Move::Delete { .. } => {
                        m.names().into_iter().for_each(|n| out.placers.entry(n).or_default().push(i));
                    }
                    Move::Open { by, .. } => out.let_in.entry(by).or_default().push(i),
                    Move::Move { .. } | Move::Close { .. } => {}
                }
            }
            let says = c.undo.iter().flat_map(|u| u.back.iter().map(|c| (c, true)).chain(u.out.iter().map(|c| (c, false))));
            let mut says: BTreeMap<usize, bool> = says.filter_map(|(c, back)| Some((*out.at.get(c.as_str())?, back))).collect();
            // It has a say only in what it knows of: wherever it goes, that is there too.
            says.retain(|c, _| out.known(i).has(*c));
            says.into_iter().for_each(|(c, back)| out.said.entry(c).or_default().push((i, back)));
        }
        for i in 0..out.order.len() {
            if out.order[i].undo.is_none() && out.stands(i, &out.all) {
                out.now.mark(i);
            }
        }
        out
    }

    /// The change at `i` and all that it depends on.
    fn known(&self, i: usize) -> &Marks {
        self.known[i].get_or_init(|| {
            let (mut out, mut todo) = (Marks::default(), vec![i]);
            while let Some(i) = todo.pop() {
                if out.mark(i) {
                    todo.extend(&self.deps[i]);
                }
            }
            out
        })
    }

    /// The changes that moved `name` last, of all or of those that some sides share
    /// ([`Standing::among`]): none of them knows of another. The one made first is first.
    pub(super) fn last_to_move(&self, name: &str, shared: Option<&[Vec<&Change>]>) -> Vec<&'a Change> {
        let among = self.among(shared);
        let of = self.movers.get(name).into_iter().flatten().copied().filter(among).collect();
        let mut last: Vec<&Change> = self.last(of).into_iter().map(|i| self.order[i]).collect();
        last.sort_by_key(|c| c.order_key());
        last
    }

    /// All changes, or those that each of some sides knows of: any of the changes that it is by.
    fn among<'b>(&'b self, shared: Option<&[Vec<&Change>]>) -> impl Fn(&usize) -> bool + use<'a, 'b> {
        let known = |by: &Vec<&Change>| by.iter().map(|c| self.known(self.at[c.id.as_str()])).collect::<Vec<_>>();
        let shared = shared.map(|sides| sides.iter().map(known).collect::<Vec<_>>());
        move |i| shared.as_ref().is_none_or(|sides| sides.iter().all(|by| by.iter().any(|k| k.has(*i))))
    }

    /// Which definition change `c` leaves as `name`.
    pub(super) fn thing(&self, c: &Change, name: &str) -> Option<Thing<'a>> {
        self.origin(name, self.known(self.at[c.id.as_str()])).pop()
    }

    /// Which definition was called `name` where change `c` was made.
    pub(super) fn thing_before(&self, c: &Change, name: &str) -> Option<Thing<'a>> {
        self.origin(name, &self.before(self.at[c.id.as_str()])).pop()
    }

    /// The definition with a name of which change `c` doesn't know where it comes from, if only one change
    /// in effect ever gave it to something.
    pub(super) fn unknown_to(&self, c: &Change, name: &str) -> Option<Thing<'a>> {
        let (on, known) = (self.placers.get(name)?, self.known(self.at[c.id.as_str()]));
        let gives = |m: &Move| matches!(m, Move::Add { name: n, .. } | Move::Rename { to: n, .. } if n == name);
        let mut by = on.iter().filter(|i| self.now.has(**i) && self.order[**i].moves.iter().any(gives));
        match (by.next(), by.next()) {
            (Some(i), None) if !on.iter().any(|i| known.has(*i)) => self.origin(name, self.known(*i)).pop(),
            _ => None,
        }
    }

    /// The changes that the one at `i` depends on, all the way down.
    fn before(&self, i: usize) -> Marks {
        let mut out = Marks::default();
        self.deps[i].iter().for_each(|d| out.add(self.known(*d).clone()));
        out
    }

    /// Does change `c` know of `other`?
    pub(super) fn knows(&self, c: &Change, other: &Change) -> bool {
        self.known(self.at[c.id.as_str()]).has(self.at[other.id.as_str()])
    }

    /// The changes in effect that moved any of these names, or [pairs](crate::friends), in order.
    pub(super) fn movers_of(&self, names: impl Iterator<Item = String>) -> Vec<&'a Change> {
        let of: BTreeSet<usize> = names.filter_map(|n| self.movers.get(&n)).flatten().copied().filter(|i| self.now.has(*i)).collect();
        of.into_iter().map(|i| self.order[i]).collect()
    }

    /// Those of some changes that none of the others knows of, by their ids.
    pub(super) fn newest<'b>(&self, of: impl Iterator<Item = &'b Change>) -> Vec<String> {
        let of: BTreeSet<usize> = of.map(|c| self.at[c.id.as_str()]).collect();
        self.ids(self.last(of.into_iter().collect()))
    }

    /// The names that a definition ever had which some change calls `name`, and of others that had
    /// one of these.
    pub(super) fn names_with(&self, name: &str) -> IndexSet<String> {
        let mut out = IndexSet::from([name.to_string()]);
        let mut next = 0;
        while let Some(n) = out.get_index(next).cloned() {
            for m in self.placers.get(n.as_str()).into_iter().flatten().flat_map(|i| &self.order[*i].moves) {
                if let Move::Rename { from, to, .. } = m
                    && (*from == n || *to == n)
                {
                    out.extend([from.clone(), to.clone()]);
                }
            }
            next += 1;
        }
        out
    }

    /// What the changes that touched a definition last left, as in [`Standing::last_to_move`]:
    /// one that has all its `names` among these. None if one of them took it away.
    pub(super) fn last_of(&self, thing: Thing, names: &IndexSet<String>, shared: Option<&[Vec<&Change>]>) -> Option<Vec<Left<'a>>> {
        let movers: BTreeSet<usize> = names.iter().filter_map(|n| self.movers.get(n)).flatten().copied().filter(self.among(shared)).collect();
        let (mut last, mut out) = (vec![], vec![]);
        for i in movers.into_iter().rev() {
            if last.iter().any(|o| self.known(*o).has(i)) {
                continue;
            }
            let is = |name: &str, known: &Marks| self.origin(name, known).pop() == Some(thing);
            let touched: Vec<(String, Option<String>)> =
                self.order[i].touches().into_iter().filter(|(n, _)| names.contains(n)).map(|(n, (_, is))| (n, is)).collect();
            let mut left = touched.iter().filter_map(|(n, h)| Some((n, h.as_ref()?))).filter(|(n, _)| is(n, self.known(i)));
            match (left.next(), left.next()) {
                (Some((name, hash)), None) => {
                    let mut is = Left::wrote(self.order[i], name.clone(), hash.clone());
                    // What a change says of code that it only gave a name says what that is called on its
                    // branch, and that may be news of others.
                    let writes = |m: &Move| matches!(m, Move::Add { name: n, .. } | Move::Move { name: n, .. } if n == name);
                    if !is.by.moves.iter().any(writes) {
                        let deps = self.deps[i].iter().map(|d| self.order[*d]).collect();
                        let before = self.last_of(thing, names, Some(&[deps]));
                        if let Some([was]) = before.as_deref() {
                            is.code = was.code.clone();
                        }
                    }
                    out.push(is);
                }
                (Some(_), Some(_)) => return None,
                (None, _) => {
                    let before = self.before(i);
                    if touched.iter().any(|(n, _)| is(n, &before)) {
                        return None;
                    }
                    // It touched another one that had this name.
                    continue;
                }
            }
            last.push(i);
        }
        out.sort_by_key(|l| l.by.order_key());
        Some(out)
    }

    /// The changes that moved any of these names and that one of `some` knows of, itself among them,
    /// but none of the `others`. The last one is first.
    pub(super) fn only_of(&self, names: &IndexSet<&str>, some: &[&Change], others: &[&Change]) -> Vec<&'a Change> {
        let know = |of: &[&Change], i: usize| of.iter().any(|c| self.known(self.at[c.id.as_str()]).has(i));
        let movers: BTreeSet<usize> = names.iter().filter_map(|n| self.movers.get(*n)).flatten().copied().collect();
        movers.into_iter().rev().filter(|i| know(some, *i) && !know(others, *i)).map(|i| self.order[i]).collect()
    }

    /// Those of some changes that none of the others knows of.
    fn last(&self, of: Vec<usize>) -> Vec<usize> {
        let mut out: Vec<usize> = vec![];
        for i in of.into_iter().rev() {
            if !out.iter().any(|o| self.known(*o).has(i)) {
                out.push(i);
            }
        }
        out
    }

    /// The last words on change `c`, for whoever knows only of the changes `known`.
    fn words(&self, c: usize, known: &Marks) -> Vec<(usize, bool)> {
        let said: IndexMap<usize, bool> = self.said.get(&c).into_iter().flatten().filter(|(by, _)| known.has(*by)).copied().collect();
        self.last(said.keys().copied().collect()).into_iter().map(|by| (by, said[&by])).collect()
    }

    /// Is change `c` in effect, for whoever knows only of the changes `known`? It is what the last
    /// word on it says. Where two sides say different things, one of them says what both knew
    /// already, and the other one counts, as in any merge.
    fn stands(&self, c: usize, known: &Marks) -> bool {
        let (mut last, mut other) = (self.words(c, known), false);
        while let Some((first, back)) = last.first().copied() {
            if last.iter().all(|(_, b)| *b == back) {
                return back != other;
            }
            let both = last.iter().fold(self.known(first).clone(), |both, (by, _)| both.both(self.known(*by)));
            (last, other) = (self.words(c, &both), !other);
        }
        !other
    }

    /// Those of some changes that are in effect, for whoever knows only of `known`.
    fn in_effect(&self, of: &[usize], known: &Marks) -> Vec<usize> {
        of.iter().copied().filter(|c| known.has(*c) && self.order[*c].undo.is_none() && self.stands(*c, known)).collect()
    }

    /// Does one of the changes that last moved `name`, none of which knows of another, have the
    /// version of it that counts? That one was made on all that is in effect there, and on nothing
    /// that isn't: the others only took back what it never had, or are out themselves. It is put
    /// first. If there is none, those that are out are left out.
    pub(super) fn settles(&self, name: &str, last: &mut Vec<Candidate>) -> bool {
        self.settles_of(self.movers.get(name).map(Vec::as_slice).unwrap_or_default(), last)
    }

    /// The same of something that these changes moved.
    pub(super) fn settles_among(&self, movers: &[&str], last: &mut Vec<Candidate>) -> bool {
        self.settles_of(&movers.iter().map(|c| self.at[c]).collect::<Vec<_>>(), last)
    }

    fn settles_of(&self, movers: &[usize], last: &mut Vec<Candidate>) -> bool {
        let now = self.in_effect(movers, &self.all);
        last.sort_by_cached_key(|c| self.in_effect(movers, self.known(self.at[c.change.as_str()])) != now);
        if self.in_effect(movers, self.known(self.at[last[0].change.as_str()])) == now {
            return true;
        }
        let there = |c: &Candidate| Some(self.at[c.change.as_str()]).is_some_and(|i| self.order[i].undo.is_some() || self.now.has(i));
        if last.iter().any(there) {
            last.retain(there);
        }
        last.iter().all(|c| c.hash == last[0].hash)
    }

    /// The names that some of these changes give, as if there were no others.
    fn gives(&self, some: impl Fn(usize) -> bool) -> Given<'a> {
        let moved = self.g.moved(self.set, &|c| some(self.at[c.id.as_str()]), |_, _| false, &nobody);
        let contested = self.g.contested(&moved);
        let mut names = Step::new(NsMap::new());
        for c in self.order.iter().enumerate().filter(|(i, _)| some(*i)).map(|(_, c)| *c) {
            c.moves.iter().for_each(|m| names.apply(c, m, &contested.does(&c.id, m)));
        }
        names.put_apart(self.g, &moved.defs, &View::default(), &HashSet::new());
        Given { names, moved }
    }

    /// The names that code of `ns` was left with for what was gone, and that the names `is` have
    /// again: each with what that is called there. `renamed`: names of `ns` that are others there.
    fn there_again(&self, ns: &NsMap, renamed: &IndexMap<String, String>, is: &Step<'a>) -> IndexMap<String, String> {
        let named: HashMap<_, &String> = is.wrote.iter().map(|(n, w)| (w.since, n)).collect();
        let mut out = IndexMap::new();
        for (of, kept) in ns.written() {
            let Some(w) = is.wrote.get(renamed.get(of).unwrap_or(of)) else { continue };
            let known = self.known(self.at[w.by.id.as_str()]);
            for name in kept.values().flat_map(Called::names).filter(|n| !ns.contains_key(*n)) {
                if let Some(now) = self.origin(plain_name(name), known).iter().find_map(|o| named.get(o)) {
                    out.insert(name.to_string(), now.to_string());
                }
            }
        }
        out
    }

    /// Which definition whoever knows only of the changes `known` calls `name`: the change that
    /// added it, and as what. Before that, the last first, whoever gave it another name, as that
    /// may have made a copy.
    fn origin<'b>(&self, name: &'b str, known: &Marks) -> Vec<Thing<'a>>
    where
        'a: 'b,
    {
        let (mut name, mut within, mut before, mut out) = (name, known, usize::MAX, vec![]);
        loop {
            let on = self.placers.get(name).into_iter().flatten().copied();
            let on = on.filter(|c| *c != before && within.has(*c) && self.order[*c].undo.is_none() && self.stands(*c, known));
            // A name that one gave to something is for that, though another took it from what had it before.
            let gives = |m: &Move| matches!(m, Move::Add { name: n, .. } | Move::Rename { to: n, .. } if n == name);
            let first = |c: &usize| (!self.order[*c].moves.iter().any(gives), self.order[*c].order_key());
            let Some(i) = self.last(on.collect()).into_iter().min_by_key(first) else { return out };
            let c = self.order[i];
            for m in c.moves.iter().rev() {
                match m {
                    Move::Add { name: n, .. } if n == name => {
                        out.push((c.id.as_str(), n.as_str()));
                        return out;
                    }
                    Move::Rename { from, to, .. } if to == name => {
                        out.push((c.id.as_str(), to.as_str()));
                        name = from;
                    }
                    Move::Rename { from: n, .. } | Move::Delete { name: n, .. } if n == name => return vec![],
                    _ => {}
                }
            }
            (within, before) = (self.known(i), i);
        }
    }

    /// The names that changes moved, and the ones whose code they had to write again for whom they
    /// let look inside a type.
    fn names_of(&self, i: usize) -> impl Iterator<Item = String> + use<'a> {
        let let_in = |m: &Move| if let Move::Open { by, .. } = m { Some(by.clone()) } else { None };
        self.order[i].touches().into_keys().chain(self.order[i].moves.iter().filter_map(let_in))
    }

    /// The changes in effect that know of change `i` and moved something that it had moved. What a
    /// patch from before change sets relies on isn't kept, so that is taken to be all before it.
    fn over(&self, i: usize) -> Vec<usize> {
        let mut out: BTreeSet<usize> = self.names_of(i).filter_map(|n| self.movers.get(&n)).flatten().copied().collect();
        let old = |c: usize| self.order[c].legacy || self.order[i].legacy && self.deps[c].contains(&i);
        out.extend((i + 1..self.order.len()).filter(|c| old(*c)));
        out.into_iter().filter(|c| *c != i && self.now.has(*c) && self.known(*c).has(i)).collect()
    }

    /// The changes that change `i` knows of and that had moved something it moved.
    fn under(&self, i: usize) -> Vec<usize> {
        let c = self.order[i];
        let names: Vec<String> = c.touches().into_keys().collect();
        let let_in = names.iter().filter_map(|n| self.let_in.get(n.as_str())).flatten();
        let mut out: BTreeSet<usize> = names.iter().filter_map(|n| self.movers.get(n)).flatten().chain(let_in).copied().collect();
        out.extend(self.deps[i].iter().filter(|d| self.order[**d].legacy));
        if c.legacy {
            out.extend(0..i);
        }
        out.into_iter().filter(|d| *d != i && self.known(i).has(*d) && self.order[*d].undo.is_none()).collect()
    }

    /// Add to a turn what goes along, as far as the changes themselves tell.
    fn close(&self, t: &mut Turn) -> CbResult<()> {
        loop {
            let size = t.len();
            for i in t.out.clone() {
                // What was made on it can't stay without it.
                t.out.extend(self.over(i).into_iter().filter(|c| self.stands(i, self.known(*c))));
            }
            for i in t.back.clone() {
                // Nor can what was made without it stay when it comes back, or that be there which
                // it was made without.
                t.out.extend(self.over(i).into_iter().filter(|c| !self.stands(i, self.known(*c))));
                for c in self.under(i) {
                    match (self.stands(c, self.known(i)), self.now.has(c)) {
                        (true, false) => _ = t.back.insert(c),
                        (false, true) => _ = t.out.insert(c),
                        (true, true) if t.out.contains(&c) => {
                            let [i, c] = [i, c].map(|i| self.order[i]);
                            let what = format!("{} {} is on top of {} {}", short_hash(&i.id), i.intent, short_hash(&c.id), c.intent);
                            return Err(err("conflict", format!("{what}: one can't come back while the other goes")));
                        }
                        _ => {}
                    }
                }
            }
            if t.len() == size {
                return Ok(());
            }
        }
    }

    /// What it takes for change `id` to be in effect (`keep`), or no more, and the change that is
    /// about. For one that took others back that is what it said, or the opposite of it as far as
    /// it still counts.
    fn asked(&self, id: &str, keep: bool) -> (usize, Turn) {
        let (i, mut t) = (self.at[id], Turn::default());
        let Some(u) = &self.order[i].undo else {
            if self.now.has(i) != keep {
                t.add(i, keep);
            }
            return (i, t);
        };
        let said = u.out.iter().map(|c| (c, false)).chain(u.back.iter().map(|c| (c, true)));
        for (c, back) in said.filter_map(|(c, back)| Some((*self.at.get(c.as_str())?, back == keep))) {
            let counts = keep || self.words(c, &self.all).iter().any(|(by, _)| *by == i);
            if counts && self.now.has(c) != back && self.order[c].undo.is_none() {
                t.add(c, back);
            }
        }
        let about = self.at.get(u.change.as_str()).copied().unwrap_or(i);
        let first = || t.out.union(&t.back).next().copied().unwrap_or(about);
        (if t.has(about) { about } else { first() }, t)
    }

    /// What a turn is called for whoever reads the branch's changes.
    fn title(&self, about: usize, t: &Turn) -> String {
        let what = &self.order[about].intent;
        let s = |n: usize| if n == 1 { "" } else { "s" };
        if t.back.contains(&about) {
            let more = if t.back.len() > 1 { format!(" and {} more", t.back.len() - 1) } else { String::new() };
            let instead = if t.out.is_empty() { String::new() } else { format!(" instead of {} other{}", t.out.len(), s(t.out.len())) };
            return format!("Bring back \"{what}\"{more}{instead}");
        }
        let with = match t.out.len() - 1 {
            0 => String::new(),
            1 => " and 1 that needs it".to_string(),
            n => format!(" and {n} that need it"),
        };
        let back = if t.back.is_empty() { String::new() } else { format!(" and bring back {} other{}", t.back.len(), s(t.back.len())) };
        format!("Back out \"{what}\"{with}{back}")
    }

    /// The change that `name` is gone since, whatever it was called last.
    fn taken_by(&self, name: &str) -> Option<&'a Change> {
        let last = self.g.last_moved(self.set, &|_| true);
        let (mut name, mut seen) = (name.to_string(), HashSet::new());
        loop {
            let c = last.get(&name)?.first().filter(|c| c.hash.is_none())?;
            let c = self.order[self.at[c.change.as_str()]];
            let to = c.moves.iter().find_map(|m| if let Move::Rename { from, to, .. } = m { (*from == name).then_some(to) } else { None });
            match to {
                Some(to) if seen.insert(name) => name = to.clone(),
                _ => return Some(c),
            }
        }
    }

    fn ids(&self, of: impl IntoIterator<Item = usize>) -> Vec<String> {
        sorted(of.into_iter().map(|i| self.order[i].id.clone()).collect())
    }
}

/// Changes that a branch is to lose, and ones that it is to have in effect again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Turn {
    out: BTreeSet<usize>,
    back: BTreeSet<usize>,
}

impl Turn {
    fn add(&mut self, c: usize, back: bool) {
        if back { &mut self.back } else { &mut self.out }.insert(c);
    }

    fn has(&self, c: usize) -> bool {
        self.out.contains(&c) || self.back.contains(&c)
    }

    fn len(&self) -> usize {
        self.out.len() + self.back.len()
    }

    fn all(&self) -> impl Iterator<Item = usize> {
        self.out.iter().chain(&self.back).copied()
    }
}

/// The names that some changes give: the definitions as those that wrote them last left them.
struct Given<'a> {
    names: Step<'a>,
    moved: Moved,
}

/// How a branch gets from the names that some changes give to those that others give.
struct Way<'a> {
    /// New names for definitions that stay. These come first: what calls them goes on doing so.
    renames: Vec<Move>,
    renamed: Vec<(String, String)>,
    /// Then the names whose definitions go, or that hold what another change wrote.
    moves: Vec<Move>,
    /// The names after that.
    names: Step<'a>,
}

impl<'a> Way<'a> {
    /// The way of a branch with the names `ns`. What `unsure` holds may not be what `was` gives.
    fn new(ns: &NsMap, was: &Step<'a>, is: &Step<'a>, unsure: &HashSet<&String>) -> CbResult<Way<'a>> {
        let named: HashMap<_, &String> = was.wrote.iter().map(|(n, w)| (w.since, n)).collect();
        let mut out = Way { renames: vec![], renamed: vec![], moves: vec![], names: Step::new(ns.clone()) };
        let moved = is.wrote.iter().filter_map(|(to, w)| Some((*named.get(&w.since)?, to)));
        let mut renamed: IndexMap<&String, &String> = moved.filter(|(from, to)| from != to && ns.contains_key(*from)).collect();
        while !renamed.is_empty() {
            let free = renamed.values().position(|to| !renamed.contains_key(to));
            let Some((from, to)) = free.and_then(|i| renamed.shift_remove_index(i)) else {
                let names: Vec<String> = renamed.keys().map(|n| format!("`{n}`")).collect();
                return Err(err("conflict", format!("{} traded names in what is to be backed out: rename them by hand", names.join(" and "))));
            };
            if let Some(hash) = out.names.ns.shift_remove(to) {
                out.renames.push(Move::Delete { name: to.clone(), hash });
            }
            let hash = out.names.ns.shift_remove(from).expect("a name that is there");
            out.names.ns.insert(to.clone(), hash.clone());
            out.renames.push(Move::Rename { from: from.clone(), to: to.clone(), hash });
            out.renamed.push((from.clone(), to.clone()));
        }
        for (name, w) in &is.wrote {
            let before = named.get(&w.since).map(|n| &was.wrote[*n]);
            if before.is_some_and(|b| b.same(w)) && !unsure.contains(name) {
                continue;
            }
            let (name, to) = (name.clone(), is.ns[name].clone());
            out.names.wrote.insert(name.clone(), *w);
            out.moves.push(match out.names.ns.insert(name.clone(), to.clone()) {
                Some(from) => Move::Move { name, from, to },
                None => Move::Add { name, hash: to },
            });
        }
        for name in was.wrote.keys().chain(unsure.iter().copied()).filter(|n| !is.wrote.contains_key(*n)) {
            if let Some(hash) = out.names.ns.shift_remove(name) {
                out.moves.push(Move::Delete { name: name.clone(), hash });
            }
        }
        Ok(out)
    }
}

impl Codebase {
    /// Take back what a change did to a branch: its names are what they are without the change,
    /// and what calls them follows. A change of its own does that, so it goes wherever the
    /// branch's changes go, and backing that one out puts the first one in effect again. Changes
    /// that build on it are backed out too when `with_dependents`; otherwise they are listed and
    /// nothing changes.
    pub async fn back_out(&mut self, change: &str, branch: &str, with_dependents: bool, author: &str) -> CbResult<EditResult> {
        let id = self.change_id(change).await?;
        if !self.has_change(branch, &id).await? {
            return Err(err("missing", format!("change {} is not on '{branch}'", short_hash(&id))));
        }
        self.turn(&id, branch, false, with_dependents, author).await
    }

    /// Have change `id`, which a branch has, in effect there (`keep`), or no more.
    pub(super) async fn turn(&mut self, id: &str, branch: &str, keep: bool, with_dependents: bool, author: &str) -> CbResult<EditResult> {
        for _ in 0..8 {
            let Some((dst, etag)) = self.get_branch(branch).await? else { return Err(err("missing", format!("no branch named '{branch}'"))) };
            let set = self.branch_set(&dst).await?;
            let g = self.explore(&set.heads).await?;
            let all = g.closure(&set.heads);
            let s = Standing::new(&g, &all);
            let (about, asked) = s.asked(id, keep);
            if asked == Turn::default() {
                if keep {
                    return Ok(nothing(&dst));
                }
                let (c, is) = (s.order[about], if s.now.has(about) { "on" } else { "backed out of" });
                return Err(err("usage", format!("{} is {is} '{branch}' already: {}", short_hash(&c.id), c.intent)));
            }
            let ns = self.get_ns(&dst.ns).await?;
            let mut t = asked.clone();
            let way = self.way(&s, &ns, &set, &mut t, branch).await;
            let along: Vec<&Change> = t.out.difference(&asked.out).map(|i| s.order[*i]).collect();
            let made = match way {
                _ if !along.is_empty() && !with_dependents => Err(in_the_way(&along, s.order[about], t.back.contains(&about), keep, branch)),
                Ok(way) => self.go(&s, ns, set, &t, about, way, author).await,
                Err(e) => Err(e),
            };
            let (r, title, info) = made.inspect_err(|_| self.unsent.clear())?;
            if let Some(mut r) = self.move_branch(branch, &dst, &etag, r.ns, r.ops, r.todos, author, title, info).await? {
                self.merge_docs(None, branch, &mut r).await?;
                return Ok(r);
            }
        }
        Err(err("contention", format!("branch '{branch}' is too contended; try again")))
    }

    /// How a branch with the names `ns` makes a turn. What has to go along with it is added.
    async fn way<'g>(&mut self, s: &Standing<'g>, ns: &NsMap, set: &BranchSet, t: &mut Turn, branch: &str) -> CbResult<(Way<'g>, Came, Given<'g>)> {
        let was = s.gives(|i| s.now.has(i));
        let mut callers = None;
        let mut added: HashMap<&str, Vec<&str>> = HashMap::new();
        for (n, w) in was.names.wrote.iter().filter(|(n, _)| ns.contains_key(*n)) {
            added.entry(w.since.0).or_default().push(n);
        }
        loop {
            s.close(t)?;
            let size = t.len();
            let mut is = s.gives(|i| s.now.has(i) && !t.out.contains(&i) || t.back.contains(&i));
            self.hold_pins_whole(s.g, &mut is.moved.held).await?;
            let touched: HashSet<String> = t.all().flat_map(|i| s.order[i].touches().into_keys()).collect();
            let mut refused = None;
            if let Some(h) = is.moved.held.iter().find(|h| touched.contains(&h.name)) {
                let how = if t.back.is_empty() { "without what is to be backed out" } else { "with what is to come back" };
                let settle = self.held_library(h).await?.unwrap_or_else(|| format!("write `{}` as it should be instead", h.name));
                refused = Some(err_with(
                    "conflict",
                    format!("{how}, `{}` is changed two ways again", h.name),
                    obj(&[("name", json!(h.name))]),
                    DiagParts::default().help(vec![Help::msg(settle)]),
                ));
            }
            let unsure = contested(set).filter(|n| touched.contains(*n)).collect();
            let mut way = Way::new(ns, &was.names, &is.names, &unsure)?;
            let moves: Vec<&Move> = t.all().flat_map(|i| &s.order[i].moves).chain(&way.moves).collect();
            if let Err(e) = self.remount_step(ns, &mut way.names, &moves, &is.moved.held).await {
                refused.get_or_insert(e);
            }

            // Code that stays as it is can't call what goes, and what its change added goes with it.
            let there: HashMap<_, &Wrote> = is.names.wrote.values().map(|w| (w.since, w)).collect();
            let goes = |n: &&str| !there.contains_key(&was.names.wrote[*n].since);
            let mut gone: Vec<&str> = added.values().flatten().copied().filter(goes).collect();
            if callers.is_none() && !gone.is_empty() {
                callers = Some(self.who_calls(ns).await?);
            }
            while let Some(n) = gone.pop() {
                for user in callers.iter().filter_map(|c| c.get(n)).flatten() {
                    let stays = |w: &&Wrote| there.get(&w.since).is_some_and(|now| now.same(w));
                    let Some(w) = was.names.wrote.get(*user).filter(stays) else { continue };
                    let by = w.by.id.as_str();
                    if t.out.insert(s.at[by]) {
                        gone.extend(added.get(by).into_iter().flatten());
                    }
                }
            }

            // Code that is there again calls things as whoever wrote it did, by the names that
            // those have now.
            let named: HashMap<_, &String> = is.names.wrote.iter().map(|(n, w)| (w.since, n)).collect();
            let now = |c: &Change, n: &str| {
                let of = s.origin(n, s.known(s.at[c.id.as_str()]));
                let now = of.iter().find_map(|o| named.get(o)).map(|n| n.to_string());
                now.unwrap_or_else(|| is.moved.defs.now_in(n, &c.id, &way.names.ns))
            };
            let came = self.came(&way.names.ns, &way.names.wrote, &now).await?;
            for (of, name) in came.lost(&way.names.ns) {
                let name = plain_name(name);
                let by = s.at[way.names.wrote[of].by.id.as_str()];
                let from = s.origin(name, s.known(by)).last().map(|o| s.at[o.0]);
                match from {
                    // What comes back brings what it needs, and what stays goes with that.
                    Some(from) if t.back.contains(&by) && !s.now.has(from) && !t.back.contains(&from) => _ = t.back.insert(from),
                    Some(from) if !t.back.contains(&by) && t.out.contains(&from) => _ = t.out.insert(by),
                    _ => {
                        let gone = s.taken_by(name);
                        let since = gone.map(|c| format!(" since {} {}", short_hash(&c.id), c.intent)).unwrap_or_default();
                        let help = gone.map(|c| Help::msg(format!("back that out first: `shadow back-out {} --on {branch}`", short_hash(&c.id))));
                        refused.get_or_insert(err_with(
                            "conflict",
                            format!("`{of}` would call `{name}` again, which is gone{since}"),
                            obj(&[("name", json!(of)), ("uses", json!(name))]),
                            DiagParts::default().help(help.into_iter().collect()),
                        ));
                    }
                }
            }
            if t.len() == size {
                return refused.map_or(Ok((way, came, is)), Err);
            }
        }
    }

    /// Whose code calls each name of `ns`, but for the code of libraries.
    async fn who_calls<'n>(&mut self, ns: &'n NsMap) -> CbResult<HashMap<&'n str, Vec<&'n str>>> {
        self.load_for_checks(ns).await?;
        self.load_members(ns, &ns.values().map(String::as_str).collect()).await?;
        let naming = self.naming(ns);
        let mut out: HashMap<&str, Vec<&str>> = HashMap::new();
        for (user, h) in ns.iter().filter(|(n, _)| !naming.is_library(n)) {
            let deps = self.info(h).map(|i| i.deps.clone()).unwrap_or_default();
            let mut called: HashSet<&str> = HashSet::new();
            for x in deps.into_iter().chain(self.members_used(h)) {
                called.extend(naming.called(user, &x).into_iter().flatten().filter(|n| ns.get(*n) == Some(&x)));
            }
            called.into_iter().for_each(|n| out.entry(n).or_default().push(user));
        }
        Ok(out)
    }

    /// Make a turn the `way` it was worked out: the names after it, what it is called, and the set
    /// with the change that says so.
    #[allow(clippy::too_many_arguments)]
    async fn go<'g>(
        &mut self,
        s: &Standing<'g>,
        ns: NsMap,
        set: BranchSet,
        t: &Turn,
        about: usize,
        (way, came, given): (Way<'g>, Came, Given<'g>),
        author: &str,
    ) -> CbResult<(Edited, String, SetInfo)> {
        // Who may look inside a type is what the changes in effect say of it.
        let lists = t.all().flat_map(|i| &s.order[i].moves).filter(|m| matches!(m, Move::Open { .. } | Move::Close { .. }));
        let step = Step { applied: way.renames.iter().chain(&way.moves).chain(lists).collect(), ..way.names };
        let mut renamed: Renamed = way.renamed.iter().cloned().collect::<IndexMap<_, _>>().into();
        renamed.gone = s.there_again(&ns, &renamed.names, &given.names);
        let (after, todos) = self.follow(ns.clone(), step, (renamed.clone(), came), s.g, &given.moved, None).await?;

        let mut ops: Vec<PatchOp> = vec![];
        let mut before = ns.clone();
        let written = way.moves.iter().flat_map(Move::names).map(str::to_string).collect();
        for m in way.renames {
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
        let (was, is) = (Refs::new(self.naming(&ns), renamed, Came::default()), self.naming(&after));
        ops.extend(ns_ops(&before, &after, &written, |n| self.reworded(&was, &is, n)));
        // A name that independent changes left at different things is written as it is.
        let said: HashSet<String> = ops.iter().flat_map(|o| o.names()).map(str::to_string).collect();
        let touched: HashSet<String> = t.all().flat_map(|i| s.order[i].touches().into_keys()).collect();
        for name in contested(&set).filter(|n| touched.contains(*n) && !said.contains(*n)) {
            let left: Vec<Option<String>> = set.last_moved(name).iter().map(|c| s.g.nodes[c].touches().swap_remove(name).and_then(|e| e.1)).collect();
            let Some(other) = left.iter().find(|h| **h != left[0]).and_then(|h| h.as_ref().or(left[0].as_ref())) else { continue };
            let (name, hash) = (name.clone(), other.clone());
            ops.push(match after.get(&name).cloned() {
                Some(h) => PatchOp::Replace { name, from: h.clone(), to: h },
                None => PatchOp::Delete { name, hash },
            });
        }
        if ns.friends != after.friends {
            let (was, is) = (self.load_opaque_types(&ns).await?, self.load_opaque_types(&after).await?);
            ops.extend(self.friend_ops(&was, &is, &way.renamed));
        }

        // Wherever this goes, all that it speaks of is there, and whoever did so before it.
        let words = t.all().flat_map(|c| s.words(c, &s.all)).map(|(by, _)| by);
        let on: BTreeSet<usize> = t.all().chain(words).collect();
        let on = s.ids(s.last(on.into_iter().collect()));
        let open = |n: &String| given.moved.by.get(n).and_then(|c| s.g.nodes[c].touches().swap_remove(n)?.1);
        let holds = |n: &String| if is_pair(n) { open(n) } else { after.get(n).cloned() };
        let mut kept: IndexMap<String, Option<String>> = touched.iter().map(|n| (n.clone(), holds(n))).collect();
        kept.sort_by(|a, _, b, _| utf16_cmp(a, b));
        let undo = Undo { change: s.order[about].id.clone(), out: s.ids(t.out.iter().copied()), back: s.ids(t.back.iter().copied()), kept };
        let (title, time) = (s.title(about, t), (self.clock)());
        let r = Edited { ns: after, ops, todos, undo: Some(undo), on, ..Edited::default() };
        let info = self.record_change(set, &ns, &r, author, &title, &time).await?;
        Ok((r, title, info))
    }
}

/// The names that several changes of a set last moved.
fn contested(set: &BranchSet) -> impl Iterator<Item = &String> {
    set.held.iter().map(|h| &h.name).chain(set.also.keys().filter(|n| !is_pair(n)))
}

/// These changes would have to go, too, for `c` to go or to come `back`.
fn in_the_way(these: &[&Change], c: &Change, back: bool, picked: bool, branch: &str) -> Box<ShadowError> {
    let (n, short) = (these.len(), short_hash(&c.id));
    let mut lines: Vec<String> = these.iter().take(MAX_LISTED).map(|c| format!("{} {}", short_hash(&c.id), c.intent)).collect();
    if n > MAX_LISTED {
        lines.push(format!("and {} more", n - MAX_LISTED));
    }
    let detail: Vec<Value> = these.iter().map(|c| json!({ "change": c.id, "intent": c.intent })).collect();
    let (s, are, build) = if n == 1 { ("", "is", "builds") } else { ("s", "are", "build") };
    let (what, how) = if back { ("bring back", format!("{are} in the way")) } else { ("back out", format!("{build} on it")) };
    let help = if picked {
        let first = short_hash(&these[0].id);
        format!("back that out first: `shadow back-out {first} --on {branch}{}`", if n == 1 { "" } else { " --with-dependents" })
    } else {
        "back them out too with `--with-dependents`".into()
    };
    err_with(
        "dependents",
        format!("cannot {what} {short}: {n} change{s} on '{branch}' {how}: {}", lines.join("; ")),
        obj(&[("dependents", Value::Array(detail))]),
        DiagParts::default().help(vec![Help::msg(help)]),
    )
}
