//! Which parameters of a definition flow into its result, and which ones it logs or publishes.
//!
//! These facts are part of a definition as it is stored (`TermLabels::flows` and `sinks`), and so
//! of its hash. They only follow a parameter as far as the names in the code go. What the check
//! itself needs to know about a definition is more than that: `labels.rs` works it out from the
//! code, through functions that are passed on, and leaves these alone.

use crate::core::{later_args, walk_expr};
use crate::labels::{is_question, sinks_of};
use crate::typecheck::TypeEnv;
use shadow_core::ast::{Expr, ExprKind, Label, Pat, TermDef, TermLabels, Type};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// The parameters that a value may come from. Each lambda has a number of its own here too, past
/// those of the parameters, for whatever it is called with.
type From = BTreeSet<usize>;

/// Label facts as a definition stores them: none when there is nothing worth storing, so
/// unlabelled code keeps its hash. What flows is only stored alongside other facts: when there are
/// none, callers work it out from the code.
pub fn worth_storing(l: TermLabels) -> Option<TermLabels> {
    (l.params.is_some() || l.ret.is_some() || l.inside.is_some() || l.sinks.is_some() || l.later.is_some() || l.under.is_some()).then_some(l)
}

/// Whether what `d` stores may say what flows into its result. It takes all the code that `d`
/// reaches to find that out. `def_of` finds a definition that it uses.
pub fn may_store_flows(d: &TermDef, def_of: &dyn Fn(&Expr) -> Option<Arc<TermDef>>) -> bool {
    let (takes, passes_effects) = (matches!(&d.body.k, ExprKind::Lam { params, .. } if !params.is_empty()), d.tparams.iter().flatten().any(|p| p.eff));
    let mut any = worth_storing(declared(d)).is_some();
    walk_expr(&d.body, &mut |e| {
        any = any
            || match &e.k {
                ExprKind::Resume { .. } => takes,
                ExprKind::Builtin { name, .. } => (takes && sinks_of(name).is_some()) || (passes_effects && !later_args(name).is_empty()),
                ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => {
                    let l = def_of(e).and_then(|d| d.labels.clone()).unwrap_or_default();
                    (takes && l.sinks.is_some()) || (passes_effects && l.later.is_some())
                }
                _ => false,
            }
    });
    any
}

/// Functions whose facts are worked out together, because they may call each other.
struct Group<'a> {
    defs: &'a [Arc<TermDef>],
    /// Which of them an expression refers to.
    member: &'a dyn Fn(&Expr) -> Option<usize>,
    /// What is known about each so far.
    facts: Vec<TermLabels>,
    /// Whether any of them refers to one.
    asked: Cell<bool>,
}

/// What each of these functions does with its parameters, always with what flows into the result.
/// It needs no types, and what is wrong with a definition makes no difference.
///
/// The functions may call each other: `member` says which of them an expression refers to. Each
/// starts out with what it declares, and gets more until there is nothing new, so the answer is
/// the least that fits them all, in whatever order they come.
pub fn facts_of(defs: &[Arc<TermDef>], member: &dyn Fn(&Expr) -> Option<usize>, env: &dyn TypeEnv) -> Vec<TermLabels> {
    let start = |d: &Arc<TermDef>| TermLabels { flows: function(d).map(|_| vec![]), ..declared(d) };
    let mut group = Group { defs, member, facts: defs.iter().map(start).collect(), asked: Cell::new(false) };
    loop {
        let mut news = false;
        for (i, d) in defs.iter().enumerate() {
            let Some(now) = facts(d, Some(&group), env) else { continue };
            if now != group.facts[i] {
                group.facts[i] = now;
                news = true;
            }
        }
        if !news || !group.asked.get() {
            return group.facts;
        }
    }
}

/// The facts of one definition, with what the environment knows of those it calls. None for an
/// impl, whose methods are called through their trait.
pub fn facts_in(d: &TermDef, env: &dyn TypeEnv) -> TermLabels {
    facts(d, None, env).unwrap_or_else(|| declared(d))
}

