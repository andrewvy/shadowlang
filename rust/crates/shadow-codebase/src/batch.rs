//! Checking an edit's definitions together: the ones it writes, and the callers that move to them.
//!
//! A definition is checked against what the ones it calls have become: their new types, which of
//! their parameters they log or publish (only their own check finds that out), and the old
//! version where a caller could not move. So callees go first, functions that call each other are
//! taken together, and whatever was checked against something that changed after that is checked
//! again. The order of a file, or how code is split into edits, makes no difference.

mod blame;

use crate::behind::{Followed, Versions};
use crate::edit::{EditRequest, Hole, tarjan};
use crate::env::{Done, Env, EnvBase, ImplsFor, Pend, Pending, PendingTables, impl_key};
use crate::names::Refs;
use crate::{Codebase, NsMap};
pub(crate) use blame::follows_first;
use blame::{Cause, listed};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};
use shadow_core::ast::{Expr, ExprKind, TermDef, TermLabels, Type};
use shadow_core::error::{Help, ShadowError, Span};
use shadow_lang::core::{DerivedDict, children, walk_expr};
use shadow_lang::flows::{facts_of, worth_storing};
use shadow_lang::lint::{Finding, LintEnv, lint_endless, lint_term};
use shadow_lang::typecheck::{CheckResult, TResult, TypeEnv, check_goes_on, check_term, tick};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Of how many definitions that refer to each other each is checked with the old version of every
/// other one, to see which of them doesn't fit.
const FEW: usize = 8;

/// What a batch is checked against.
pub(crate) struct Around<'a, 'r> {
    cb: &'a Codebase,
    /// The namespace, with the edit's types and before its terms: what a name stands for that is
    /// not in the batch, such as a dependent that keeps its old version.
    ns: &'a NsMap,
    /// What the code called things before the edit.
    refs: &'a Refs<'r>,
    base: &'a EnvBase,
    /// The terms the edit writes, and the tables with rules. The others in the batch are their
    /// dependents.
    edited: &'a IndexSet<String>,
    /// The dependents that can't follow a name to what it holds now, and why.
    apart: &'a HashMap<String, String>,
    /// What the edit writes was saved before, too.
    saved_before: bool,
    source: Option<&'a str>,
    versions: OnceCell<Versions<'a>>,
}

impl<'a, 'r> Around<'a, 'r> {
    pub fn new(
        cb: &'a Codebase,
        ns: &'a NsMap,
        refs: &'a Refs<'r>,
        base: &'a EnvBase,
        edited: &'a IndexSet<String>,
        apart: &'a HashMap<String, String>,
        req: &'a EditRequest,
    ) -> Around<'a, 'r> {
        Around { cb, ns, refs, base, edited, apart, saved_before: req.saved_before, source: req.source.as_deref(), versions: OnceCell::new() }
    }

    fn versions(&self) -> &Versions<'a> {
        self.versions.get_or_init(|| self.cb.versions(self.ns, self.refs))
    }

    /// See [`Codebase::followed`].
    fn followed(&self, n: &str) -> Option<Followed> {
        self.cb.followed(self.ns, self.refs, self.versions(), n)
    }

    /// What the dependent `n` was on an older version of before the edit, if it stays there.
    fn stays_on(&self, n: &str) -> Vec<String> {
        if self.refs.catches_up(n) { vec![] } else { self.cb.uses_old(self.refs.before(), self.refs.was(n)).into_keys().collect() }
    }

    /// Did the dependent `n` go by the structure of a type before, or by a library's impl, where
    /// this codebase has an impl for `key` (`trait|head`) now?
    fn went_without(&self, n: &str, key: &String) -> bool {
        let Some((h, d)) = self.ns.get(n).and_then(|h| Some((h, self.cb.code(h)?))) else { return false };
        self.cb.on_built_in(h, &d, &HashSet::from([key])) || self.cb.impls_used(h).iter().any(|x| self.cb.impl_for(x).as_ref() == Some(key))
    }

    /// The impl of `trait_` for another version of `ty`, or of a type inside that is not one of those
    /// that `inside` are for, if one of these is.
    fn within<'s>(
        &self,
        mut stranded: impl Iterator<Item = (&'s String, &'s Stranded)>,
        trait_: &str,
        ty: &Type,
        inside: &[Arc<TermDef>],
    ) -> Option<(&'s String, &'s Stranded)> {
        stranded.find(|(key, _)| self.cb.goes_by_structure(trait_, ty, inside, std::iter::once(*key)))
    }
}

