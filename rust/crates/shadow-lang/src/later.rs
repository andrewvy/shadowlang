//! Handlers of built-in effects, and the functions that run after them.
//!
//! `Response.stream` keeps the function it is given, and the server runs it once the answer is on
//! its way. A `handle ... with Db` around the call has ended by then. So what the function writes
//! would go to the environment as if there were no handler, past a wrapper that keeps each
//! customer's data apart, say. The checker refuses that (S0337).
//!
//! No type shows it, since a handler of a built-in effect takes nothing out of a type. So this
//! follows the code: what a definition performs while it runs, what the functions that it leaves
//! behind perform later, and which of its parameters it runs under a handler of its own
//! (`TermLabels::under`, which its callers are checked against). For an effect of the program's
//! own the types say enough: `Checker::check_later` sees to those.
//!
//! Routes and the layers around them meet in a `Router`, so a promote checks those
//! (`past_layer`). What none of this can follow, such as a function kept in a record, fails as the
//! program runs instead of going past the handler (`shadow-runtime/src/regions.rs`).

use crate::core::{children, eff_base, effect_info, effect_of_op, is_eff_param, is_effect_op, later_args, table_core, walk_expr};
use crate::typecheck::TypeEnv;
use shadow_core::ast::{Expr, ExprKind, Pat, TermDef, Type};
use shadow_core::error::Span;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// When a function runs that `name` keeps, to say so in an error.
pub fn when(name: &str) -> &'static str {
    match name.split_once('.') {
        Some(("Jobs", _)) => "a job runs on its own, after the code that queued it",
        Some(("Workflows", _)) => "a workflow runs on its own, after the code that started it",
        Some(("Route" | "Router", _)) => "a route's handlers, guards and layers run when a request comes in",
        Some(("Live", "app" | "appWith")) => "a live view runs its functions as people use the page",
        Some(("Sub", "task")) => "a task runs in the background, once the page is up",
        Some(("Response", "stream")) => "the body of a streamed answer runs once the answer is on its way",
        Some(("Response", "socket" | "binarySocket" | "socketWith" | "binarySocketWith")) => "a socket runs its functions as messages come in",
        _ => "it passes a function on that runs later",
    }
}

/// What a function is kept by.
#[derive(Clone, Debug, PartialEq)]
pub struct Keeper {
    /// `Response.stream`, or a definition that calls it.
    pub name: String,
    pub at: Option<Span>,
}

/// A handler around something that runs after it has ended.
#[derive(Debug)]
pub struct Outlived {
    /// The operation (`Db.put`) that it answers and that is performed later.
    pub op: String,
    pub by: Keeper,
    /// The definition whose handler it is, or None for a `handle` right here.
    pub whose: Option<String>,
    pub at: Option<Span>,
}

/// What code performs of built-in effects with no handler of its own around it, as operations
/// (`Db.put`), and which parameters of its definition it uses.
#[derive(Clone, Debug, Default)]
struct Does {
    /// While it runs.
    now: BTreeSet<String>,
    runs: BTreeSet<usize>,
    /// Once it has ended, by functions it leaves behind.
    later: BTreeMap<String, Keeper>,
    keeps: BTreeMap<usize, Keeper>,
}

/// What a definition does, for those that use it.
#[derive(Clone, Default, PartialEq)]
struct Known {
    now: BTreeSet<String>,
    later: BTreeSet<String>,
    keeps: BTreeSet<usize>,
}

impl Does {
    fn add(&mut self, other: Does) {
        self.now.extend(other.now);
        self.runs.extend(other.runs);
        for (op, by) in other.later {
            self.later.entry(op).or_insert(by);
        }
        for (p, by) in other.keeps {
            self.keeps.entry(p).or_insert(by);
        }
    }

