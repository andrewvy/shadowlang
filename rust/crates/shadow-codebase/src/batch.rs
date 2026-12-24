//! Checking an edit's definitions together: the ones it writes, and the callers that move to them.
//!
//! A definition is checked against what the ones it calls have become: their new types, which of
//! their parameters they log or publish (only their own check finds that out), and the old
//! version where a caller could not move. So callees go first, functions that call each other are
//! taken together, and whatever was checked against something that changed after that is checked
//! again. The order of a file, or how code is split into edits, makes no difference.

use crate::edit::{Hole, tarjan};
use crate::env::{Done, Env, EnvBase, Pend, Pending, PendingTables, impl_key};
use crate::names::Refs;
use crate::{Codebase, NsMap, obj};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};
use shadow_core::ast::{Expr, ExprKind, TermDef, TermLabels, Type};
use shadow_core::error::{DiagParts, Help, Label, ShadowError, Span};
use shadow_lang::core::{DerivedDict, children, walk_expr, walk_term_types, walk_type};
use shadow_lang::flows::{facts_of, worth_storing};
use shadow_lang::lint::{Finding, LintEnv, lint_endless, lint_term};
use shadow_lang::typecheck::{CheckResult, TResult, TypeEnv, check_goes_on, check_term, tick};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// What a batch is checked against.
pub(crate) struct Around<'a, 'r> {
    pub cb: &'a Codebase,
    /// The namespace, with the edit's types and before its terms: what a name stands for that is
    /// not in the batch, such as a dependent that keeps its old version.
    pub ns: &'a NsMap,
    /// What the code called things before the edit.
    pub refs: &'a Refs<'r>,
    pub base: &'a EnvBase,
    /// The terms the edit writes, and the tables with rules. The others in the batch are their
    /// dependents.
    pub edited: &'a IndexSet<String>,
    /// What the edit writes was saved before, too.
    pub saved_before: bool,
    pub source: Option<&'a str>,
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
}

impl Reverted {
    /// A type, or a table with its rows, that stays as it was: `why` it can't follow a type that it
    /// names to the new version.
    pub fn data(name: &str, hash: &str, why: String) -> Reverted {
        Reverted { name: name.into(), hash: hash.into(), error: why.clone(), why, moved: true }
    }
}

struct Stranded {
    /// The impl, by name.
    impl_: String,
    /// The impl is for an older version of the type, not a newer one.
    behind: bool,
}