/// The definitions of one edit, by name, as far as they have been checked.
#[derive(Default)]
pub(crate) struct Batch {
    /// Under the name of a table, the rules that it has.
    pub pending: Pending,
    pub tables: PendingTables,
    /// Those that stay as they are, while the others are checked.
    done: Done,
    pub reverted: Vec<Reverted>,
    /// What an earlier edit left on an older version of something, where new code can't use it.
    earlier: Vec<Reverted>,
    /// The typed holes and lint findings of each edited definition that has checked.
    found: HashMap<String, (Vec<Hole>, Vec<Finding>)>,
    /// The edited definitions that don't check.
    errors: HashMap<String, Box<ShadowError>>,
    /// Types whose own impl of a trait is for another version of them, as `trait|head`.
    stranded: IndexMap<String, Stranded>,
}

/// A dependent that keeps its old version, because it does not check any more.
pub(crate) struct Reverted {
    pub name: String,
    pub hash: String,
    pub error: String,
    /// The error without its place, which is in other source than the edit's.
    why: String,
    /// Its old version has another type than the new one had.
    moved: bool,
    /// What has to follow first, where that is all that is wrong.
    pub waits: Vec<String>,
    /// What it was to be.
    new: Option<Pend>,
}

impl Reverted {
    fn new(name: &str, hash: &str, cause: Cause, moved: bool) -> Reverted {
        let error = cause.in_a_line();
        let (why, waits) = match cause {
            Cause::Own(e) => (e.label.iter().fold(e.text.clone(), |t, l| format!("{t}, {l}")), vec![]),
            Cause::Waits(waits) => (error.clone(), waits),
        };
        Reverted { name: name.into(), hash: hash.into(), error, why, moved, waits, new: None }
    }

    /// A type, or a table with its rows, that stays as it was: `why` it can't follow a type that it
    /// names to the new version.
    pub fn data(name: &str, hash: &str, why: String) -> Reverted {
        Reverted { name: name.into(), hash: hash.into(), error: why.clone(), why, moved: true, waits: vec![], new: None }
    }
}

#[derive(Clone)]
struct Stranded {
    /// The impl, by name.
    impl_: String,
    /// This is what the type is by now, and the impl is for an older version of it.
    behind: bool,
}

/// The impls that a dependent goes by, as it is stored.
#[derive(Default)]
struct WentBy {
    /// What it calls them.
    names: HashSet<String>,
    /// Those that it was left on: they are for an older version of a type, as other things it was
    /// left on are, and it goes on with these.
    older: ImplsFor,
    /// What the others were for, as `trait|head`, if their names have one for something else now.
    moved: IndexMap<String, Stranded>,
}

/// Where code goes by something else than an impl that is for another version of its type.
struct Instead<'a> {
    /// What the impl would be for (`trait|head`), and which it is.
    of: (&'a String, &'a Stranded),
    /// The library's impl that it goes by. None: the structure of the type.
    by: Option<&'a str>,
    at: Option<Span>,
}

/// Which definitions of a batch refer to which.
struct Graph {
    /// The definitions, callees first. Ones that refer to each other are together.
    components: Vec<Vec<String>>,
    users: HashMap<String, IndexSet<String>>,
}

impl Graph {
    fn new(pending: &Pending, names: Vec<String>) -> Graph {
        let within: HashSet<&String> = names.iter().collect();
        let mut uses: HashMap<String, IndexSet<String>> = HashMap::new();
        let mut users: HashMap<String, IndexSet<String>> = HashMap::new();
        for n in &names {
            let used = uses.entry(n.clone()).or_default();
            walk_expr(&pending[n].d.body, &mut |e| {
                if let ExprKind::BRef { name, .. } = &e.k
                    && within.contains(name)
                {
                    used.insert(name.clone());
                    users.entry(name.clone()).or_default().insert(n.clone());
                }
            });
        }
        Graph { components: tarjan(&names, &uses), users }
    }
}