    /// What a function does that is kept until the call has ended.
    fn put_off(mut self, by: &Keeper) -> Does {
        for op in std::mem::take(&mut self.now) {
            self.later.entry(op).or_insert_with(|| by.clone());
        }
        for p in std::mem::take(&mut self.runs) {
            self.keeps.entry(p).or_insert_with(|| by.clone());
        }
        self
    }

    fn known(self) -> Known {
        Known { now: self.now, later: self.later.into_keys().collect(), keeps: self.keeps.into_keys().collect() }
    }
}

/// Whether a handler with clauses for `ops` gets the operation `op`.
fn answers(ops: &BTreeSet<String>, op: &str) -> bool {
    let has = |op: &str| ops.contains(op);
    match op {
        "Table.update" => has("Db.read") || has("Db.write"),
        "Jobs.enqueue" | "Jobs.enqueueAt" | "Jobs.enqueueOnce" => has("Db.write"),
        _ => has(op) || table_core(op).is_some_and(has),
    }
}

/// The operations that a `handle` of a built-in effect answers. None for a handler of an effect
/// of the program's own.
fn answered(e: &ExprKind) -> Option<BTreeSet<String>> {
    match e {
        ExprKind::Handle { eff, ops, .. } if effect_info(eff).is_some() => Some(ops.iter().map(|c| format!("{eff}.{}", c.op)).collect()),
        _ => None,
    }
}

/// Whether a definition puts a handler of a built-in effect around anything, itself or by a
/// definition it uses (`def_of` finds that). Nothing else has to be followed, and `follow` goes
/// through all the code that such a definition reaches.
pub fn has_handlers(d: &TermDef, def_of: &dyn Fn(&Expr) -> Option<Arc<TermDef>>) -> bool {
    let mut any = false;
    walk_expr(&d.body, &mut |e| {
        any = any
            || match &e.k {
                ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => under(def_of(e).as_deref()).is_some(),
                k => answered(k).is_some(),
            }
    });
    any
}

/// The parameters that a definition runs under its own handlers, with the operations these answer.
fn under(d: Option<&TermDef>) -> Option<&[(u32, Vec<String>)]> {
    d?.labels.as_ref()?.under.as_deref()
}

/// The operations that a definition's own handlers answer around its parameter number `i`.
fn around(d: Option<&TermDef>, i: usize) -> Option<BTreeSet<String>> {
    under(d)?.iter().find(|(p, _)| *p as usize == i).map(|(_, ops)| ops.iter().cloned().collect())
}

/// Which of its parameters `d` runs under handlers of built-in effects of its own, and the first
/// handler around something that runs after it has ended.
pub fn follow(d: &TermDef, env: &dyn TypeEnv) -> (Vec<(u32, Vec<String>)>, Option<Outlived>) {
    let known = reached(&d.body, env);
    let mut w = Walk::new(env, &known, None, d);
    w.definition(d);
    (w.under.into_iter().map(|(p, ops)| (p, ops.into_iter().collect())).collect(), w.outlived)
}

/// An operation that a handler of the layer `layer` answers, and that is performed by a function
/// which `step` (what the layer passes a request on to, by hash) leaves behind once it has
/// answered. The handler has ended by then.
pub fn past_layer(layer: &TermDef, step: &str, env: &dyn TypeEnv) -> Option<String> {
    let ops = around(Some(layer), 1)?;
    let known = reached(&Expr::new(ExprKind::Ref { h: step.into(), d: None }), env);
    known.get(step)?.later.iter().find(|op| answers(&ops, op)).cloned()
}

/// The name that `known` has a definition under: its hash, or what it is called in the patch
/// being checked. `cycle` is the one whose code this is.
fn name_of(e: &Expr, cycle: Option<&str>, env: &dyn TypeEnv) -> Option<String> {
    match &e.k {
        ExprKind::Ref { h, .. } => Some(h.clone()),
        ExprKind::CRef { i, .. } => cycle.map(|c| format!("{c}.{i}")),
        ExprKind::BRef { name, .. } => Some(env.stored_hash(e).unwrap_or_else(|| format!("{IN_PATCH}{name}"))),
        _ => None,
    }
}