fn function(d: &TermDef) -> Option<(usize, &Expr)> {
    match &d.body.k {
        ExprKind::Lam { params, body } if d.impl_.is_none() => Some((params.len(), body)),
        _ => None,
    }
}

/// The labels that a signature has, as it is written: none for a parameter or a part of a type
/// that isn't there.
fn declared(d: &TermDef) -> TermLabels {
    let (Some(l), Type::Fn { params, ret, .. }) = (&d.labels, &d.sig) else { return TermLabels::default() };
    let shown = |l: Option<Label>| l.filter(|l| *l != Label::Public);
    let on: Vec<Option<Label>> = (0..params.len()).map(|n| shown(l.params.as_ref().and_then(|p| *p.get(n)?))).collect();
    let mut inside = BTreeMap::new();
    if let Some(l) = &l.inside {
        let mut keep = |at: &str| _ = shown(l.get(at).copied()).map(|l| inside.insert(at.to_string(), l));
        params.iter().enumerate().for_each(|(i, p)| parts_in(p, &format!("({i})"), &mut keep));
        parts_in(ret, "()", &mut keep);
    }
    TermLabels { params: on.iter().any(|l| l.is_some()).then_some(on), ret: shown(l.ret), inside: (!inside.is_empty()).then_some(inside), ..Default::default() }
}

/// Where a function type in `t` takes or gives back something that can have a label
/// (`TermLabels::inside`).
fn parts_in(t: &Type, at: &str, f: &mut dyn FnMut(&str)) {
    match t {
        t if t.as_effects().is_some() => {}
        Type::Fn { params, ret, .. } => {
            let parts = params.iter().enumerate().map(|(i, p)| (format!("{at}({i})"), p)).chain([(format!("{at}()"), &**ret)]);
            for (at, t) in parts {
                if !matches!(t, Type::Fn { .. }) {
                    f(&at);
                }
                parts_in(t, &at, f);
            }
        }
        Type::List { a } | Type::Option { a } => parts_in(a, &format!("{at}<0>"), f),
        Type::Named { args: Some(args), .. } => args.iter().enumerate().for_each(|(i, a)| parts_in(a, &format!("{at}<{i}>"), f)),
        _ => {}
    }
}

fn facts(d: &TermDef, group: Option<&Group>, env: &dyn TypeEnv) -> Option<TermLabels> {
    let (n, body) = function(d)?;
    let declared = declared(d);
    let labelled = |i: usize| declared.params.as_ref().is_some_and(|p| p.get(i).is_some_and(|l| l.is_some()));
    let mut locals: Vec<From> = (0..n).map(|i| if labelled(i) { From::new() } else { [i].into() }).collect();
    let mut w = Walk { sinks: From::new(), next: n, resumes: vec![], group, env };
    let flows = w.of(body, &mut locals);
    let numbers = |s: From| s.into_iter().map(|i| i as u32).collect::<Vec<_>>();
    let sinks = numbers(w.sinks);
    Some(TermLabels { flows: Some(numbers(flows)), sinks: (!sinks.is_empty()).then_some(sinks), ..declared })
}

struct Walk<'a> {
    sinks: From,
    /// The number of the next lambda.
    next: usize,
    /// For each `handle` around, what it ends with: what `resume` gives a clause back.
    resumes: Vec<From>,
    group: Option<&'a Group<'a>>,
    env: &'a dyn TypeEnv,
}