impl Batch {
    /// Check the edited definitions, with their dependents as they were.
    pub fn check_edited(&mut self, cx: &Around) {
        for (n, h) in cx.base.impls() {
            self.strand_own(cx, n, h);
        }
        let edited = || cx.edited.iter().cloned();
        self.check(cx, edited().collect(), edited().collect());
    }

    /// Check the dependents, and what they change for the edited definitions.
    pub fn check_dependents(&mut self, cx: &Around) {
        let todo = self.pending.keys().filter(|n| !cx.edited.contains(*n) || self.errors.contains_key(*n)).cloned().collect();
        self.check(cx, self.pending.keys().cloned().collect(), todo);
        // What some of those that stay were waiting for may have gone on after all.
        let gone_on = |w: &String| self.pending.contains_key(w) || self.tables.contains_key(w);
        let again: Vec<usize> = (0..self.reverted.len()).filter(|i| self.reverted[*i].waits.iter().any(gone_on)).collect();
        for i in again {
            self.say_again(cx, &[i]);
        }
        // Some may only wait for each other by now.
        for _ in 0..self.reverted.len() {
            let ring = self.wait_for_each_other();
            if ring.is_empty() || !self.say_again(cx, &ring) {
                break;
            }
        }
    }

    /// Dependents that stay and only wait for others of them, so that nobody could begin.
    fn wait_for_each_other(&self) -> Vec<usize> {
        let at: HashMap<&String, usize> = self.reverted.iter().enumerate().map(|(i, r)| (&r.name, i)).collect();
        let mut waiting: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut begin: IndexSet<usize> = IndexSet::new();
        for (i, r) in self.reverted.iter().enumerate() {
            for w in &r.waits {
                match at.get(w) {
                    Some(w) => waiting.entry(*w).or_default().push(i),
                    None => drop(begin.insert(i)),
                }
            }
            if r.waits.is_empty() {
                begin.insert(i);
            }
        }
        let mut n = 0;
        while let Some(i) = begin.get_index(n).copied() {
            begin.extend(waiting.get(&i).into_iter().flatten());
            n += 1;
        }
        let mut ring: IndexSet<usize> = (0..self.reverted.len()).find(|i| !begin.contains(i)).into_iter().collect();
        n = 0;
        while let Some(i) = ring.get_index(n).copied() {
            ring.extend(self.reverted[i].waits.iter().map(|w| at[w]));
            n += 1;
        }
        ring.into_iter().collect()
    }

    /// Find out once more why these dependents stay, as if all of them had followed and with the
    /// others as they are now. Whether there is a reason: it may be that somebody else would not fit
    /// them.
    fn say_again(&mut self, cx: &Around, which: &[usize]) -> bool {
        let others = self.pending.len();
        let news: Vec<(usize, String, Pend)> =
            which.iter().filter_map(|i| Some((*i, self.reverted[*i].name.clone(), self.reverted[*i].new.clone()?))).collect();
        self.pending.extend(news.iter().map(|(_, n, new)| (n.clone(), new.clone())));
        let mut why: Vec<(usize, Cause)> = vec![];
        for (i, n, _) in &news {
            if let Err(e) = self.check_one(cx, n) {
                why.push((*i, self.cause(cx, n, e)));
            }
        }
        if why.is_empty() {
            let users = self.pending.iter().take(others).filter(|(_, p)| news.iter().any(|(_, n, _)| uses(&p.d, n)));
            // One that stays on an older version of something anyway is only to blame if nobody else is.
            let (stay, go): (Vec<String>, Vec<String>) = users.map(|(m, _)| m.clone()).partition(|m| !cx.stays_on(m).is_empty());
            let wrong = go.into_iter().find_map(|m| self.check_one(cx, &m).err().map(|e| (m, e)));
            let wrong = wrong.map(|(m, e)| (self.cause(cx, &m, e).in_a_line(), m));
            let wrong = wrong.or_else(|| stay.into_iter().find(|m| self.check_one(cx, m).is_err()).map(|m| (stays_on_older(&cx.stays_on(&m)), m)));
            if let Some((e, m)) = wrong {
                let error = ShadowError::simple("type", holds_up(&m, &e));
                let used = news.iter().filter(|(_, n, _)| uses(&self.pending[&m].d, n));
                why.extend(used.map(|(i, ..)| (*i, Cause::Own(Box::new(error.clone())))));
            }
        }
        self.pending.truncate(others);
        let found = !why.is_empty();
        for (i, cause) in why {
            let r = &mut self.reverted[i];
            *r = Reverted { new: r.new.take(), ..Reverted::new(&r.name, &r.hash, cause, r.moved) };
        }
        found
    }