/// What the name of a definition starts with that has no hash yet. No hash does.
const IN_PATCH: &str = "in patch ";

thread_local! {
    /// What a stored definition does, by hash: a hash fixes the code, and all that it reaches.
    static KNOWN: RefCell<HashMap<String, Known>> = RefCell::new(HashMap::new());
}

/// Definitions that some code reaches, with what is known of each.
struct Reached<'a> {
    env: &'a dyn TypeEnv,
    found: Vec<Found>,
    /// Where in `found` each is, by name.
    number: HashMap<String, usize>,
    known: HashMap<String, Known>,
    /// Whether there was the code of all of them.
    all_read: bool,
}

struct Found {
    name: String,
    def: Arc<TermDef>,
    /// Those that use it, by number.
    users: BTreeSet<usize>,
}

impl Found {
    fn stored(&self) -> bool {
        !self.name.starts_with(IN_PATCH)
    }

    /// The hash of the cycle that it is part of.
    fn cycle(&self) -> Option<&str> {
        self.name.rsplit_once('.').filter(|_| self.stored()).map(|(c, _)| c)
    }
}

/// What every definition does that `code` reaches. They may call each other, so each starts out
/// doing nothing and gets more until there is nothing new.
fn reached(code: &Expr, env: &dyn TypeEnv) -> HashMap<String, Known> {
    const KNOWN_MAX: usize = 100_000;
    let mut r = Reached { env, found: Vec::new(), number: HashMap::new(), known: HashMap::new(), all_read: true };
    r.visit(code, None, None);
    let mut next = 0;
    while next < r.found.len() {
        let (def, cycle) = (r.found[next].def.clone(), r.found[next].cycle().map(String::from));
        r.visit(&def.body, cycle.as_deref(), Some(next));
        next += 1;
    }
    let Reached { found, mut known, all_read, .. } = r;
    // What was found last is used by what was found before, so it goes first.
    let mut due: BTreeSet<usize> = (0..found.len()).collect();
    while let Some(i) = due.pop_last() {
        let f = &found[i];
        let does = Walk::new(env, &known, f.cycle(), &f.def).definition(&f.def).known();
        if known.get(&f.name) != Some(&does) {
            known.insert(f.name.clone(), does);
            due.extend(&f.users);
        }
    }
    if all_read {
        KNOWN.with(|k| {
            let mut k = k.borrow_mut();
            if k.len() >= KNOWN_MAX {
                k.clear();
            }
            k.extend(found.iter().filter(|f| f.stored()).filter_map(|f| Some((f.name.clone(), known.get(&f.name)?.clone()))));
        });
    }
    known
}

impl Reached<'_> {
    /// Note every definition that this code of definition number `user` names.
    fn visit(&mut self, body: &Expr, cycle: Option<&str>, user: Option<usize>) {
        walk_expr(body, &mut |e| {
            let Some(name) = name_of(e, cycle, self.env) else { return };
            if self.known.contains_key(&name) {
                return;
            }
            let i = match self.number.get(&name) {
                Some(&i) => i,
                None => {
                    if let Some(does) = KNOWN.with(|k| k.borrow().get(&name).cloned()) {
                        self.known.insert(name, does);
                        return;
                    }
                    let member = Expr::new(ExprKind::Ref { h: name.clone(), d: None });
                    let e = if matches!(e.k, ExprKind::CRef { .. }) { &member } else { e };
                    let Some(def) = self.env.term_def(e) else {
                        // A table or an origin has no code.
                        self.all_read &= self.env.term_sig(e).is_ok();
                        return;
                    };
                    self.number.insert(name.clone(), self.found.len());
                    self.found.push(Found { name, def, users: BTreeSet::new() });
                    self.found.len() - 1
                }
            };
            self.found[i].users.extend(user);
        });
    }
}