impl Walk<'_> {
    fn each<'e>(&mut self, parts: impl IntoIterator<Item = &'e Expr>, locals: &mut Vec<From>) -> From {
        let mut all = From::new();
        for x in parts {
            all.extend(self.of(x, locals));
        }
        all
    }

    /// The body of something that binds more variables.
    fn inside(&mut self, body: &Expr, locals: &mut Vec<From>, bound: impl IntoIterator<Item = From>) -> From {
        let n = locals.len();
        locals.extend(bound);
        let r = self.of(body, locals);
        locals.truncate(n);
        r
    }

    fn of(&mut self, e: &Expr, locals: &mut Vec<From>) -> From {
        match &e.k {
            ExprKind::Local { i } => locals.len().checked_sub(1 + *i as usize).map(|at| locals[at].clone()).unwrap_or_default(),
            // A function carries what it may return, including what it captured.
            ExprKind::Lam { params, body } => self.lambda(params.len(), body, locals).0,
            ExprKind::Let { value, body, .. } => {
                let v = self.of(value, locals);
                self.inside(body, locals, [v])
            }
            ExprKind::If { c, t, e } => {
                // Labels follow data, not decisions.
                self.of(c, locals);
                self.each([&**t, &**e], locals)
            }
            ExprKind::Match { scrut, cases, .. } => {
                let s = self.of(scrut, locals);
                let mut all = From::new();
                for c in cases {
                    all.extend(self.inside(&c.body, locals, vec![s.clone(); bind_count(&c.pat)]));
                }
                all
            }
            ExprKind::Record { fields, .. } => self.each(fields.iter().map(|(_, x)| x), locals),
            ExprKind::Field { e, .. } | ExprKind::Try { e } => self.of(e, locals),
            ExprKind::Ctor { args, .. } => self.each(args, locals),
            ExprKind::List { items } => self.each(items, locals),
            ExprKind::Resume { v, s } => {
                let v = self.of(v, locals);
                self.sinks.extend(v);
                if let Some(s) = s {
                    self.of(s, locals);
                }
                self.resumes.last().cloned().unwrap_or_default()
            }
            ExprKind::Handle { state, body, ops, ret, .. } => {
                let state = state.as_ref().map(|s| self.of(&s.init, locals));
                let mut all = self.of(body, locals);
                // The return clause first: a clause that resumes gets back what it ends with.
                let ended = match ret {
                    Some(r) => self.inside(&r.body, locals, state.iter().cloned().chain([all.clone()])),
                    None => all.clone(),
                };
                all.extend(state.iter().flatten());
                all.extend(&ended);
                self.resumes.push(ended.into_iter().chain(state.iter().flatten().copied()).collect());
                for c in ops {
                    all.extend(self.inside(&c.body, locals, state.iter().cloned().chain(c.names.iter().map(|_| From::new()))));
                }
                self.resumes.pop();
                all
            }
            ExprKind::Call { f, args, .. } => self.call(f, args, locals),
            _ => From::new(),
        }
    }

    /// What a lambda may return, and whether it logs or publishes what it is called with.
    fn lambda(&mut self, params: usize, body: &Expr, locals: &mut Vec<From>) -> (From, bool) {
        let me = self.next;
        self.next += 1;
        let mut r = self.inside(body, locals, vec![From::from([me]); params]);
        r.remove(&me);
        (r, self.sinks.remove(&me))
    }

    fn call(&mut self, f: &Expr, args_e: &[Expr], locals: &mut Vec<From>) -> From {
        let (mut args, mut shows) = (Vec::new(), false);
        for x in args_e {
            args.push(match &x.k {
                ExprKind::Lam { params, body } => {
                    let (r, shown) = self.lambda(params.len(), body, locals);
                    shows |= shown;
                    r
                }
                _ => self.of(x, locals),
            });
            shows |= match &x.k {
                ExprKind::Builtin { name, .. } => sinks_of(name).is_some(),
                ExprKind::Ref { .. } | ExprKind::BRef { .. } => self.callee(x).is_some_and(|(_, l)| l.sinks.is_some_and(|s| !s.is_empty())),
                _ => false,
            };
        }
        // A function passed as an argument may be called with any of the other arguments' data.
        if shows {
            let is_fn = |x: &Expr| matches!(x.k, ExprKind::Lam { .. } | ExprKind::Builtin { .. } | ExprKind::Ref { .. } | ExprKind::BRef { .. });
            self.sinks.extend(args_e.iter().zip(&args).filter(|(x, _)| !is_fn(x)).flat_map(|(_, a)| a));
        }
        let pick = |which: &mut dyn Iterator<Item = usize>| which.filter_map(|i| args.get(i)).flatten().copied().collect::<From>();
        let all = || pick(&mut (0..args.len()));
        match &f.k {
            ExprKind::Builtin { name, .. } if name == "asPublic" || is_question(name) => From::new(),
            ExprKind::Builtin { name, .. } => match sinks_of(name) {
                Some(sinks) => {
                    self.sinks.extend(pick(&mut sinks.iter().copied()));
                    From::new()
                }
                None => all(),
            },
            ExprKind::Method { trait_, m, .. } if (trait_ == "Eq" && m == "eq") || (trait_ == "Order" && m == "compare") => From::new(),
            _ => {
                let Some((def, l)) = self.callee(f) else {
                    // A local function value, an operation or a trait method.
                    return &self.of(f, locals) | &all();
                };
                let numbers = |v: &[u32]| pick(&mut v.iter().map(|&i| i as usize));
                self.sinks.extend(l.sinks.iter().flat_map(|s| numbers(s)));
                let flows = match (l.flows, self.env.stored_hash(f)) {
                    (Some(fl), _) => Some(fl),
                    (None, Some(h)) => infer_flows(&h, &def, self.env),
                    (None, None) => self.env.flows(f),
                };
                flows.map_or_else(all, |fl| numbers(&fl))
            }
        }
    }

    /// The definition that `f` names, and what is known of it.
    fn callee(&self, f: &Expr) -> Option<(Arc<TermDef>, TermLabels)> {
        if let Some(g) = self.group
            && let Some(i) = (g.member)(f)
        {
            g.asked.set(true);
            return Some((g.defs[i].clone(), g.facts[i].clone()));
        }
        let def = self.env.term_def(f)?;
        let labels = def.labels.clone().unwrap_or_default();
        Some((def, labels))
    }
}