    /// Whether an edited definition fails for good. An error about labels may go away once the
    /// dependents are checked: one that it reaches may log or return less than it did.
    pub fn hopeless(&self) -> bool {
        self.errors.values().any(|e| !about_labels(e))
    }

    /// Why the edit is refused, in the order it was written.
    pub fn errors(&self, cx: &Around) -> Vec<Value> {
        let json = |n: &String| {
            let mut o = Map::new();
            o.insert("def".into(), json!(n));
            if let Value::Object(j) = self.errors.get(n)?.to_json() {
                o.extend(j);
            }
            Some(Value::Object(o))
        };
        cx.edited.iter().filter_map(json).collect()
    }

    /// The typed holes and lint findings of the edited definitions, in the order they were written.
    pub fn found(&mut self, cx: &Around, holes: &mut Vec<Hole>, findings: &mut Vec<(String, Finding)>) {
        // Only definitions of this edit can lead back to one of them, and what they call may be
        // checked after them.
        let near = |e: &Expr| matches!(e.k, ExprKind::BRef { .. });
        let mut told: HashSet<String> = HashSet::new();
        for n in cx.edited {
            let Some((h, mut f)) = self.found.remove(n) else { continue };
            holes.extend(h);
            if !told.contains(n)
                && let Some((endless, through)) = lint_endless(n, &Expr::new(ExprKind::BRef { name: n.clone(), d: None }), &self.env(cx), &near)
            {
                f.push(endless);
                told.extend(through);
            }
            findings.extend(f.into_iter().map(|f| (n.clone(), f)));
        }
    }

    /// Check `todo`, and whatever else among `names` that makes a difference to.
    fn check(&mut self, cx: &Around, names: Vec<String>, mut todo: HashSet<String>) {
        if todo.is_empty() {
            return;
        }
        self.done = Done::new(names.iter().filter(|n| !todo.contains(*n)).cloned().collect());
        let g = Graph::new(&self.pending, names);
        while !todo.is_empty() {
            for names in &g.components {
                if !names.iter().any(|n| todo.contains(n)) {
                    continue;
                }
                let facts = |b: &Batch, n: &String| b.pending.get(n).map(|p| (p.d.labels.clone(), p.flows.clone()));
                let before: Vec<_> = names.iter().map(|n| facts(self, n)).collect();
                self.check_ring(cx, names, &mut todo);
                for n in names {
                    todo.remove(n);
                }
                for (n, before) in names.iter().zip(before) {
                    let after = facts(self, n);
                    if after.is_some() && after != before {
                        let users = g.users.get(n).into_iter().flatten();
                        todo.extend(users.filter(|u| self.pending.contains_key(*u) && !names.contains(u)).cloned());
                    }
                }
            }
        }
    }

    /// Check one definition, or ones that refer to each other. Which of those go back to their old
    /// versions depends on which one does first: whatever fits what became of the others doesn't.
    fn check_ring(&mut self, cx: &Around, names: &[String], todo: &mut HashSet<String>) {
        let news: Vec<(String, Pend)> = names.iter().filter_map(|n| Some((n.clone(), self.pending.get(n)?.clone()))).collect();
        self.check_together(cx, names, todo);
        let mut back: Vec<&String> = news.iter().map(|(n, _)| n).filter(|n| !self.pending.contains_key(*n)).collect();
        while back.len() > 1
            && let Some(i) = back.iter().position(|n| self.goes_on(cx, n, &news))
        {
            back.remove(i);
        }
    }