/// The effects of a function type, or of the functions in a list or option.
fn effects_in(t: &Type) -> Option<&Vec<String>> {
    match t {
        Type::Fn { eff, .. } => Some(eff),
        Type::List { a } | Type::Option { a } => effects_in(a),
        _ => None,
    }
}

/// Whether an expression is a function by itself, so that naming it runs nothing.
fn is_function(e: &Expr) -> bool {
    matches!(
        e.k,
        ExprKind::Lam { .. } | ExprKind::Local { .. } | ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } | ExprKind::Builtin { .. }
    )
}

fn bind_count(p: &Pat) -> usize {
    match p {
        Pat::Bind { .. } => 1,
        Pat::Ctor { args, .. } => args.iter().map(bind_count).sum(),
        _ => 0,
    }
}

fn span_of(e: &Expr) -> Option<Span> {
    e.span.as_ref().map(|s| s.span())
}

/// A walk through the code of one definition. A function counts as run where its code is written
/// or its name is used, as if it were called right there.
struct Walk<'a> {
    env: &'a dyn TypeEnv,
    known: &'a HashMap<String, Known>,
    cycle: Option<&'a str>,
    params: &'a [Type],
    under: BTreeMap<u32, BTreeSet<String>>,
    outlived: Option<Outlived>,
}