/// Where code goes by something else than an impl that is for another version of its type.
struct Instead<'a> {
    of: &'a Stranded,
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
            let Some(old) = cx.cb.term(h) else { continue };
            let now = self.pending.get(n).map_or_else(|| old.clone(), |p| p.d.clone());
            self.strand(cx, n, &now);
            if let Some(key) = impl_key(&old).filter(|k| impl_key(&now).as_ref() != Some(k)) {
                self.stranded.insert(key, Stranded { impl_: n.clone(), behind: false });
            }
        }
        let edited = || cx.edited.iter().cloned();
        self.check(cx, edited().collect(), edited().collect());
    }

    /// Check the dependents, and what they change for the edited definitions.
    pub fn check_dependents(&mut self, cx: &Around) {
        let todo = self.pending.keys().filter(|n| !cx.edited.contains(*n) || self.errors.contains_key(*n)).cloned().collect();
        self.check(cx, self.pending.keys().cloned().collect(), todo);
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
                self.check_together(cx, names, &mut todo);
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

    /// Check one definition, or ones that refer to each other.
    fn check_together(&mut self, cx: &Around, names: &[String], todo: &mut HashSet<String>) {
        let names: Vec<&String> = names.iter().filter(|n| self.pending.contains_key(*n)).collect();
        self.done.reopen(&names);
        self.set_facts(cx, &names);
        let mut results: Vec<_> = names.iter().map(|n| self.check_one(cx, n)).collect();
        while self.learn(&names, &results) {
            results = names.iter().map(|n| self.check_one(cx, n)).collect();
        }
        let reverted = self.reverted.len();
        for (n, r) in names.iter().zip(results) {
            self.settle(cx, n, r, todo);
            if self.reverted.len() > reverted {
                // The others go back to its old version, and may not refer to each other any more.
                let rest = names.iter().filter(|n| self.pending.contains_key(**n)).map(|n| n.to_string()).collect();
                for names in &Graph::new(&self.pending, rest).components {
                    self.check_together(cx, names, todo);
                }
                return;
            }
        }
        self.done.add(names.into_iter().filter(|n| !self.errors.contains_key(*n)));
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
        let p = &self.pending[n];
        let edited = cx.edited.contains(n);
        let r = check_term(n, &p.d, p.test, &self.env(cx).for_saved(cx.saved_before || !edited))?;
        let plain = || r.plain.iter().find_map(|(trait_, ty, at)| Some(Instead { of: self.stranded_in(cx, trait_, ty, &[])?, by: None, at: *at }));
        match self.instead(cx, &r.def.body, None).or_else(plain) {
            Some(Instead { of, by, at }) if edited && of.behind => {
                let mut e = self.stays_behind(n, vec![(&of.impl_, at)]);
                let by = by.map_or_else(|| "the built-in one".to_string(), tick);
                e.help.push(Help::msg(format!("to go by {by} from now on, delete the old one: `shadow delete {}`", of.impl_)));
                Err(e)
            }
            Some(Instead { of, .. }) if edited || uses(&p.d, &of.impl_) => {
                Err(Box::new(ShadowError::simple("type", format!("it uses {}, which is for another version of its type", tick(&of.impl_)))))
            }
            _ => Ok(r),
        }
    }

    /// Take the result of a check. An edited definition that fails is an error. A dependent that
    /// fails keeps its old version.
    fn settle(&mut self, cx: &Around, n: &str, r: TResult<CheckResult>, todo: &mut HashSet<String>) {
        let edited = cx.edited.contains(n);
        match r {
            Ok(r) => {
                self.errors.remove(n);
                if edited && !self.found.contains_key(n) {
                    let found = self.look_over(cx, n, &r);
                    self.found.insert(n.to_string(), found);
                }
                self.pending[n].d = Arc::new(r.def);
            }
            Err(e) if edited => {
                let e = self.blame(cx, n, &self.pending[n].d, e);
                self.errors.insert(n.to_string(), e);
            }
            Err(e) => self.revert(cx, n, &e, todo),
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
    fn revert(&mut self, cx: &Around, n: &str, e: &ShadowError, todo: &mut HashSet<String>) {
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
        let why = e.label.iter().fold(e.text.clone(), |t, l| format!("{t}, {l}"));
        self.reverted.push(Reverted { name: n.to_string(), hash, error: e.in_a_line(None), why, moved });
    }

    /// Note the impl `d`, one of this codebase's own, if it is for an earlier version of its trait or
    /// its type.
    fn strand(&mut self, cx: &Around, n: &str, d: &TermDef) {
        if !cx.cb.is_pinned(cx.ns, n)
            && let Some(key) = cx.cb.outdated(cx.ns, cx.refs, n, d)
        {
            self.stranded.insert(key, Stranded { impl_: n.to_string(), behind: true });
        }
    }

    /// Where the checker took a library's impl, or made one from a type's structure, though the
    /// type, or one inside it, has one of this codebase, only for another version of it. The two
    /// can mean different things, so one never quietly takes the other's place.
    fn instead<'b>(&'b self, cx: &Around, e: &'b Expr, at: Option<Span>) -> Option<Instead<'b>> {
        if self.stranded.is_empty() {
            return None;
        }
        let at = e.span.as_ref().map(|s| s.span()).or(at);
        let written = |name: &String| self.pending.get(name).map(|p| p.d.clone()).or_else(|| cx.cb.term(cx.ns.get(name)?));
        let below = || children(e).into_iter().find_map(|c| self.instead(cx, c, at));
        match &e.k {
            ExprKind::Derive { trait_, ty, d } => {
                let impls = DerivedDict::of(d).impls;
                let inside: Vec<Arc<TermDef>> =
                    impls.iter().filter_map(|i| if let ExprKind::BRef { name, .. } = &i.k { written(name) } else { None }).collect();
                self.stranded_in(cx, trait_, ty, &inside).map(|of| Instead { of, by: None, at }).or_else(below)
            }
            ExprKind::BRef { name, .. } => {
                let of = written(name).and_then(|d| self.stranded.get(&impl_key(&d)?)).filter(|s| s.impl_ != *name);
                of.map(|of| Instead { of, by: Some(name), at }).or_else(below)
            }
            _ => below(),
        }
    }

    /// The impl of `trait_` for another version of `ty`, or of a type inside that is not one of those
    /// that `inside` are for, if there is one.
    fn stranded_in(&self, cx: &Around, trait_: &str, ty: &Type, inside: &[Arc<TermDef>]) -> Option<&Stranded> {
        self.stranded.iter().find(|(key, _)| cx.cb.goes_by_structure(trait_, ty, inside, std::iter::once(*key))).map(|(_, s)| s)
    }

    /// The error of new code that fits the rest of the edit, but not the old version of something
    /// it calls: `e` says how, and this which.
    fn blame(&self, cx: &Around, n: &str, d: &TermDef, e: Box<ShadowError>) -> Box<ShadowError> {
        if about_labels(&e) || e.id.as_deref() == Some("S0507") {
            return e;
        }
        let mut at: IndexMap<&str, Option<Span>> = IndexMap::new();
        self.reverted_in(&d.body, None, &mut at);
        let used: Vec<&Reverted> = self.reverted.iter().filter(|r| at.contains_key(r.name.as_str())).collect();
        let moved: Vec<&Reverted> = used.iter().copied().filter(|r| r.moved).collect();
        let old = if moved.is_empty() { used } else { moved };
        if old.is_empty() { self.with_old_types(cx, d, e) } else { self.stays_behind(n, old.iter().map(|r| (r.name.as_str(), at[r.name.as_str()])).collect()) }
    }

    /// The error `e` of new code, which says as well what became of a type that stays on its old
    /// version, where the code has values of it: its own types or those of what it calls say so.
    fn with_old_types(&self, cx: &Around, d: &TermDef, mut e: Box<ShadowError>) -> Box<ShadowError> {
        let mut named: HashSet<String> = HashSet::new();
        let mut look = |t: &Type| {
            if let Type::Named { h, .. } = t {
                named.insert(h.clone());
            }
        };
        walk_term_types(d, &mut look);
        let env = self.env(cx);
        walk_expr(&d.body, &mut |e| {
            if let Ok(sig) = env.term_sig(e) {
                walk_type(&sig, &mut look);
            }
        });
        for r in self.reverted.iter().filter(|r| named.contains(&r.hash)) {
            e.notes.push(format!("{} stays on its old version: {}", tick(&r.name), r.why));
            e.help.push(Help::msg(format!("change {} in the same edit", tick(&r.name))));
        }
        e
    }

    /// The error of new code that uses definitions that stay on their old versions (S0507).
    fn stays_behind(&self, n: &str, old: Vec<(&str, Option<Span>)>) -> Box<ShadowError> {
        let names = old.iter().map(|(o, _)| tick(o)).collect::<Vec<_>>().join(" and ");
        let (stays, it) = if old.len() == 1 { ("stays on its old version", "it") } else { ("stay on their old versions", "them") };
        let label = |o: &str| format!("{} is the one from before this edit", tick(o));
        let why = |o: &str| match self.reverted.iter().find(|r| r.name == o) {
            Some(r) => format!("{} does not check with the rest of this edit: {}", tick(o), r.why),
            None => format!("{} is still for an earlier version of its type", tick(o)),
        };
        let parts = DiagParts { span: old[0].1, ..Default::default() }
            .id("S0507")
            .label(label(old[0].0))
            .labels(old[1..].iter().filter_map(|(o, at)| Some(Label { span: (*at)?, message: label(o) })).collect())
            .notes(old.iter().map(|(o, _)| why(o)).collect())
            .help(vec![Help::msg(format!("change {names} in the same edit, or save {} after {it}", tick(n)))]);
        let detail = obj(&[("def", json!(n)), ("uses", json!(old.iter().map(|(o, _)| o).collect::<Vec<_>>()))]);
        Box::new(ShadowError::new("check", format!("{} uses {names}, which {stays}", tick(n)), None, detail, parts))
    }

    /// The reverted definitions `e` refers to, each with its first place. An impl the checker
    /// picked has no place of its own: `at` is the expression that needs it.
    fn reverted_in<'a>(&'a self, e: &Expr, at: Option<Span>, out: &mut IndexMap<&'a str, Option<Span>>) {
        let at = e.span.as_ref().map(|s| s.span()).or(at);
        if let ExprKind::BRef { name, .. } = &e.k
            && let Some(r) = self.reverted.iter().find(|r| r.name == *name)
        {
            out.entry(&r.name).or_insert(at);
        }
        for c in children(e) {
            self.reverted_in(c, at, out);
        }
    }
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