    /// Take `n`, one of some that refer to each other and that went back to its old version, along
    /// after all, if it fits what the others are by now and they fit it. `news` is what all of them
    /// were to be.
    fn goes_on(&mut self, cx: &Around, n: &String, news: &[(String, Pend)]) -> bool {
        let ring: Vec<&String> = news.iter().map(|(m, _)| m).filter(|m| *m == n || self.pending.contains_key(*m)).collect();
        let was = (self.pending.clone(), self.stranded.clone());
        self.pending.extend(news.iter().filter(|(m, _)| ring.contains(&m)).cloned());
        self.stranded.retain(|_, s| s.impl_ != *n);
        self.strand_own(cx, n, &cx.ns[n]);
        let results = self.check_all(cx, &ring);
        if ring.iter().zip(&results).any(|(m, r)| r.is_err() && !self.errors.contains_key(*m)) {
            (self.pending, self.stranded) = was;
            return false;
        }
        self.reverted.retain(|r| r.name != *n);
        self.take(cx, ring, results);
        true
    }

    /// Check one definition, or ones that refer to each other.
    fn check_together(&mut self, cx: &Around, names: &[String], todo: &mut HashSet<String>) {
        let names: Vec<&String> = names.iter().filter(|n| self.pending.contains_key(*n)).collect();
        let results = self.check_all(cx, &names);
        let fails = names.iter().zip(&results).filter(|(n, r)| r.is_err() && !cx.edited.contains(**n)).map(|(n, _)| *n).collect();
        if let Some(n) = self.goes_back(cx, fails) {
            let r = names.iter().zip(results).find(|(m, _)| **m == n).and_then(|(_, r)| r.err());
            self.revert(cx, n, r.expect("it fails"), todo);
            // The others go back to its old version, and may not refer to each other any more.
            let rest = names.iter().filter(|m| **m != n).map(|m| m.to_string()).collect();
            for names in &Graph::new(&self.pending, rest).components {
                self.check_together(cx, names, todo);
            }
            return;
        }
        self.take(cx, names, results);
    }

    /// Check these against each other and the rest.
    fn check_all(&mut self, cx: &Around, names: &[&String]) -> Vec<TResult<CheckResult>> {
        self.done.reopen(names);
        self.set_facts(cx, names);
        let mut results: Vec<_> = names.iter().map(|n| self.check_one(cx, n)).collect();
        while self.learn(names, &results) {
            results = names.iter().map(|n| self.check_one(cx, n)).collect();
        }
        results
    }

    /// Take the results of the checks of these.
    fn take(&mut self, cx: &Around, names: Vec<&String>, results: Vec<TResult<CheckResult>>) {
        for (n, r) in names.iter().zip(results) {
            self.settle(cx, n, r);
        }
        self.done.add(names.into_iter().filter(|n| !self.errors.contains_key(*n)));
    }