thread_local! {
    /// Which parameters flow into the result of a stored function that stores no facts, by hash.
    static FLOWS: RefCell<HashMap<String, Option<Vec<u32>>>> = RefCell::new(HashMap::new());
}

/// Which parameters flow into the result of a stored function that stores no facts. A hash fixes
/// the body, so the answer is worked out once and kept. None when it cannot be worked out:
/// callers then assume every parameter flows.
fn infer_flows(h: &str, def: &Arc<TermDef>, env: &dyn TypeEnv) -> Option<Vec<u32>> {
    if let Some(v) = FLOWS.with(|f| f.borrow().get(h).cloned()) {
        return v;
    }
    let (hashes, defs): (Vec<String>, Vec<Arc<TermDef>>) = match h.rsplit_once('.') {
        // The definitions of its cycle, which refer to each other by their place in it.
        Some((cycle, _)) => (0..)
            .map_while(|i| {
                let h = format!("{cycle}.{i}");
                let def = env.term_def(&Expr::new(ExprKind::Ref { h: h.clone(), d: None }))?;
                Some((h, def))
            })
            .unzip(),
        None => (vec![h.to_string()], vec![def.clone()]),
    };
    let member = |e: &Expr| match &e.k {
        ExprKind::CRef { i, .. } => usize::try_from(*i).ok().filter(|i| *i < defs.len()),
        _ => None,
    };
    let facts = facts_of(&defs, &member, env);
    FLOWS.with(|f| {
        let mut f = f.borrow_mut();
        f.extend(hashes.into_iter().zip(facts.into_iter().map(|l| l.flows)));
        f.entry(h.to_string()).or_insert(None).clone()
    })
}

fn bind_count(p: &Pat) -> usize {
    match p {
        Pat::Bind { .. } => 1,
        Pat::Ctor { args, .. } => args.iter().map(bind_count).sum(),
        _ => 0,
    }
}