impl<'a> Walk<'a> {
    fn new(env: &'a dyn TypeEnv, known: &'a HashMap<String, Known>, cycle: Option<&'a str>, d: &'a TermDef) -> Walk<'a> {
        let params = if let Type::Fn { params, .. } = &d.sig { &params[..] } else { &[] };
        Walk { env, known, cycle, params, under: BTreeMap::new(), outlived: None }
    }

    fn definition(&mut self, d: &TermDef) -> Does {
        let ExprKind::Lam { params, body } = &d.body.k else { return Does::default() };
        let param = |i: usize| Does { runs: self.params.get(i).and_then(effects_in).map(|_| i).into_iter().collect(), ..Default::default() };
        let mut locals: Vec<Does> = (0..params.len()).map(param).collect();
        self.of(body, &mut locals)
    }

    fn of(&mut self, e: &Expr, locals: &mut Vec<Does>) -> Does {
        match &e.k {
            ExprKind::Local { i } => locals.len().checked_sub(1 + *i as usize).map(|at| locals[at].clone()).unwrap_or_default(),
            ExprKind::Builtin { name, .. } => performs(name),
            ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => self.callee(e).0,
            ExprKind::Lam { params, body } => self.inside(body, locals, vec![Does::default(); params.len()]),
            ExprKind::Let { value, body, .. } => {
                let v = self.of(value, locals);
                // A function runs where its name is used.
                if is_function(value) {
                    return self.inside(body, locals, vec![v]);
                }
                let mut all = self.inside(body, locals, vec![Does::default()]);
                all.add(v);
                all
            }
            ExprKind::Match { scrut, cases, .. } => {
                let mut all = self.of(scrut, locals);
                for c in cases {
                    all.add(self.inside(&c.body, locals, vec![Does::default(); bind_count(&c.pat)]));
                }
                all
            }
            ExprKind::Handle { state, body, ops, ret, .. } => {
                let mut all = self.of(body, locals);
                if let Some(ops) = answered(&e.k) {
                    all = self.handled(all, &ops, None, span_of(e));
                }
                let kept = usize::from(state.is_some());
                if let Some(s) = state {
                    all.add(self.of(&s.init, locals));
                }
                for c in ops.iter().chain(ret.as_deref()) {
                    all.add(self.inside(&c.body, locals, vec![Does::default(); kept + c.names.len()]));
                }
                all
            }
            ExprKind::Call { f, args, .. } => match &f.k {
                ExprKind::Builtin { name, .. } => self.call_builtin(name, f, args, locals),
                ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => self.call_definition(f, args, locals),
                _ => self.each([&**f].into_iter().chain(args), locals),
            },
            _ => self.each(children(e), locals),
        }
    }

    fn each<'e>(&mut self, parts: impl IntoIterator<Item = &'e Expr>, locals: &mut Vec<Does>) -> Does {
        let mut all = Does::default();
        for x in parts {
            all.add(self.of(x, locals));
        }
        all
    }

    /// The body of something that binds more variables.
    fn inside(&mut self, body: &Expr, locals: &mut Vec<Does>, bound: Vec<Does>) -> Does {
        let n = locals.len();
        locals.extend(bound);
        let does = self.of(body, locals);
        locals.truncate(n);
        does
    }

    fn call_builtin(&mut self, name: &str, f: &Expr, args: &[Expr], locals: &mut Vec<Does>) -> Does {
        let mut all = performs(name);
        let later = later_args(name);
        let by = Keeper { name: name.to_string(), at: span_of(f) };
        // A job, a workflow or what a router calls runs on its own. A handler around the call that
        // starts it is not meant for it.
        let apart = matches!(name.split('.').next(), Some("Jobs" | "Workflows" | "Route" | "Router"));
        for (i, a) in args.iter().enumerate() {
            let kept = later.contains(&i);
            if !(apart && (kept || is_function(a))) {
                let does = self.of(a, locals);
                all.add(if kept { does.put_off(&by) } else { does });
            }
        }
        all
    }

    fn call_definition(&mut self, f: &Expr, args: &[Expr], locals: &mut Vec<Does>) -> Does {
        let (mut all, keeps) = self.callee(f);
        let def = self.env.term_def(f);
        let by = self.keeper(f);
        for (i, a) in args.iter().enumerate() {
            let mut arg = self.of(a, locals);
            if let Some(ops) = around(def.as_deref(), i) {
                arg = self.handled(arg, &ops, Some(by.name.clone()), span_of(f));
            }
            all.add(if keeps.contains(&i) { arg.put_off(&by) } else { arg });
        }
        all
    }

    /// What a definition does that is named here, and which of its parameters it keeps for later.
    fn callee(&self, e: &Expr) -> (Does, BTreeSet<usize>) {
        let Some(does) = name_of(e, self.cycle, self.env).and_then(|n| self.known.get(&n)) else { return Default::default() };
        let later = does.later.iter().map(|op| (op.clone(), self.keeper(e))).collect();
        (Does { now: does.now.clone(), later, ..Default::default() }, does.keeps.clone())
    }

    fn keeper(&self, e: &Expr) -> Keeper {
        Keeper { name: self.env.term_name(e).unwrap_or_else(|| "this function".into()), at: span_of(e) }
    }

    /// `x` with a handler around it that answers `ops`: that of the definition `whose`, or a
    /// `handle` right here.
    fn handled(&mut self, mut x: Does, ops: &BTreeSet<String>, whose: Option<String>, at: Option<Span>) -> Does {
        // A function that is given to this definition may perform what its type says, and with an
        // effect parameter that is anything.
        let given = |p: usize| {
            let eff = self.params.get(p).and_then(effects_in)?;
            ops.iter().find(|op| eff.iter().any(|e| is_eff_param(e) || eff_base(e) == effect_of_op(op)))
        };
        let late = x.later.iter().find(|(op, _)| answers(ops, op));
        if let Some((op, by)) = late.or_else(|| x.keeps.iter().find_map(|(p, by)| Some((given(*p)?, by)))) {
            self.outlived.get_or_insert_with(|| Outlived { op: op.clone(), by: by.clone(), whose, at });
        }
        for p in &x.runs {
            self.under.entry(*p as u32).or_default().extend(ops.iter().cloned());
        }
        x.now.retain(|op| !answers(ops, op));
        x
    }
}

/// What a built-in function performs itself.
fn performs(name: &str) -> Does {
    Does { now: is_effect_op(name).then(|| name.to_string()).into_iter().collect(), ..Default::default() }
}