    /// Which of the dependents that fail, of some that refer to each other, goes back to its old
    /// version first: the one that fits the least, whichever of the others go back. Those may only
    /// fail because of it.
    fn goes_back<'n>(&mut self, cx: &Around, fails: Vec<&'n String>) -> Option<&'n String> {
        if fails.len() < 2 {
            return fails.first().copied();
        }
        let all = self.pending.clone();
        let news: Vec<(String, Pend)> = fails.iter().filter_map(|n| self.pending.shift_remove_entry(*n)).collect();
        let others = self.pending.len();
        let mut fits = |n: usize, back: &dyn Fn(usize) -> bool| {
            self.pending.extend(news.iter().enumerate().filter(|(i, _)| *i == n || !back(*i)).map(|(_, new)| new.clone()));
            let fits = self.check_one(cx, fails[n]).is_ok();
            self.pending.truncate(others);
            fits
        };
        let mut first = (usize::MAX, None);
        for n in 0..fails.len() {
            let each = (0..fails.len()).filter(|m| *m != n && fails.len() <= FEW);
            let times = usize::from(fits(n, &|_| true)) + each.filter(|m| fits(n, &|i| i == *m)).count();
            if times < first.0 {
                first = (times, Some(fails[n]));
            }
            if times == 0 {
                break;
            }
        }
        self.pending = all;
        first.1
    }

    /// Work out what each of these logs and returns, ahead of their checks: when they call each
    /// other, one's check depends on that of the others.
    fn set_facts(&mut self, cx: &Around, names: &[&String]) {
        let facts = {
            let defs: Vec<Arc<TermDef>> = names.iter().map(|n| self.pending[*n].d.clone()).collect();
            let at: HashMap<&String, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
            let member = |e: &Expr| match &e.k {
                ExprKind::BRef { name, .. } => at.get(name).copied(),
                _ => None,
            };
            facts_of(&defs, &member, &self.env(cx))
        };
        for (n, l) in names.iter().zip(facts) {
            let p = &mut self.pending[*n];
            p.flows = l.flows.clone();
            let labels = worth_storing(l);
            if p.d.labels != labels {
                Arc::make_mut(&mut p.d).labels = labels;
            }
        }
    }

    /// Take from the checks what each of these does with functions it is given: those it runs
    /// after its call has ended, and those under handlers of its own. Whether that is news to one
    /// of them: then they are checked again, until there is none.
    fn learn(&mut self, names: &[&String], results: &[TResult<CheckResult>]) -> bool {
        let given = |l: &Option<TermLabels>| l.as_ref().map(|l| (l.later.clone(), l.under.clone())).unwrap_or_default();
        let mut news = false;
        for (n, r) in names.iter().zip(results) {
            let Ok(r) = r else { continue };
            let p = &mut self.pending[*n];
            if given(&p.d.labels) != given(&r.def.labels) {
                Arc::make_mut(&mut p.d).labels = r.def.labels.clone();
                news = true;
            }
        }
        news && names.iter().any(|n| names.iter().any(|m| uses(&self.pending[*n].d, m)))
    }

    fn env<'b>(&'b self, cx: &'b Around) -> Env<'b> {
        Env::with_base(cx.cb, cx.ns, &self.pending, &self.tables, cx.base).checking(&self.done, cx.source)
    }

    /// Check one definition against the others as they are now.
    fn check_one(&self, cx: &Around, n: &str) -> TResult<CheckResult> {
        if let Some(why) = cx.apart.get(n) {
            return Err(Box::new(ShadowError::simple("type", why.clone())));
        }
        let p = &self.pending[n];
        let edited = cx.edited.contains(n);
        let went_by = if edited { WentBy::default() } else { self.went_by(cx, n) };
        let r = check_term(n, &p.d, p.test, &self.env(cx).for_saved(cx.saved_before || !edited).with_older(went_by.older))?;
        let stranded = || went_by.moved.iter().chain(&self.stranded);
        let plain = || r.plain.iter().find_map(|(trait_, ty, at)| Some(Instead { of: cx.within(stranded(), trait_, ty, &[])?, by: None, at: *at }));
        match self.instead(cx, &stranded, &r.def.body, None).or_else(plain) {
            Some(Instead { of: (_, of), by, at }) if edited && of.behind => {
                let mut e = self.stays_behind(cx, n, vec![(&of.impl_, at)]);
                let by = by.map_or_else(|| "the built-in one".to_string(), tick);
                e.help.push(Help::msg(format!("to go by {by} from now on, delete the old one: `shadow delete {}`", of.impl_)));
                Err(e)
            }
            // Code that stays on an older type may go on without an impl, as it did.
            Some(Instead { of: (key, of), .. }) if edited || of.behind || went_by.names.contains(&of.impl_) || !cx.went_without(n, key) => {
                Err(Box::new(ShadowError::simple(
                    "type",
                    if of.behind {
                        follows_first(std::slice::from_ref(&of.impl_))
                    } else {
                        format!("it uses {}, which is for another version of its type", tick(&of.impl_))
                    },
                )))
            }
            _ => Ok(r),
        }
    }

    /// The definition `n` as it is now: one of the batch, or what the namespace holds.
    fn written(&self, cx: &Around, n: &str) -> Option<Arc<TermDef>> {
        self.pending.get(n).map(|p| p.d.clone()).or_else(|| cx.cb.term(cx.ns.get(n)?))
    }

    /// The impls that the dependent `n` goes by, as it is stored.
    fn went_by(&self, cx: &Around, n: &str) -> WentBy {
        let mut out = WentBy::default();
        for x in cx.ns.get(n).map(|h| cx.cb.impls_used(h)).unwrap_or_default() {
            let Some((key, d)) = cx.cb.term(&x).and_then(|d| Some((impl_key(&d)?, d))) else { continue };
            out.names.extend(cx.refs.called(n, &x).into_iter().flatten());
            let Some(name) = cx.refs.follows(n, &x, 0) else {
                out.older.insert(key, (Expr::new(ExprKind::Ref { h: x, d: None }), d));
                continue;
            };
            if self.written(cx, name).is_some_and(|now| impl_key(&now).as_ref() != Some(&key)) {
                out.moved.insert(key, Stranded { impl_: name.to_string(), behind: false });
            }
        }
        out
    }

    /// Take the result of a check. It is an error where an edited definition fails.
    fn settle(&mut self, cx: &Around, n: &str, r: TResult<CheckResult>) {
        match r {
            Ok(r) => {
                self.errors.remove(n);
                if cx.edited.contains(n) && !self.found.contains_key(n) {
                    let found = self.look_over(cx, n, &r);
                    self.found.insert(n.to_string(), found);
                }
                self.pending[n].d = Arc::new(r.def);
            }
            Err(e) => {
                let e = self.blame(cx, n, e);
                self.errors.insert(n.to_string(), e);
            }
        }
    }

    /// The typed holes and lint findings of an edited definition, as it was written.
    fn look_over(&self, cx: &Around, n: &str, r: &CheckResult) -> (Vec<Hole>, Vec<Finding>) {
        let p = &self.pending[n];
        let holes = r.holes.iter().map(|(name, ty)| Hole { def: n.to_string(), name: name.clone(), ty: ty.clone() }).collect();
        if self.tables.contains_key(n) {
            return (holes, vec![]);
        }
        let env = self.env(cx);
        let effects_of = |f: &Expr| match &env.term_def(f)?.sig {
            Type::Fn { eff, .. } => Some(eff.clone()),
            _ => None,
        };
        let lints = LintEnv {
            effects_of: &effects_of,
            source: cx.source,
            performed: Some(&r.performed),
            never: &r.never,
            misnamed: &r.misnamed,
            thrown_away: &r.thrown_away,
            names: &env,
            queries: cx.base.queries(),
        };
        (holes, lint_term(n, &p.d, p.test, &lints))
    }

    /// The definitions of the batch that use `n`, directly or through others of it.
    fn reaching(&self, n: &str) -> IndexSet<&String> {
        let mut users: HashMap<&String, Vec<&String>> = HashMap::new();
        for (user, p) in &self.pending {
            walk_expr(&p.d.body, &mut |e| {
                if let ExprKind::BRef { name, .. } = &e.k {
                    users.entry(name).or_default().push(user);
                }
            });
        }
        let mut out: IndexSet<&String> = users.get(&n.to_string()).into_iter().flatten().copied().collect();
        let mut i = 0;
        while let Some(u) = out.get_index(i).copied() {
            out.extend(users.get(u).into_iter().flatten());
            i += 1;
        }
        out
    }

    /// `n` keeps its old version. Whatever uses it uses that now, and is checked again, and so is
    /// what gets to it through others, where the check goes on that far.
    fn revert(&mut self, cx: &Around, n: &str, e: Box<ShadowError>, todo: &mut HashSet<String>) {
        let cause = self.cause(cx, n, e);
        let Some(p) = self.pending.shift_remove(n) else { return };
        // A table with a rule that its rows can't have any more keeps the rows it had, too.
        self.tables.shift_remove(n);
        todo.remove(n);
        let hash = cx.ns[n].clone();
        let old = cx.cb.term(&hash);
        if let Some(old) = &old {
            if let Some(key) = impl_key(old) {
                self.stranded.shift_remove(&key);
            }
            self.strand(cx, n, old);
        }
        let env = self.env(cx);
        let goes_on = |u: &Pend| !u.test && check_goes_on(&u.d, &env);
        todo.extend(self.reaching(n).into_iter().filter(|u| uses(&self.pending[*u].d, n) || goes_on(&self.pending[*u])).cloned());
        let moved = old.is_none_or(|old| old.sig != p.d.sig);
        self.reverted.push(Reverted { new: Some(p), ..Reverted::new(n, &hash, cause, moved) });
    }

    /// [`Batch::strand`] the impl `n` as it is in the edit, also for what it is for before that.
    fn strand_own(&mut self, cx: &Around, n: &str, h: &str) {
        let Some(old) = cx.cb.term(h) else { return };
        let now = self.pending.get(n).map_or_else(|| old.clone(), |p| p.d.clone());
        self.strand(cx, n, &now);
        if let Some(key) = impl_key(&old).filter(|k| impl_key(&now).as_ref() != Some(k)) {
            self.stranded.insert(key, Stranded { impl_: n.to_string(), behind: false });
        }
    }

    /// Note which versions of its trait and its type the impl `d` is not for, if it is one of this
    /// codebase's own: those of now, and the `older` ones that some code is on.
    fn strand(&mut self, cx: &Around, n: &str, d: &TermDef) {
        let Some(own) = impl_key(d).filter(|_| !cx.cb.is_pinned(cx.ns, n)) else { return };
        let newer = cx.cb.outdated(cx.ns, cx.refs, n, d);
        let behind = newer.is_some();
        let now = newer.unwrap_or_else(|| own.clone());
        let Some((trait_, head)) = now.split_once('|') else { return };
        let others = cx.versions().older.get(head).into_iter().flatten().map(|x| format!("{trait_}|{x}"));
        for key in others.chain([now.clone()]).filter(|k| *k != own) {
            let behind = behind && key == now;
            self.stranded.insert(key, Stranded { impl_: n.to_string(), behind });
        }
    }

    /// Where the checker took a library's impl, or made one from a type's structure, though the
    /// type, or one inside it, has one of this codebase, only for another version of it (one that is
    /// `stranded`). The two can mean different things, so one never quietly takes the other's place.
    fn instead<'b, I>(&self, cx: &Around, stranded: &dyn Fn() -> I, e: &'b Expr, at: Option<Span>) -> Option<Instead<'b>>
    where
        I: Iterator<Item = (&'b String, &'b Stranded)>,
    {
        stranded().next()?;
        let at = e.span.as_ref().map(|s| s.span()).or(at);
        let below = || children(e).into_iter().find_map(|c| self.instead(cx, stranded, c, at));
        match &e.k {
            ExprKind::Derive { trait_, ty, d } => {
                let impls = DerivedDict::of(d).impls;
                let inside = impls.iter().filter_map(|i| match &i.k {
                    ExprKind::BRef { name, .. } => self.written(cx, name),
                    ExprKind::Ref { h, .. } => cx.cb.term(h),
                    _ => None,
                });
                cx.within(stranded(), trait_, ty, &inside.collect::<Vec<_>>()).map(|of| Instead { of, by: None, at }).or_else(below)
            }
            ExprKind::BRef { name, .. } => {
                let key = self.written(cx, name).and_then(|d| impl_key(&d));
                let of = stranded().find(|(k, s)| Some(*k) == key.as_ref() && s.impl_ != *name);
                of.map(|of| Instead { of, by: Some(name), at }).or_else(below)
            }
            _ => below(),
        }
    }
}

/// Why something can't follow another: it stays on older versions of these.
fn stays_on_older(names: &[String]) -> String {
    format!("it stays on the old {}", listed(names))
}

/// Why something stays that fits: `n` would not.
pub(crate) fn holds_up(n: &str, why: &str) -> String {
    format!("it fits again, but {} would not: {why}", tick(n))
}

/// Whether `d` refers to the definition `n`.
fn uses(d: &TermDef, n: &str) -> bool {
    let mut hit = false;
    walk_expr(&d.body, &mut |e| hit |= matches!(&e.k, ExprKind::BRef { name, .. } if name == n));
    hit
}

/// The errors that depend on what a callee does with its parameters (S0337, S0340 to S0348).
fn about_labels(e: &ShadowError) -> bool {
    e.id.as_ref().is_some_and(|id| id == "S0337" || id.starts_with("S034"))
}
