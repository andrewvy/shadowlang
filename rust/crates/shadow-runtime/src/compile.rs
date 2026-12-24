//! Tier 1 of docs/compiling.md: each definition, by hash, compiled once to a small register
//! bytecode and kept for the life of the process.
//!
//! A definition's hash fixes its code and everything it calls, so compiled code never goes
//! stale: the cache is keyed by hash alone (one compiler per binary). The bytecode takes the
//! evaluator's exact steps: the same values and errors, the same effect calls in the same order,
//! and the same fuel, because both charge one step per operation of the canonical bytecode
//! (`eval::costs_fuel`), charged where the operation starts.
//!
//! What it changes is how a step is taken: locals live in numbered registers instead of a linked
//! environment, calls go straight to their callee (a jet, compiled code, or a remembered constant)
//! without a lookup by name, constructor names are shared instead of allocated, arguments move
//! instead of being copied, a call in tail position reuses its frame, and runs of operations that
//! can neither fail nor do anything (building a record, reading a field) take their fuel in one
//! subtraction: failing before the run or partway through it cannot be told apart.
//!
//! Nodes the compiler doesn't handle yet run on the evaluator (`Ins::Tree`), with an environment
//! built from the registers, so every definition compiles and the two mix freely: a closure
//! made by one is called by the other.

use crate::eval::{Ctl, R, Runtime, fail, lit, lit_eq};
use crate::value::*;
use shadow_core::ast::{Def, Expr, ExprKind, Pat};
use shadow_core::trace::{Trace, address};
use shadow_lang::core::calls_origin;
use shadow_lang::regions::Edge;
use shadow_lang::resolve::js_cmp;
use std::collections::HashMap;
use std::mem::MaybeUninit;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, OnceLock, RwLock};

pub(crate) type Reg = u32;

/// Where a local lives: a register of this frame, or a value the closure captured.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Loc {
    Reg(Reg),
    Cap(u32),
}

#[derive(Clone, Debug)]
pub(crate) enum Ins {
    /// A `handle`: `node` is the expression with every local in scope (its clauses run on the
    /// evaluator there), `init` the register holding its state's first value, `body` the lambda
    /// slot holding its body's code.
    Handle {
        dst: Reg,
        init: Reg,
        node: u32,
        body: u32,
    },
    /// Take `n` steps of fuel.
    Fuel(u32),
    Const {
        dst: Reg,
        k: u32,
    },
    Move {
        dst: Reg,
        src: Reg,
    },
    Cap {
        dst: Reg,
        k: u32,
    },
    /// Dictionary `i` of the running definition.
    Dict {
        dst: Reg,
        i: u32,
    },
    /// Call definition `callees[callee]` with registers args..args+n (moved out).
    CallDef {
        dst: Reg,
        callee: u32,
        args: Reg,
        n: u32,
        tail: bool,
    },
    CallBuiltin {
        dst: Reg,
        name: u32,
        args: Reg,
        n: u32,
    },
    /// The origin in register r, for a call that may reach it only at a public address.
    Public {
        r: Reg,
    },
    /// A two-argument operator (`+`, `<`, `==`, ..) on registers a and b: Ints inline, anything
    /// else as the builtin answers it.
    Op2 {
        dst: Reg,
        op: Op2,
        a: Src,
        b: Src,
    },
    /// A comparison of registers a and b by the dictionary `dictexprs[d]`, their Eq or Order.
    Compare {
        d: u16,
        dst: Reg,
        op: Op2,
        a: Src,
        b: Src,
    },
    /// `if a op b`: jump to `to` unless the comparison holds (no Bool is stored).
    JumpIfNotOp {
        op: Op2,
        a: Src,
        b: Src,
        to: u32,
    },
    /// `Fuel(fuel)` and the Op2 right after it, in one dispatch; then skips that Op2 (which
    /// stays for anything that jumps straight to it). Made by `fuse`.
    FuelOp2 {
        fuel: u16,
        dst: Reg,
        op: Op2,
        a: Src,
        b: Src,
    },
    /// `Fuel(fuel)` and the JumpIfNotOp right after it, in one dispatch (see FuelOp2).
    FuelJumpIfNotOp {
        fuel: u16,
        op: Op2,
        a: Src,
        b: Src,
        to: u32,
    },
    CallValue {
        dst: Reg,
        f: Reg,
        args: Reg,
        n: u32,
        tail: bool,
    },
    Jump {
        to: u32,
    },
    JumpIfNot {
        c: Reg,
        to: u32,
    },
    JumpIf {
        c: Reg,
        to: u32,
    },
    Closure {
        dst: Reg,
        lam: u32,
    },
    Record {
        dst: Reg,
        shape: u32,
        args: Reg,
    },
    Field {
        dst: Reg,
        src: Reg,
        name: u32,
    },
    Ctor {
        dst: Reg,
        name: u32,
        args: Reg,
        n: u32,
    },
    List {
        dst: Reg,
        args: Reg,
        n: u32,
    },
    /// `e?`: unwrap Ok/Some into dst, or return the value from the function.
    Try {
        dst: Reg,
        src: Reg,
    },
    Hole {
        name: u32,
    },
    /// Go on if `r` is the constructor `names[name]`, else jump to `fail`.
    TestCtor {
        r: Reg,
        name: u32,
        fail: u32,
    },
    TestLit {
        r: Reg,
        lit: u32,
        fail: u32,
    },
    /// Argument `i` of the constructor value in `r` (Unit if it has none).
    Arg {
        dst: Reg,
        r: Reg,
        i: u32,
    },
    NoMatch,
    /// A function value with dictionaries for its bounds: definition `name` (a hash) or builtin.
    FnDicts {
        dst: Reg,
        name: u32,
        dicts: u32,
        builtin: bool,
    },
    /// Method `name` of the dictionary `dictexprs[d]`.
    Method {
        dst: Reg,
        name: u32,
        d: u32,
    },
    /// A dictionary (`dictexprs[d]`, a structural one or an impl) as a value.
    DictOf {
        dst: Reg,
        d: u32,
    },
    /// Evaluate `trees[node]` with the evaluator.
    Tree {
        dst: Reg,
        node: u32,
    },
    Ret {
        src: Reg,
    },
}

/// An operand read in place: a register, or a constant of the code.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Src {
    R(Reg),
    K(u32),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Op2 {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl Op2 {
    fn of(name: &str) -> Option<Op2> {
        Some(match name {
            "+" => Op2::Add,
            "-" => Op2::Sub,
            "*" => Op2::Mul,
            "/" => Op2::Div,
            "%" => Op2::Rem,
            "<" => Op2::Lt,
            "<=" => Op2::Le,
            ">" => Op2::Gt,
            ">=" => Op2::Ge,
            "==" => Op2::Eq,
            "!=" => Op2::Ne,
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Op2::Add => "+",
            Op2::Sub => "-",
            Op2::Mul => "*",
            Op2::Div => "/",
            Op2::Rem => "%",
            Op2::Lt => "<",
            Op2::Le => "<=",
            Op2::Gt => ">",
            Op2::Ge => ">=",
            Op2::Eq => "==",
            Op2::Ne => "!=",
        }
    }
    /// Both Ints: the answer here; overflow and division by zero go the builtin's way.
    #[inline]
    fn compares(self) -> bool {
        matches!(self, Op2::Lt | Op2::Le | Op2::Gt | Op2::Ge | Op2::Eq | Op2::Ne)
    }

    /// A comparison of two Ints (only for `compares`).
    fn holds(self, x: i64, y: i64) -> bool {
        match self {
            Op2::Lt => x < y,
            Op2::Le => x <= y,
            Op2::Gt => x > y,
            Op2::Ge => x >= y,
            Op2::Eq => x == y,
            _ => x != y,
        }
    }

    fn ints(self, x: i64, y: i64) -> Option<Value> {
        Some(match self {
            Op2::Add => Value::Int(x.checked_add(y)?),
            Op2::Sub => Value::Int(x.checked_sub(y)?),
            Op2::Mul => Value::Int(x.checked_mul(y)?),
            Op2::Div if y != 0 => Value::Int(x.checked_div(y)?),
            Op2::Rem if y != 0 => Value::Int(x.checked_rem(y)?),
            Op2::Div | Op2::Rem => return None,
            Op2::Lt => Value::Bool(x < y),
            Op2::Le => Value::Bool(x <= y),
            Op2::Gt => Value::Bool(x > y),
            Op2::Ge => Value::Bool(x >= y),
            Op2::Eq => Value::Bool(x == y),
            Op2::Ne => Value::Bool(x != y),
        })
    }
}

/// A lambda inside compiled code: its own code, and where the values it captures live.
pub(crate) struct Lam {
    pub code: Arc<Code>,
    pub caps: Vec<Loc>,
    pub expr: ExprRef,
}

/// An expression left to the evaluator, with every local in scope (outermost first).
pub(crate) struct TreeNode {
    pub expr: ExprRef,
    pub env: Vec<Loc>,
}

/// What a call to a definition runs, found on its first call.
#[derive(Clone)]
pub(crate) enum Target {
    Jet(crate::jets::Jet),
    Code(Arc<Code>, Kind),
    /// Anything else (a mismatch in arguments, not a function, not loaded): the evaluator's
    /// general path, which also gives the same error.
    General,
}

/// What a call to a definition takes besides running its code.
#[derive(Clone)]
pub(crate) enum Kind {
    Plain,
    /// Pure and takes nothing: computed once.
    Constant,
    /// Its handlers must not reach the functions it is given (regions.rs).
    Edge(Arc<Edge>),
}

pub(crate) struct Callee {
    pub h: String,
    pub target: OnceLock<Target>,
}

pub struct Code {
    pub(crate) ins: Vec<Ins>,
    /// The address of the expression in `owner` that each instruction is for, which says where an
    /// error comes from.
    at: Arc<[usize]>,
    pub(crate) nregs: u32,
    pub(crate) nparams: u32,
    pub(crate) consts: Vec<Value>,
    pub(crate) names: Vec<Str>,
    /// For each name, what answers the builtin once a call has found out (only CallBuiltin uses
    /// this), so later calls go straight there.
    pub(crate) known: Vec<OnceLock<crate::builtins::Answers>>,
    /// For each name, the record shape a Field instruction last found it in and its position
    /// there, so the next record of that shape skips the search. Only a hint: a hit is checked
    /// against the name at that position, so a reused address can't give a wrong field.
    pub(crate) slots: Vec<FieldSlot>,
    pub(crate) lits: Vec<serde_json::Value>,
    pub(crate) shapes: Vec<Arc<[String]>>,
    pub(crate) callees: Vec<Callee>,
    pub(crate) lams: Vec<Lam>,
    pub(crate) trees: Vec<TreeNode>,
    /// Dictionary expressions (they name no locals), and lists of them.
    pub(crate) dictexprs: Vec<ExprRef>,
    pub(crate) dictlists: Vec<Vec<ExprRef>>,
    /// The definition the code belongs to (keeps its nodes alive) and its cycle's hash.
    pub(crate) owner: Arc<Def>,
    pub(crate) comp: Str,
    /// The body of a `handle`, run as its own code: `?` inside it returns from the enclosing
    /// function, so an early return passes through instead of ending here.
    pub(crate) thunk: bool,
    /// For a lambda: which of the locals around it each of its captured values is (by de Bruijn
    /// index there).
    pub(crate) around: Vec<u32>,
}

impl Code {
    /// Whether every register, constant, jump target and table slot an instruction names is in
    /// range. `exec` reads registers without bounds checks, so code that fails this never runs.
    fn verify(&self) -> bool {
        let n = self.nregs;
        let r = |x: Reg| x < n;
        let span = |b: Reg, k: u32| b.checked_add(k).is_some_and(|e| e <= n);
        let src = |x: Src| match x {
            Src::R(x) => x < n,
            Src::K(k) => (k as usize) < self.consts.len(),
        };
        let to = |t: u32| (t as usize) < self.ins.len();
        let loc = |l: &Loc| match *l {
            Loc::Reg(x) => x < n,
            Loc::Cap(_) => true,
        };
        if self.nparams > n || self.at.len() != self.ins.len() || !matches!(self.ins.last(), Some(Ins::Ret { .. })) {
            return false;
        }
        let tree_ok = |node: u32| self.trees.get(node as usize).is_some_and(|t| t.env.iter().all(loc));
        let lam_ok = |l: u32| self.lams.get(l as usize).is_some_and(|l| l.caps.iter().all(loc));
        let next_ok = |i: usize| matches!(self.ins.get(i + 1), Some(Ins::Op2 { .. } | Ins::JumpIfNotOp { .. })) && i + 2 < self.ins.len();
        self.ins.iter().enumerate().all(|(at, i)| match *i {
            Ins::Handle { dst, init, node, body } => r(dst) && r(init) && tree_ok(node) && lam_ok(body),
            Ins::Fuel(_) | Ins::NoMatch => true,
            Ins::Const { dst, k } => r(dst) && (k as usize) < self.consts.len(),
            Ins::Move { dst, src } => r(dst) && r(src),
            Ins::Cap { dst, .. } | Ins::Dict { dst, .. } => r(dst),
            Ins::CallDef { dst, callee, args, n: k, .. } => r(dst) && span(args, k) && (callee as usize) < self.callees.len(),
            Ins::CallBuiltin { dst, name, args, n: k } => r(dst) && span(args, k) && (name as usize) < self.names.len(),
            Ins::Public { r: x } => r(x),
            Ins::Op2 { dst, a, b, .. } => r(dst) && src(a) && src(b),
            Ins::Compare { dst, a, b, d, .. } => r(dst) && src(a) && src(b) && (d as usize) < self.dictexprs.len(),
            Ins::JumpIfNotOp { a, b, to: t, .. } => src(a) && src(b) && to(t),
            Ins::FuelOp2 { dst, a, b, .. } => r(dst) && src(a) && src(b) && next_ok(at),
            Ins::FuelJumpIfNotOp { a, b, to: t, .. } => src(a) && src(b) && to(t) && next_ok(at),
            Ins::CallValue { dst, f, args, n: k, .. } => r(dst) && r(f) && span(args, k),
            Ins::Jump { to: t } => to(t),
            Ins::JumpIfNot { c, to: t } | Ins::JumpIf { c, to: t } => r(c) && to(t),
            Ins::Closure { dst, lam } => r(dst) && lam_ok(lam),
            Ins::Record { dst, shape, args } => r(dst) && self.shapes.get(shape as usize).is_some_and(|sh| span(args, sh.len() as u32)),
            Ins::Field { dst, src, name } => r(dst) && r(src) && (name as usize) < self.names.len(),
            Ins::Ctor { dst, name, args, n: k } => r(dst) && span(args, k) && (name as usize) < self.names.len(),
            Ins::List { dst, args, n: k } => r(dst) && span(args, k),
            Ins::Try { dst, src } => r(dst) && r(src),
            Ins::Hole { name } => (name as usize) < self.names.len(),
            Ins::TestCtor { r: x, name, fail } => r(x) && (name as usize) < self.names.len() && to(fail),
            Ins::TestLit { r: x, lit, fail } => r(x) && (lit as usize) < self.lits.len() && to(fail),
            Ins::Arg { dst, r: x, .. } => r(dst) && r(x),
            Ins::FnDicts { dst, name, dicts, .. } => r(dst) && (name as usize) < self.names.len() && (dicts as usize) < self.dictlists.len(),
            Ins::Method { dst, name, d } => r(dst) && (name as usize) < self.names.len() && (d as usize) < self.dictexprs.len(),
            Ins::DictOf { dst, d } => r(dst) && (d as usize) < self.dictexprs.len(),
            Ins::Tree { dst, node } => r(dst) && tree_ok(node),
            Ins::Ret { src } => r(src),
        })
    }

    /// The instructions, one per line (for tests and profiling).
    pub fn dump(&self) -> String {
        let mut out: String = self.ins.iter().enumerate().map(|(i, x)| format!("{i:3} {x:?}\n")).collect();
        for (i, l) in self.lams.iter().enumerate() {
            out += &format!("lambda {i}:\n{}", l.code.dump());
        }
        out
    }

    /// How many instructions, and how many of them run on the evaluator (for tests and stats).
    pub fn stats(&self) -> (usize, usize) {
        let mut n = self.ins.len();
        let mut t = self.trees.len();
        for l in &self.lams {
            let (a, b) = l.code.stats();
            n += a;
            t += b;
        }
        (n, t)
    }
}

// ---------- the cache ----------

fn cache() -> &'static RwLock<HashMap<String, Arc<Code>>> {
    static C: OnceLock<RwLock<HashMap<String, Arc<Code>>>> = OnceLock::new();
    C.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Most definitions kept compiled; past it the cache starts over (a rare, cheap event).
const CACHE_MAX: usize = 100_000;
/// Most compiled calls in progress at once (decision D5). Fixed, so a program fails or succeeds
/// the same way on every machine; tail calls reuse their frame and don't count. A compiled call
/// takes about 1.5 KB of stack, so 20,000 use about 30 MB of a server coroutine's 64 MB and leave
/// room for builtins, jets and evaluator fallbacks in between.
pub const MAX_CALL_DEPTH: u32 = 20_000;

/// The compiled code of definition `h` (`d` is its definition) for this thread, compiling it on
/// first use.  None if it isn't a function whose body is a lambda.
///
/// Code is compiled once per process into a shared template, and each thread runs its own copy
/// (`Code::fork`). Calls clone `Arc`s of the code they run and constructors clone its names, so
/// with one copy for all threads every call would write to the same reference counts and the
/// cores would fight over those cache lines: four threads ran `fib` four to seven times slower
/// than one. With a copy per thread they run as fast as one.
pub(crate) fn code_for(h: &str, d: &Arc<Def>) -> Option<Arc<Code>> {
    thread_local! {
        static MINE: std::cell::RefCell<HashMap<String, Arc<Code>>> = std::cell::RefCell::new(HashMap::new());
    }
    if let Some(c) = MINE.with(|m| m.borrow().get(h).cloned()) {
        return Some(c);
    }
    let mine = Arc::new(template(h, d)?.fork());
    MINE.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() >= CACHE_MAX {
            m.clear();
        }
        m.insert(h.to_string(), mine.clone());
    });
    Some(mine)
}

/// The shared compiled template of `h`, compiling it the first time any thread asks.
fn template(h: &str, d: &Arc<Def>) -> Option<Arc<Code>> {
    if let Some(c) = cache().read().unwrap().get(h) {
        return Some(c.clone());
    }
    let t = d.as_term()?;
    let comp: Str = match h.rfind('.') {
        Some(i) => Arc::from(&h[..i]),
        None => Arc::from(h),
    };
    let code = Arc::new(compile_lam(&t.body, d, &comp, Vec::new())?.0);
    let mut c = cache().write().unwrap();
    if c.len() >= CACHE_MAX {
        c.clear();
    }
    Some(c.entry(h.to_string()).or_insert(code).clone())
}

impl Code {
    /// A copy that shares no reference counts the running code touches: fresh names and
    /// constants, callees resolved again on this thread, lambdas copied too. Definition nodes
    /// (`owner` and the evaluator fallbacks) stay shared; they are only read.
    fn fork(&self) -> Code {
        fn fresh(v: &Value) -> Value {
            match v {
                Value::Text(t) => Value::Text(Text::new(t)),
                Value::Mk(t) => Value::Mk(Arc::from(&**t)),
                Value::Fn(f) => Value::Fn(Arc::new(FnVal { h: f.h.clone(), dicts: f.dicts.as_ref().map(|d| d.iter().map(fresh).collect()) })),
                Value::Builtin(b) => {
                    Value::Builtin(Arc::new(BuiltinVal { name: b.name.clone(), dicts: b.dicts.as_ref().map(|d| d.iter().map(fresh).collect()) }))
                }
                Value::Op(o) => Value::Op(Arc::new(OpVal { eff: o.eff.clone(), op: o.op.clone() })),
                other => other.clone(),
            }
        }
        Code {
            ins: self.ins.clone(),
            at: self.at.clone(),
            nregs: self.nregs,
            nparams: self.nparams,
            consts: self.consts.iter().map(fresh).collect(),
            names: self.names.iter().map(|n| Arc::from(&**n)).collect(),
            known: self.names.iter().map(|_| OnceLock::new()).collect(),
            slots: self.names.iter().map(|_| FieldSlot::default()).collect(),
            lits: self.lits.clone(),
            shapes: self.shapes.clone(),
            callees: self.callees.iter().map(|c| Callee { h: c.h.clone(), target: OnceLock::new() }).collect(),
            lams: self.lams.iter().map(|l| Lam { code: Arc::new(l.code.fork()), caps: l.caps.clone(), expr: l.expr.clone() }).collect(),
            trees: self.trees.iter().map(|t| TreeNode { expr: t.expr.clone(), env: t.env.clone() }).collect(),
            dictexprs: self.dictexprs.clone(),
            dictlists: self.dictlists.clone(),
            owner: self.owner.clone(),
            comp: Arc::from(&*self.comp),
            thunk: self.thunk,
            around: self.around.clone(),
        }
    }
}

/// Fold each `Fuel` that comes right before an operator or a comparison jump into it, so the
/// pair takes one dispatch. The same steps are charged at the same point, so fuel and errors
/// stay exactly as they were; the second instruction stays in place for jumps that land on it.
fn fuse(ins: &mut [Ins], at: &mut [usize]) {
    for i in 0..ins.len().saturating_sub(2) {
        let Ins::Fuel(n) = ins[i] else { continue };
        let Ok(fuel) = u16::try_from(n) else { continue };
        ins[i] = match ins[i + 1] {
            Ins::Op2 { dst, op, a, b } => Ins::FuelOp2 { fuel, dst, op, a, b },
            Ins::JumpIfNotOp { op, a, b, to } => Ins::FuelJumpIfNotOp { fuel, op, a, b, to },
            _ => continue,
        };
        at[i] = at[i + 1];
    }
    // A jump to a return returns at once, and a move into the register that the next
    // instruction returns returns its source. Neither skips a Fuel instruction, so fuel is the
    // same.
    for i in 0..ins.len() {
        if let Ins::Jump { to } = ins[i]
            && let Some(&Ins::Ret { src }) = ins.get(to as usize)
        {
            ins[i] = Ins::Ret { src };
        }
    }
    for i in 0..ins.len().saturating_sub(1) {
        if let (&Ins::Move { dst, src }, &Ins::Ret { src: r }) = (&ins[i], &ins[i + 1])
            && dst == r
        {
            ins[i] = Ins::Ret { src };
        }
    }
}

static UNVERIFIED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many functions the compiler produced code for that failed `verify` (and so run on the
/// evaluator). Always 0 unless the compiler has a bug; tests check it.
pub fn unverified() -> usize {
    UNVERIFIED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether runs use compiled code unless told otherwise (`SHADOW_COMPILE`).
pub fn enabled() -> bool {
    crate::eval::compile_default()
}

/// How many definitions are compiled in this process.
pub fn compiled_count() -> usize {
    cache().read().unwrap().len()
}

/// The compiled code of a definition, for tests and `shadow compile --stats`.
/// Compiles into the shared template only; each thread makes its own copy on first use.
pub fn compile_def(h: &str, d: &Arc<Def>) -> Option<Arc<Code>> {
    template(h, d)
}

// ---------- the compiler ----------

struct Ctx<'a> {
    owner: &'a Arc<Def>,
    comp: &'a Str,
    ins: Vec<Ins>,
    /// `Code::at`, and the expression that is being compiled.
    at: Vec<usize>,
    now: usize,
    consts: Vec<Value>,
    names: Vec<Str>,
    name_ix: HashMap<String, u32>,
    lits: Vec<serde_json::Value>,
    shapes: Vec<Arc<[String]>>,
    callees: Vec<Callee>,
    callee_ix: HashMap<String, u32>,
    lams: Vec<Lam>,
    trees: Vec<TreeNode>,
    dictexprs: Vec<ExprRef>,
    dictlists: Vec<Vec<ExprRef>>,
    /// Locals of this function, outermost first (de Bruijn 0 = last).
    scope: Vec<Loc>,
    /// The enclosing function's locals where this lambda was made (outermost first).
    outer: Vec<Loc>,
    /// Captured: index into `outer`, in capture order.
    caps: Vec<usize>,
    cap_ix: HashMap<usize, u32>,
    next: Reg,
    max: Reg,
    /// The last Fuel instruction, while only infallible instructions follow it.
    open_fuel: Option<usize>,
}

fn compile_lam(lam: &Expr, owner: &Arc<Def>, comp: &Str, outer: Vec<Loc>) -> Option<(Code, Vec<usize>)> {
    let ExprKind::Lam { params, body } = &lam.k else { return None };
    compile_body(params.len() as u32, body, owner, comp, outer, false)
}

/// Code for `body` with `n` parameters; `thunk`: a `handle` body (see `Code::thunk`). None if
/// the code fails `verify` (a compiler bug; the evaluator runs it instead).
fn compile_body(n: u32, body: &Expr, owner: &Arc<Def>, comp: &Str, outer: Vec<Loc>, thunk: bool) -> Option<(Code, Vec<usize>)> {
    let mut cx = Ctx {
        owner,
        comp,
        ins: Vec::new(),
        at: Vec::new(),
        now: address(body),
        consts: Vec::new(),
        names: Vec::new(),
        name_ix: HashMap::new(),
        lits: Vec::new(),
        shapes: Vec::new(),
        callees: Vec::new(),
        callee_ix: HashMap::new(),
        lams: Vec::new(),
        trees: Vec::new(),
        dictexprs: Vec::new(),
        dictlists: Vec::new(),
        scope: (0..n).map(Loc::Reg).collect(),
        outer,
        caps: Vec::new(),
        cap_ix: HashMap::new(),
        next: n,
        max: n,
        open_fuel: None,
    };
    let dst = cx.reg();
    cx.expr(body, dst, true);
    cx.emit(Ins::Ret { src: dst });
    fuse(&mut cx.ins, &mut cx.at);
    let caps = cx.caps;
    let around = caps.iter().map(|&at| (cx.outer.len() - 1 - at) as u32).collect();
    let code = Code {
        ins: cx.ins,
        at: cx.at.into(),
        nregs: cx.max,
        nparams: n,
        consts: cx.consts,
        known: cx.names.iter().map(|_| OnceLock::new()).collect(),
        slots: cx.names.iter().map(|_| FieldSlot::default()).collect(),
        names: cx.names,
        lits: cx.lits,
        shapes: cx.shapes,
        callees: cx.callees,
        lams: cx.lams,
        trees: cx.trees,
        dictexprs: cx.dictexprs,
        dictlists: cx.dictlists,
        owner: owner.clone(),
        comp: comp.clone(),
        thunk,
        around,
    };
    if !code.verify() {
        debug_assert!(false, "compiled code failed verification:\n{}", code.dump());
        UNVERIFIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return None;
    }
    Some((code, caps))
}

impl<'a> Ctx<'a> {
    fn reg(&mut self) -> Reg {
        let r = self.next;
        self.next += 1;
        self.max = self.max.max(self.next);
        r
    }

    fn regs(&mut self, n: u32) -> Reg {
        let r = self.next;
        self.next += n;
        self.max = self.max.max(self.next);
        r
    }

    fn here(&self) -> u32 {
        self.ins.len() as u32
    }

    /// A jump target is here: control can arrive from elsewhere, so fuel can't merge across it.
    fn label(&mut self) -> u32 {
        self.open_fuel = None;
        self.here()
    }

    fn emit(&mut self, i: Ins) {
        let keeps_open = matches!(
            i,
            Ins::Const { .. }
                | Ins::Move { .. }
                | Ins::Cap { .. }
                | Ins::Dict { .. }
                | Ins::Closure { .. }
                | Ins::Record { .. }
                | Ins::Field { .. }
                | Ins::Ctor { .. }
                | Ins::List { .. }
                | Ins::Arg { .. }
        );
        if let Ins::Fuel(n) = i {
            if let Some(at) = self.open_fuel
                && let Ins::Fuel(m) = &mut self.ins[at]
            {
                *m += n;
                return;
            }
            self.open_fuel = Some(self.ins.len());
        } else if !keeps_open {
            self.open_fuel = None;
        }
        self.ins.push(i);
        self.at.push(self.now);
    }

    /// Take back the step just charged for a node that goes to the evaluator after all.
    fn retract_fuel(&mut self) {
        if let Some(at) = self.open_fuel
            && let Ins::Fuel(m) = &mut self.ins[at]
        {
            *m -= 1;
        }
    }

    fn patch(&mut self, at: usize, to: u32) {
        match &mut self.ins[at] {
            Ins::Jump { to: t }
            | Ins::JumpIfNot { to: t, .. }
            | Ins::JumpIfNotOp { to: t, .. }
            | Ins::JumpIf { to: t, .. }
            | Ins::TestCtor { fail: t, .. }
            | Ins::TestLit { fail: t, .. } => *t = to,
            _ => {}
        }
    }

    fn konst(&mut self, v: Value) -> u32 {
        self.consts.push(v);
        (self.consts.len() - 1) as u32
    }

    fn name(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.name_ix.get(s) {
            return i;
        }
        self.names.push(Arc::from(s));
        let i = (self.names.len() - 1) as u32;
        self.name_ix.insert(s.to_string(), i);
        i
    }

    fn callee(&mut self, h: &str) -> u32 {
        if let Some(&i) = self.callee_ix.get(h) {
            return i;
        }
        self.callees.push(Callee { h: h.to_string(), target: OnceLock::new() });
        let i = (self.callees.len() - 1) as u32;
        self.callee_ix.insert(h.to_string(), i);
        i
    }

    /// Where de Bruijn index `i` lives, capturing it from the enclosing function if needed.
    fn local(&mut self, i: u32) -> Loc {
        let i = i as usize;
        if i < self.scope.len() {
            return self.scope[self.scope.len() - 1 - i];
        }
        let j = i - self.scope.len();
        if j >= self.outer.len() {
            // Past every binder: the evaluator reads Unit here. Capture nothing; a fresh
            // register holds Unit.
            let r = self.reg();
            return Loc::Reg(r);
        }
        let at = self.outer.len() - 1 - j;
        if let Some(&k) = self.cap_ix.get(&at) {
            return Loc::Cap(k);
        }
        self.caps.push(at);
        let k = (self.caps.len() - 1) as u32;
        self.cap_ix.insert(at, k);
        Loc::Cap(k)
    }

    /// Every local in scope, outermost first (for a lambda, the enclosing ones too).
    fn all_locals(&mut self) -> Vec<Loc> {
        let total = self.scope.len() + self.outer.len();
        (0..total as u32).rev().map(|i| self.local(i)).collect()
    }

    fn load(&mut self, loc: Loc, dst: Reg) {
        match loc {
            Loc::Reg(r) if r == dst => {}
            Loc::Reg(r) => self.emit(Ins::Move { dst, src: r }),
            Loc::Cap(k) => self.emit(Ins::Cap { dst, k }),
        }
    }

    fn tree(&mut self, e: &Expr, dst: Reg) {
        let env = self.all_locals();
        self.trees.push(TreeNode { expr: ExprRef::new(self.owner, e), env });
        let node = (self.trees.len() - 1) as u32;
        self.emit(Ins::Tree { dst, node });
    }

    /// Compile `args` into consecutive registers; returns the first.
    fn args(&mut self, args: &[Expr]) -> Reg {
        let base = self.regs(args.len() as u32);
        for (i, a) in args.iter().enumerate() {
            let save = self.next;
            self.expr(a, base + i as u32, false);
            self.next = save;
        }
        base
    }

    /// Compile `e` so its value ends up in `dst`. `tail`: its value is the function's result.
    fn expr(&mut self, e: &Expr, dst: Reg, tail: bool) {
        let around = std::mem::replace(&mut self.now, address(e));
        self.node(e, dst, tail);
        self.now = around;
    }

    fn node(&mut self, e: &Expr, dst: Reg, tail: bool) {
        // Every operation charges its step where it starts, as the evaluator does.
        if crate::eval::costs_fuel(&e.k) && !matches!(e.k, ExprKind::Resume { .. } | ExprKind::BRef { .. } | ExprKind::Method { d: None, .. }) {
            self.emit(Ins::Fuel(1));
        }
        let save = self.next;
        match &e.k {
            ExprKind::Lit { v, .. } => {
                let k = self.konst(lit(v));
                self.emit(Ins::Const { dst, k });
            }
            ExprKind::FieldPath { names } => {
                let k = self.konst(crate::eval::path_value(names));
                self.emit(Ins::Const { dst, k });
            }
            ExprKind::Local { i } => {
                let loc = self.local(*i);
                self.load(loc, dst);
            }
            ExprKind::Ref { h, d: None } => {
                let k = self.konst(Value::fn_ref(h.clone()));
                self.emit(Ins::Const { dst, k });
            }
            ExprKind::CRef { i, d: None } => {
                let k = self.konst(Value::fn_ref(format!("{}.{i}", self.comp)));
                self.emit(Ins::Const { dst, k });
            }
            ExprKind::Builtin { name, d: None } => {
                let k = self.konst(Value::Builtin(Arc::new(BuiltinVal { name: name.clone(), dicts: None })));
                self.emit(Ins::Const { dst, k });
            }
            ExprKind::Op { eff, op } => {
                let k = self.konst(Value::Op(Arc::new(OpVal { eff: eff.clone(), op: op.clone() })));
                self.emit(Ins::Const { dst, k });
            }
            ExprKind::Ctor { ctor, as_fn: true, .. } => {
                let k = self.konst(Value::Mk(Arc::from(ctor.as_str())));
                self.emit(Ins::Const { dst, k });
            }
            ExprKind::Dict { i } => self.emit(Ins::Dict { dst, i: *i }),
            ExprKind::Ref { h, d: Some(ds) } => {
                let name = self.name(h);
                let dicts = self.dictlist(ds);
                self.emit(Ins::FnDicts { dst, name, dicts, builtin: false });
            }
            ExprKind::CRef { i, d: Some(ds) } => {
                let name = self.name(&format!("{}.{i}", self.comp));
                let dicts = self.dictlist(ds);
                self.emit(Ins::FnDicts { dst, name, dicts, builtin: false });
            }
            ExprKind::Builtin { name, d: Some(ds) } => {
                let name = self.name(name);
                let dicts = self.dictlist(ds);
                self.emit(Ins::FnDicts { dst, name, dicts, builtin: true });
            }
            ExprKind::Method { m, d: Some(d), .. } => {
                let name = self.name(m);
                self.dictexprs.push(ExprRef::new(self.owner, d));
                let d = (self.dictexprs.len() - 1) as u32;
                self.emit(Ins::Method { dst, name, d });
            }
            ExprKind::Derive { .. } => {
                self.dictexprs.push(ExprRef::new(self.owner, e));
                let d = (self.dictexprs.len() - 1) as u32;
                self.emit(Ins::DictOf { dst, d });
            }
            // What the code of an impl says is in its trait, which the evaluator looks up.
            ExprKind::Call { f, .. }
                if matches!(&f.k, ExprKind::Builtin { name, .. } if calls_origin(name)) && self.owner.as_term().is_some_and(|t| t.impl_.is_some()) =>
            {
                self.retract_fuel();
                self.tree(e, dst);
            }
            ExprKind::Call { f, args, .. } => self.call(f, args, dst, tail),
            ExprKind::Lam { .. } => {
                let outer = self.all_locals_for_lambda();
                let Some((code, caps)) = compile_lam(e, self.owner, self.comp, outer.clone()) else {
                    self.tree(e, dst);
                    self.next = save;
                    return;
                };
                // The lambda's captures, as places in this function.
                let caps = caps.iter().map(|&j| outer[j]).collect();
                self.lams.push(Lam { code: Arc::new(code), caps, expr: ExprRef::new(self.owner, e) });
                let lam = (self.lams.len() - 1) as u32;
                self.emit(Ins::Closure { dst, lam });
            }
            ExprKind::Let { value, body, .. } => {
                let r = self.reg();
                self.expr(value, r, false);
                self.scope.push(Loc::Reg(r));
                self.expr(body, dst, tail);
                self.scope.pop();
            }
            ExprKind::If { c, t, e: el } => {
                let jf = self.cond(c);
                self.next = save;
                self.expr(t, dst, tail);
                let je = self.ins.len();
                self.emit(Ins::Jump { to: 0 });
                let l = self.label();
                self.patch(jf, l);
                self.next = save;
                self.expr(el, dst, tail);
                let l = self.label();
                self.patch(je, l);
            }
            ExprKind::Match { scrut, cases, .. } => {
                let s = self.reg();
                self.expr(scrut, s, false);
                let mut ends = Vec::new();
                let case_base = self.next;
                for c in cases {
                    self.next = case_base;
                    let mut fails = Vec::new();
                    let mut binds = Vec::new();
                    self.pat(&c.pat, s, &mut fails, &mut binds);
                    let n = binds.len();
                    for b in binds {
                        self.scope.push(Loc::Reg(b));
                    }
                    self.expr(&c.body, dst, tail);
                    self.scope.truncate(self.scope.len() - n);
                    ends.push(self.ins.len());
                    self.emit(Ins::Jump { to: 0 });
                    let l = self.label();
                    for f in fails {
                        self.patch(f, l);
                    }
                }
                self.emit(Ins::NoMatch);
                let l = self.label();
                for j in ends {
                    self.patch(j, l);
                }
            }
            ExprKind::Record { fields, .. } => {
                let base = self.regs(fields.len() as u32);
                // The fields run in the order they are stored in, and a record holds them by name.
                let mut names: Vec<String> = fields.iter().map(|(n, _)| n.clone()).collect();
                names.sort_by(|a, b| js_cmp(a, b));
                names.dedup();
                for (n, x) in fields {
                    let s2 = self.next;
                    let i = names.iter().position(|m| m == n).unwrap_or(0);
                    self.expr(x, base + i as u32, false);
                    self.next = s2;
                }
                self.shapes.push(names.into());
                let shape = (self.shapes.len() - 1) as u32;
                self.emit(Ins::Record { dst, shape, args: base });
            }
            ExprKind::Field { e: x, name } => {
                // A local is read where it is, with no copy into a temporary.
                let r = match self.operand(x) {
                    Src::R(r) => r,
                    Src::K(k) => {
                        let r = self.reg();
                        self.emit(Ins::Const { dst: r, k });
                        r
                    }
                };
                let name = self.name(name);
                self.emit(Ins::Field { dst, src: r, name });
            }
            ExprKind::Ctor { ctor, args, .. } => {
                let base = self.args(args);
                let name = self.name(ctor);
                self.emit(Ins::Ctor { dst, name, args: base, n: args.len() as u32 });
            }
            ExprKind::List { items } => {
                let base = self.args(items);
                self.emit(Ins::List { dst, args: base, n: items.len() as u32 });
            }
            ExprKind::Hole { name } => {
                let name = self.name(name);
                self.emit(Ins::Hole { name });
            }
            ExprKind::Try { e: x } => {
                let r = self.reg();
                self.expr(x, r, false);
                self.emit(Ins::Try { dst, src: r });
            }
            ExprKind::Handle { state, body, .. } => {
                let Some((code, caps)) = compile_body(0, body, self.owner, self.comp, self.all_locals_for_lambda(), true) else {
                    // Its step was charged above; the evaluator would charge it again.
                    self.retract_fuel();
                    self.tree(e, dst);
                    self.next = save;
                    return;
                };
                let init = self.reg();
                match state {
                    Some(st) => self.expr(&st.init, init, false),
                    None => {
                        let k = self.konst(Value::Unit);
                        self.emit(Ins::Const { dst: init, k });
                    }
                }
                let env = self.all_locals();
                self.trees.push(TreeNode { expr: ExprRef::new(self.owner, e), env });
                let node = (self.trees.len() - 1) as u32;
                let outer = self.all_locals_for_lambda();
                let caps = caps.iter().map(|&j| outer[j]).collect();
                self.lams.push(Lam { code: Arc::new(code), caps, expr: ExprRef::new(self.owner, e) });
                let body = (self.lams.len() - 1) as u32;
                self.emit(Ins::Handle { dst, init, node, body });
            }
            // Left to the evaluator for now (it charges their fuel itself): dictionaries built at
            // a call, methods, handlers and what runs inside them, origins.
            _ => self.tree(e, dst),
        }
        self.next = save;
    }

    fn dictlist(&mut self, ds: &[Expr]) -> u32 {
        self.dictlists.push(ds.iter().map(|d| ExprRef::new(self.owner, d)).collect());
        (self.dictlists.len() - 1) as u32
    }

    /// A lambda made here sees every local in scope here.
    fn all_locals_for_lambda(&mut self) -> Vec<Loc> {
        self.all_locals()
    }

    fn call(&mut self, f: &Expr, args: &[Expr], dst: Reg, tail: bool) {
        match &f.k {
            ExprKind::Builtin { name, d: None } if (name == "&&" || name == "||") && args.len() == 2 => {
                self.expr(&args[0], dst, false);
                let j = self.ins.len();
                if name == "&&" {
                    self.emit(Ins::JumpIfNot { c: dst, to: 0 });
                } else {
                    self.emit(Ins::JumpIf { c: dst, to: 0 });
                }
                self.expr(&args[1], dst, tail);
                let l = self.label();
                self.patch(j, l);
            }
            ExprKind::Ref { h, d: None } => {
                let base = self.args(args);
                let callee = self.callee(h);
                self.emit(Ins::CallDef { dst, callee, args: base, n: args.len() as u32, tail });
            }
            ExprKind::CRef { i, d: None } => {
                let base = self.args(args);
                let h = format!("{}.{i}", self.comp);
                let callee = self.callee(&h);
                self.emit(Ins::CallDef { dst, callee, args: base, n: args.len() as u32, tail });
            }
            ExprKind::Builtin { name, d: None } => {
                if args.len() == 2
                    && let Some(op) = Op2::of(name)
                {
                    let (a, b) = self.operands(args);
                    self.emit(Ins::Op2 { dst, op, a, b });
                    return;
                }
                let base = self.args(args);
                if calls_origin(name)
                    && let Def::Fn(t) = &**self.owner
                    && !crate::eval::says_where(&t.sig, name, args)
                {
                    self.emit(Ins::Public { r: base });
                }
                let name = self.name(name);
                self.emit(Ins::CallBuiltin { dst, name, args: base, n: args.len() as u32 });
            }
            ExprKind::Builtin { name, d: Some(ds) }
                if args.len() == 2
                    && let ([by], Some(op), Ok(d)) = (&ds[..], Op2::of(name), u16::try_from(self.dictexprs.len())) =>
            {
                self.dictexprs.push(ExprRef::new(self.owner, by));
                let (a, b) = self.operands(args);
                self.emit(Ins::Compare { d, dst, op, a, b });
            }
            _ => {
                // The evaluator evaluates the function, then its arguments.
                let fr = self.reg();
                self.expr(f, fr, false);
                let base = self.args(args);
                self.emit(Ins::CallValue { dst, f: fr, args: base, n: args.len() as u32, tail });
            }
        }
    }

    /// Compile an `if` condition ending in a jump to be patched to the else branch; returns
    /// where the jump is.
    fn cond(&mut self, c: &Expr) -> usize {
        if let ExprKind::Call { f, args, .. } = &c.k
            && let ExprKind::Builtin { name, d: None } = &f.k
            && args.len() == 2
            && let Some(op) = Op2::of(name).filter(|o| o.compares())
        {
            // The call's own step, as `expr` would charge it.
            let around = std::mem::replace(&mut self.now, address(c));
            self.emit(Ins::Fuel(1));
            let (a, b) = self.operands(args);
            let at = self.ins.len();
            self.emit(Ins::JumpIfNotOp { op, a, b, to: 0 });
            self.now = around;
            return at;
        }
        let cr = self.reg();
        self.expr(c, cr, false);
        let at = self.ins.len();
        self.emit(Ins::JumpIfNot { c: cr, to: 0 });
        at
    }

    /// The two operands of an operator. A local in a register and a literal are read in place:
    /// they are free and nothing can change them, so reading them when the operator runs is the
    /// same as reading them first. Anything else is computed into a register, in order.
    fn operands(&mut self, args: &[Expr]) -> (Src, Src) {
        let a = self.operand(&args[0]);
        let b = self.operand(&args[1]);
        (a, b)
    }

    fn operand(&mut self, e: &Expr) -> Src {
        match &e.k {
            ExprKind::Local { i } => match self.local(*i) {
                Loc::Reg(r) => return Src::R(r),
                Loc::Cap(_) => {}
            },
            ExprKind::Lit { v, .. } => {
                let k = self.konst(lit(v));
                return Src::K(k);
            }
            _ => {}
        }
        let r = self.reg();
        self.expr(e, r, false);
        Src::R(r)
    }

    /// Test `p` against register `r`: jumps to be patched to the next case go in `fails`, and
    /// the registers bound, in the evaluator's order, in `binds`.
    fn pat(&mut self, p: &Pat, r: Reg, fails: &mut Vec<usize>, binds: &mut Vec<Reg>) {
        match p {
            Pat::Wild => {}
            Pat::Bind { .. } => {
                let b = self.reg();
                self.emit(Ins::Move { dst: b, src: r });
                binds.push(b);
            }
            Pat::Lit { v, .. } => {
                self.lits.push(v.clone());
                let lit = (self.lits.len() - 1) as u32;
                fails.push(self.ins.len());
                self.emit(Ins::TestLit { r, lit, fail: 0 });
            }
            Pat::Ctor { ctor, args, .. } => {
                let name = self.name(ctor);
                fails.push(self.ins.len());
                self.emit(Ins::TestCtor { r, name, fail: 0 });
                for (i, ap) in args.iter().enumerate() {
                    if matches!(ap, Pat::Wild) {
                        continue;
                    }
                    let t = self.reg();
                    self.emit(Ins::Arg { dst: t, r, i: i as u32 });
                    self.pat(ap, t, fails, binds);
                }
            }
        }
    }
}

// ---------- running ----------

/// A compiled lambda's code and the values it captured.
pub struct VmFn {
    pub(crate) code: Arc<Code>,
    pub(crate) caps: Vec<Value>,
}

impl Runtime {
    /// Run compiled code with these arguments. `clo`: the closure being called, for its captures.
    ///
    /// The call and every compiled call it makes share one register stack: each frame is a
    /// window of it, so a call costs no allocation (see `exec`).
    pub(crate) fn run_code(&self, code: Arc<Code>, clo: Option<Arc<Closure>>, dicts: Arc<[Value]>, args: Vec<Value>) -> R<Value> {
        let mut stack = frame(args, &code);
        let r = self.enter(|| self.exec(&code, clo, &dicts, &mut stack, 0));
        unpool(stack);
        r
    }

    /// Call a compiled closure with these arguments, from Rust (a builtin such as List.map):
    /// like `run_code`, without collecting the arguments first or touching the code's and
    /// dictionaries' reference counts.
    pub(crate) fn call_vm(&self, c: &Arc<Closure>, args: impl IntoIterator<Item = Value>) -> R<Value> {
        let Some(vm) = &c.vm else { unreachable!("call_vm takes a compiled closure") };
        let code = &*vm.code;
        let mut stack = self.spare.take();
        if stack.capacity() == 0 {
            stack = pooled();
        }
        stack.reserve(code.nregs as usize);
        stack.extend(args.into_iter().take(code.nparams as usize));
        let r = self.enter(|| self.exec(code, Some(c.clone()), &c.dicts, &mut stack, 0));
        // Kept for the next call unless a nested call already put one back.
        clear(&mut stack, 0);
        if stack.capacity() > 1024 {
            return r;
        }
        let other = self.spare.replace(stack);
        if other.capacity() != 0 {
            unpool(other);
        }
        r
    }

    /// Start compiled code from Rust (a run, a jet calling a closure, a handler body): counts it
    /// against MAX_CALL_DEPTH, then keeps the Rust stack big enough. Calls from compiled code to
    /// compiled code stay inside `exec` and never come here.
    fn enter(&self, f: impl FnOnce() -> R<Value>) -> R<Value> {
        let d = self.depth.get();
        if d >= MAX_CALL_DEPTH {
            return fail("runtime", crate::eval::TOO_DEEP);
        }
        self.depth.set(d + 1);
        if d + 1 > self.max_depth.get() {
            self.max_depth.set(d + 1);
        }
        let r = crate::co::with_room(f).unwrap_or_else(crate::eval::too_deep);
        self.depth.set(d);
        r
    }

    /// Deepest compiled call depth reached so far in this run (for tests).
    pub fn max_depth(&self) -> u32 {
        self.max_depth.get()
    }

    /// Run `code` in the frame `stack[base..]`: its arguments first, then its other registers.
    /// The frame is the top of the stack while it runs. A call pushes the callee's frame above
    /// it, and the callee takes its frame off again when it returns (on an error the whole stack
    /// is dropped by `run_code`, and nothing catches errors between frames of one stack).
    fn exec(&self, root: &Code, mut clo: Option<Arc<Closure>>, root_dicts: &Arc<[Value]>, stack: &mut Vec<Value>, mut base: usize) -> R<Value> {
        let mut pc: usize = 0;
        // The running code and dictionaries are pointers, so a call between compiled functions
        // touches no reference counts. What keeps each pointee alive:
        // - `root` and `root_dicts`, which the caller holds for the whole run, and
        //   `self.no_dicts`;
        // - `own` or `clo` of the frame whose code it is, when that frame owns it (a closure's
        //   code and dictionaries live in the closure);
        // - otherwise the caller's code, whose `callees` hold it: the caller's frame is saved
        //   in `frames` (with its `own` and `clo`) until this one returns.
        // A tail call replaces the frame, so if the frame owned its code, the callee it borrowed
        // from that code is made owned first (see CallDef).
        let mut cp: *const Code = root;
        let mut dp: *const Arc<[Value]> = root_dicts;
        let mut own: Option<Arc<Code>> = None;
        // Calls between compiled functions don't recurse in Rust: the caller's state is saved
        // here and the loop goes on with the callee, as Lua's VM does. Each saved frame counts
        // against MAX_CALL_DEPTH. An error returns from `exec` at once (`run_code` drops the
        // stack), as it did when each call was its own `exec`.
        let mut frames: Vec<Saved> = Vec::new();
        let mut left = Trails::new();
        // Registers are read through `regs`, a pointer to this frame, without bounds checks:
        // `verify` checked when the code was compiled that every register named is below
        // `nregs`, and the frame always holds `nregs`. The pointer is taken again whenever the
        // stack may have moved: after the frame is laid out, after a call that put a frame
        // above this one, and after a tail call lays the frame out again.
        units(stack, base + root.nregs as usize);
        let mut regs: *mut Value = unsafe { stack.as_mut_ptr().add(base) };
        macro_rules! refresh {
            () => {
                regs = unsafe { stack.as_mut_ptr().add(base) }
            };
        }
        // Debug builds check what release builds rely on: the index is inside the frame, and
        // the frame pointer is still the stack's (it was refreshed after the stack last moved).
        macro_rules! checked {
            ($i:expr) => {
                debug_assert!(base + ($i as usize) < stack.len(), "register {} outside the frame", $i);
                debug_assert!(std::ptr::eq(regs, unsafe { stack.as_mut_ptr().add(base) }), "stale frame pointer");
            };
        }
        macro_rules! rg {
            ($i:expr) => {{
                checked!($i);
                unsafe { &*regs.add($i as usize) }
            }};
        }
        macro_rules! rgm {
            ($i:expr) => {{
                checked!($i);
                unsafe { &mut *regs.add($i as usize) }
            }};
        }
        macro_rules! put {
            (($i:expr), $v:expr) => {{
                let v = $v;
                put(rgm!($i), v)
            }};
        }
        macro_rules! src {
            ($s:expr) => {
                match $s {
                    Src::R(r) => rg!(r),
                    // `verify` checked the index.
                    Src::K(k) => unsafe { (&*cp).consts.get_unchecked(k as usize) },
                }
            };
        }
        macro_rules! take {
            ($base:expr, $n:expr) => {{
                let b = $base as usize;
                (0..$n as usize).map(|i| std::mem::take(rgm!(b + i))).collect::<Vec<Value>>()
            }};
        }
        loop {
            let r = 'run: loop {
                // What an instruction answers; an error leaves the loop to be told where it was.
                macro_rules! ok {
                    ($r:expr) => {
                        match $r {
                            Ok(v) => v,
                            Err(e) => break 'run Err(e),
                        }
                    };
                }
                // SAFETY: `verify` checked that every jump lands inside the code and that it ends
                // with Ret, so `pc` never runs past the end.
                // SAFETY: see `cp` and `dp` above.
                let code: &Code = unsafe { &*cp };
                let dicts: &Arc<[Value]> = unsafe { &*dp };
                let i = unsafe { code.ins.get_unchecked(pc) };
                pc += 1;
                match i {
                    Ins::Fuel(n) => ok!(self.charge_steps(*n as i64)),
                    // `verify` checked the index.
                    Ins::Const { dst, k } => put!((*dst), dup(unsafe { code.consts.get_unchecked(*k as usize) })),
                    Ins::Move { dst, src } => put!((*dst), dup(rg!(*src))),
                    Ins::Cap { dst, k } => {
                        let v = clo.as_ref().and_then(|c| c.vm.as_ref()).and_then(|vm| vm.caps.get(*k as usize)).cloned().unwrap_or_default();
                        put!((*dst), v);
                    }
                    Ins::Dict { dst, i } => put!((*dst), dicts.get(*i as usize).cloned().unwrap_or_default()),
                    Ins::CallDef { dst, callee, args, n, tail } => {
                        // SAFETY: `verify` checked the index.
                        let c = unsafe { code.callees.get_unchecked(*callee as usize) };
                        let target = match c.target.get() {
                            Some(t) => t,
                            None => {
                                let t = self.target_of(&c.h, *n);
                                if matches!(t, Target::General) {
                                    let a = take!(*args, *n);
                                    let v = ok!(self.apply_def_general(&c.h, a));
                                    if *tail {
                                        break Ok(v);
                                    }
                                    put!((*dst), v);
                                    continue;
                                }
                                let _ = c.target.set(t);
                                c.target.get().unwrap()
                            }
                        };
                        let (at, n) = (*args as usize, *n as usize);
                        let plain = match target {
                            Target::Code(_, Kind::Plain) => true,
                            Target::Code(_, Kind::Edge(e)) => {
                                // SAFETY: as in CallBuiltin, and `stays` only reads.
                                ok!(self.stays(e, unsafe { std::slice::from_raw_parts(regs.add(at), n) }))
                            }
                            _ => false,
                        };
                        let v = match target {
                            Target::Jet(j) => {
                                let a = take!(at, n);
                                ok!(j(self, &a, &[]))
                            }
                            Target::Code(c2, _) if plain => {
                                let nr = c2.nregs as usize;
                                if *tail {
                                    // Reuse this frame: the arguments move to the front.
                                    let next: *const Code = &**c2;
                                    // A function that ends with a call of itself is a loop, and
                                    // goes on with the code it has.
                                    if !std::ptr::eq(cp, next) {
                                        if own.is_some() || clo.is_some() {
                                            // This frame owns its code, and `c2` lives in it.
                                            left.at_owned(cp, pc, held(cp, root, own.replace(c2.clone()), clo.take()));
                                        } else {
                                            left.at(cp, pc);
                                        }
                                        cp = next;
                                    }
                                    dp = &self.no_dicts;
                                    self.move_args(stack, base, at, n, nr);
                                    refresh!();
                                    pc = 0;
                                    continue;
                                }
                                // The callee's frame goes on top: its arguments, then Unit.
                                let callee: *const Code = &**c2;
                                let dst = *dst;
                                ok!(self.push_frame());
                                let top = stack.len();
                                open_frame(stack, base + at, n, nr);
                                frames.push(Saved { cp, own: own.take(), clo: clo.take(), dp, pc, base, dst, trail: left.enter() });
                                cp = callee;
                                dp = &self.no_dicts;
                                base = top;
                                pc = 0;
                                refresh!();
                                continue;
                            }
                            Target::Code(c2, Kind::Edge(e)) => {
                                let (c2, e, a) = (c2.clone(), e.clone(), take!(at, n));
                                ok!(self.in_region(&e, a, |a| self.run_code(c2, None, self.no_dicts(), a)))
                            }
                            Target::Code(c2, _) => {
                                let c2 = c2.clone();
                                ok!(self.constant_of(&c.h, || self.run_code(c2.clone(), None, self.no_dicts(), vec![])))
                            }
                            Target::General => {
                                let a = take!(at, n);
                                ok!(self.apply_def_general(&c.h, a))
                            }
                        };
                        if *tail {
                            break Ok(v);
                        }
                        put!((*dst), v);
                    }
                    Ins::Op2 { dst, op, a, b } => {
                        let (x, y) = (src!(*a), src!(*b));
                        let v = match (x, y) {
                            (Value::Int(x), Value::Int(y)) => op.ints(*x, *y),
                            _ => None,
                        };
                        let v = match v {
                            Some(v) => v,
                            None => ok!(self.op2_slow(*op, x, y)),
                        };
                        put!((*dst), v);
                    }
                    Ins::Compare { d, dst, op, a, b } => {
                        let by = ok!(self.eval_dict(code.dictexprs[*d as usize].get(), &code.comp, dicts, &code.owner));
                        put!((*dst), ok!(crate::ordered::compare(self, op.name(), src!(*a), src!(*b), &[by])));
                    }
                    Ins::JumpIfNotOp { op, a, b, to } => {
                        let (x, y) = (src!(*a), src!(*b));
                        let holds = match (x, y) {
                            (Value::Int(x), Value::Int(y)) => op.holds(*x, *y),
                            _ => ok!(self.op2_slow(*op, x, y)).truthy(),
                        };
                        if !holds {
                            pc = *to as usize;
                        }
                    }
                    Ins::FuelOp2 { fuel, dst, op, a, b } => {
                        ok!(self.charge_steps(*fuel as i64));
                        let (x, y) = (src!(*a), src!(*b));
                        let v = match (x, y) {
                            (Value::Int(x), Value::Int(y)) => op.ints(*x, *y),
                            _ => None,
                        };
                        let v = match v {
                            Some(v) => v,
                            None => ok!(self.op2_slow(*op, x, y)),
                        };
                        put!((*dst), v);
                        // Past the Op2 this one stands for (`verify` checked it is there).
                        pc += 1;
                    }
                    Ins::FuelJumpIfNotOp { fuel, op, a, b, to } => {
                        ok!(self.charge_steps(*fuel as i64));
                        let (x, y) = (src!(*a), src!(*b));
                        let holds = match (x, y) {
                            (Value::Int(x), Value::Int(y)) => op.holds(*x, *y),
                            _ => ok!(self.op2_slow(*op, x, y)).truthy(),
                        };
                        pc = if holds { pc + 1 } else { *to as usize };
                    }
                    Ins::Public { r } => crate::eval::only_public(rgm!(*r)),
                    Ins::CallBuiltin { dst, name, args, n } => {
                        let (k, at) = (*name as usize, *args as usize);
                        let nm = &code.names[k];
                        if let Some(&g) = code.known[k].get() {
                            // The arguments are read where they are. SAFETY: `verify` checked
                            // that they lie inside the frame; nothing below touches this stack.
                            let a = unsafe { std::slice::from_raw_parts(regs.add(at), *n as usize) };
                            if let Some(r) = crate::builtins::answer(self, g, nm, a, &[]) {
                                put!((*dst), ok!(r));
                                continue;
                            }
                        }
                        let a = take!(at, *n);
                        let v = ok!(self.builtin(nm, a, &[]));
                        if let Some(g) = crate::builtins::answers_of(nm) {
                            let _ = code.known[k].set(g);
                        }
                        put!((*dst), v);
                    }
                    Ins::CallValue { dst, f, args, n, tail } => {
                        let fv = std::mem::take(rgm!(*f));
                        let fv = match fv {
                            Value::Clo(c) if c.vm.is_some() => {
                                let (at, n) = (*args as usize, *n as usize);
                                // The closure's code and dictionaries live as long as it does,
                                // and it goes into `clo`, so they stay put while the call runs.
                                let vm = c.vm.as_ref().unwrap();
                                let (callee, cdp, nr): (*const Code, *const Arc<[Value]>, usize) = (&*vm.code, &c.dicts, vm.code.nregs as usize);
                                if *tail {
                                    let (own, clo) = (own.take(), clo.replace(c));
                                    if !std::ptr::eq(cp, callee) {
                                        left.at_owned(cp, pc, held(cp, root, own, clo));
                                    }
                                    cp = callee;
                                    dp = cdp;
                                    self.move_args(stack, base, at, n, nr);
                                    refresh!();
                                    pc = 0;
                                    continue;
                                }
                                let dst = *dst;
                                ok!(self.push_frame());
                                let top = stack.len();
                                open_frame(stack, base + at, n, nr);
                                frames.push(Saved { cp, own: own.take(), clo: clo.replace(c), dp, pc, base, dst, trail: left.enter() });
                                cp = callee;
                                dp = cdp;
                                base = top;
                                pc = 0;
                                refresh!();
                                continue;
                            }
                            fv => fv,
                        };
                        let a = take!(*args, *n);
                        let v = ok!(self.apply(&fv, a));
                        if *tail {
                            break Ok(v);
                        }
                        put!((*dst), v);
                    }
                    Ins::Jump { to } => pc = *to as usize,
                    Ins::JumpIfNot { c, to } => {
                        if !rg!(*c).truthy() {
                            pc = *to as usize;
                        }
                    }
                    Ins::JumpIf { c, to } => {
                        if rg!(*c).truthy() {
                            pc = *to as usize;
                        }
                    }
                    Ins::Closure { dst, lam } => {
                        let l = &code.lams[*lam as usize];
                        let caps = l
                            .caps
                            .iter()
                            .map(|loc| match *loc {
                                Loc::Reg(r) => dup(rg!(r)),
                                Loc::Cap(k) => clo.as_ref().and_then(|c| c.vm.as_ref()).and_then(|vm| vm.caps.get(k as usize)).cloned().unwrap_or_default(),
                            })
                            .collect();
                        *rgm!(*dst) = Value::Clo(Arc::new(Closure {
                            lam: l.expr.clone(),
                            env: Env::default(),
                            comp: code.comp.clone(),
                            dicts: dicts.clone(),
                            vm: Some(VmFn { code: l.code.clone(), caps }),
                        }));
                    }
                    Ins::Record { dst, shape, args } => {
                        // The names are shared with every record of this shape.
                        let names = &code.shapes[*shape as usize];
                        let b = *args as usize;
                        let vals: RecVals = (0..names.len()).map(|i| std::mem::take(rgm!(b + i))).collect();
                        put!((*dst), Value::Rec(Arc::new(Record::with(names.clone(), vals))));
                    }
                    Ins::Field { dst, src, name } => {
                        // SAFETY: `verify` checked the index; `slots` is as long as `names`.
                        let (nm, slot) = unsafe { (code.names.get_unchecked(*name as usize), code.slots.get_unchecked(*name as usize)) };
                        let v = match rg!(*src) {
                            Value::Rec(r) => {
                                let shape = Arc::as_ptr(r.shape()) as *const String as usize;
                                let i = slot.at.load(Relaxed);
                                match r.get_at(i, nm).filter(|_| slot.shape.load(Relaxed) == shape) {
                                    Some(v) => v.clone(),
                                    None => match r.index_of(nm) {
                                        Some(i) => {
                                            slot.shape.store(shape, Relaxed);
                                            slot.at.store(i, Relaxed);
                                            r.get_at(i, nm).cloned().unwrap_or_default()
                                        }
                                        None => Value::Unit,
                                    },
                                }
                            }
                            v => v.field(nm).cloned().unwrap_or_default(),
                        };
                        put!((*dst), v);
                    }
                    Ins::Ctor { dst, name, args, n } => {
                        let a = take!(*args, *n);
                        put!((*dst), Value::Ctor(Arc::new(CtorVal { c: code.names[*name as usize].clone(), a })));
                    }
                    Ins::List { dst, args, n } => {
                        let a = take!(*args, *n);
                        put!((*dst), Value::list(a));
                    }
                    Ins::Try { dst, src } => {
                        let v = std::mem::take(rgm!(*src));
                        if let Value::Ctor(c) = &v
                            && (&*c.c == "Ok" || &*c.c == "Some")
                        {
                            put!((*dst), c.a.first().cloned().unwrap_or_default());
                        } else {
                            break Err(Ctl::Early(v));
                        }
                    }
                    Ins::Hole { name } => {
                        let name = &code.names[*name as usize];
                        break Err(Ctl::Err(crate::eval::rt_error_with(
                            "hole",
                            format!("reached hole ?{}", if name.is_empty() { "hole" } else { name }),
                            &[("hole", name)],
                        )));
                    }
                    Ins::TestCtor { r, name, fail } => {
                        let ok = matches!(rg!(*r), Value::Ctor(c) if Arc::ptr_eq(&c.c, &code.names[*name as usize]) || *c.c == *code.names[*name as usize]);
                        if !ok {
                            pc = *fail as usize;
                        }
                    }
                    Ins::TestLit { r, lit, fail } => {
                        if !lit_eq(&code.lits[*lit as usize], rg!(*r)) {
                            pc = *fail as usize;
                        }
                    }
                    Ins::Arg { dst, r, i } => {
                        let v = match rg!(*r) {
                            Value::Ctor(c) => c.a.get(*i as usize).cloned().unwrap_or_default(),
                            _ => Value::Unit,
                        };
                        put!((*dst), v);
                    }
                    Ins::NoMatch => break fail("runtime", "no match arm matched"),
                    Ins::FnDicts { dst, name, dicts: ds, builtin } => {
                        let exprs = &code.dictlists[*ds as usize];
                        let mut vs = Vec::with_capacity(exprs.len());
                        for e in exprs {
                            vs.push(ok!(self.eval_dict(e.get(), &code.comp, dicts, &code.owner)));
                        }
                        let name = code.names[*name as usize].to_string();
                        *rgm!(*dst) = if *builtin {
                            Value::Builtin(Arc::new(BuiltinVal { name, dicts: Some(vs) }))
                        } else {
                            Value::Fn(Arc::new(FnVal { h: name, dicts: Some(vs) }))
                        };
                    }
                    Ins::Method { dst, name, d } => {
                        let dict = ok!(self.eval_dict(code.dictexprs[*d as usize].get(), &code.comp, dicts, &code.owner));
                        put!((*dst), dict.field(&code.names[*name as usize]).cloned().unwrap_or_default());
                    }
                    Ins::DictOf { dst, d } => {
                        put!((*dst), ok!(self.eval_dict(code.dictexprs[*d as usize].get(), &code.comp, dicts, &code.owner)));
                    }
                    Ins::Tree { dst, node } => {
                        let t = &code.trees[*node as usize];
                        let mut env = Env::default();
                        for loc in &t.env {
                            let v = match *loc {
                                Loc::Reg(r) => dup(rg!(r)),
                                Loc::Cap(k) => clo.as_ref().and_then(|c| c.vm.as_ref()).and_then(|vm| vm.caps.get(k as usize)).cloned().unwrap_or_default(),
                            };
                            env = env.push(v);
                        }
                        let v = ok!(self.eval_tree(t.expr.get(), &env, &code.comp, dicts, &code.owner));
                        put!((*dst), v);
                    }
                    Ins::Handle { dst, init, node, body } => {
                        let t = &code.trees[*node as usize];
                        let mut env = Env::default();
                        for loc in &t.env {
                            let v = match *loc {
                                Loc::Reg(r) => dup(rg!(r)),
                                Loc::Cap(k) => clo.as_ref().and_then(|c| c.vm.as_ref()).and_then(|vm| vm.caps.get(k as usize)).cloned().unwrap_or_default(),
                            };
                            env = env.push(v);
                        }
                        let l = &code.lams[*body as usize];
                        let caps = l
                            .caps
                            .iter()
                            .map(|loc| match *loc {
                                Loc::Reg(r) => dup(rg!(r)),
                                Loc::Cap(k) => clo.as_ref().and_then(|c| c.vm.as_ref()).and_then(|vm| vm.caps.get(k as usize)).cloned().unwrap_or_default(),
                            })
                            .collect();
                        let thunk = Arc::new(Closure {
                            lam: l.expr.clone(),
                            env: Env::default(),
                            comp: code.comp.clone(),
                            dicts: dicts.clone(),
                            vm: Some(VmFn { code: l.code.clone(), caps }),
                        });
                        let fr = crate::eval::Frame { comp: code.comp.clone(), dicts: dicts.clone(), owner: Some(code.owner.clone()) };
                        let first = std::mem::take(rgm!(*init));
                        let v = self.handle(t.expr.get(), &env, &fr, first, || self.run_code(l.code.clone(), Some(thunk.clone()), dicts.clone(), vec![]));
                        put!((*dst), ok!(v));
                    }
                    Ins::Ret { src } => {
                        let v = std::mem::take(rgm!(*src));
                        match frames.pop() {
                            // Straight back to the caller (the same as below, without the trip).
                            Some(s) => {
                                clear(stack, base);
                                left.back(s.trail);
                                self.depth.set(self.depth.get() - 1);
                                cp = s.cp;
                                dp = s.dp;
                                own = s.own;
                                clo = s.clo;
                                pc = s.pc;
                                base = s.base;
                                refresh!();
                                put!((s.dst), v);
                                continue;
                            }
                            None => break Ok(v),
                        }
                    }
                }
            };
            // This frame is done: take it off the stack, then return to the saved caller, if any.
            clear(stack, base);
            let v = match r {
                Ok(v) => v,
                // SAFETY: see `cp`.
                Err(Ctl::Early(v)) if !unsafe { &*cp }.thunk => v,
                Err(Ctl::Err(mut e)) => {
                    let t = e.trace_mut();
                    // SAFETY: each frame's code is alive, as it is while the frame runs.
                    left.tell(t, unsafe { &*cp }, pc);
                    for s in frames.iter().rev() {
                        t.leave();
                        left.back(s.trail);
                        left.tell(t, unsafe { &*s.cp }, s.pc);
                    }
                    // The body of a `handle` is in the function that the `handle` is in.
                    if !root.thunk {
                        t.leave();
                    }
                    return Err(Ctl::Err(e));
                }
                Err(e) => return Err(e),
            };
            let Some(s) = frames.pop() else { return Ok(v) };
            left.back(s.trail);
            self.depth.set(self.depth.get() - 1);
            cp = s.cp;
            dp = s.dp;
            own = s.own;
            clo = s.clo;
            pc = s.pc;
            base = s.base;
            refresh!();
            put!((s.dst), v);
        }
    }

    /// Count a compiled call that adds a frame against MAX_CALL_DEPTH.
    #[inline]
    fn push_frame(&self) -> R<()> {
        let d = self.depth.get();
        if d >= MAX_CALL_DEPTH {
            return fail("runtime", crate::eval::TOO_DEEP);
        }
        self.depth.set(d + 1);
        if d + 1 > self.max_depth.get() {
            self.max_depth.set(d + 1);
        }
        Ok(())
    }

    /// For a tail call: move the arguments `stack[base+at..base+at+n]` to the front of the frame
    /// and lay it out for code with `nregs` registers (the rest Unit).
    fn move_args(&self, stack: &mut Vec<Value>, base: usize, at: usize, n: usize, nregs: usize) {
        for i in 0..n {
            // `at + i >= i`, so a slot is never read after it was written.
            stack.swap(base + i, base + at + i);
        }
        clear(stack, base + n);
        units(stack, base + nregs.max(n));
    }

    /// An operator on anything but two Ints (and Int overflow or division by zero), as the
    /// builtin answers it.
    #[cold]
    fn op2_slow(&self, op: Op2, x: &Value, y: &Value) -> R<Value> {
        match op {
            Op2::Eq => return Ok(Value::Bool(self.equal(x, y)?)),
            Op2::Ne => return Ok(Value::Bool(!self.equal(x, y)?)),
            _ => {}
        }
        let pair = [x.clone(), y.clone()];
        match crate::builtins::operator(self, op.name(), &pair, &[]) {
            Some(r) => r,
            None => self.builtin(op.name(), pair.to_vec(), &[]),
        }
    }

    /// What calling `h` with `n` arguments runs.
    fn target_of(&self, h: &str, n: u32) -> Target {
        if let Some(j) = crate::jets::jet(h) {
            return Target::Jet(j);
        }
        let Ok(d) = self.defs().get(h) else { return Target::General };
        let Some(t) = d.as_term() else { return Target::General };
        match code_for(h, &d) {
            Some(c) if c.nparams == n => {
                let kind = match crate::regions::edge_of(&**self.defs(), h, t) {
                    Some(e) => Kind::Edge(e),
                    // `is_constant`: its type takes nothing, and so does its code.
                    None if n == 0 && matches!(*d, Def::Fn(_)) && crate::eval::is_constant(&t.sig) => Kind::Constant,
                    None => Kind::Plain,
                };
                Target::Code(c, kind)
            }
            _ => Target::General,
        }
    }
}

/// Whether dropping `v` frees nothing (no reference to give back).
#[inline(always)]
fn plain(v: &Value) -> bool {
    matches!(v, Value::Unit | Value::Bool(_) | Value::Int(_))
}

/// Store `v` in a register, dropping what was there only if that frees something.
#[inline(always)]
fn put(slot: &mut Value, v: Value) {
    if plain(slot) {
        // SAFETY: the old value owns nothing, so overwriting it without dropping leaks nothing.
        unsafe { std::ptr::write(slot, v) }
    } else {
        *slot = v;
    }
}

/// A copy of `v`, without a call for the plain values registers mostly hold.
#[inline(always)]
fn dup(v: &Value) -> Value {
    match v {
        Value::Unit => Value::Unit,
        Value::Bool(b) => Value::Bool(*b),
        Value::Int(i) => Value::Int(*i),
        other => other.clone(),
    }
}

/// Grow the stack to `len` with Unit (it is never longer: frames above were cleared).
#[inline(always)]
fn units(stack: &mut Vec<Value>, len: usize) {
    let have = stack.len();
    if len <= have {
        return;
    }
    stack.reserve(len - have);
    // SAFETY: capacity was reserved; each slot is written before the length covers it.
    unsafe {
        let p = stack.as_mut_ptr();
        for j in have..len {
            std::ptr::write(p.add(j), Value::Unit);
        }
        stack.set_len(len);
    }
}

/// Shorten the stack to `len`, dropping only the values that own something.
#[inline(always)]
fn clear(stack: &mut Vec<Value>, len: usize) {
    let have = stack.len();
    if len >= have {
        return;
    }
    // SAFETY: every slot in len..have is initialised; each is dropped at most once, and the
    // length is cut before anything could see them again.
    unsafe {
        let p = stack.as_mut_ptr();
        stack.set_len(len);
        for j in len..have {
            let v = &mut *p.add(j);
            if !plain(v) {
                std::ptr::drop_in_place(v);
            }
        }
    }
}

thread_local! {
    /// Frames finished with, kept for the next calls on this thread (no allocation per call).
    static POOL: std::cell::RefCell<Vec<Vec<Value>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Open a callee's frame on top of the stack: move the arguments, `stack[from..from+n]`, there
/// (leaving Unit behind), then fill it with Unit up to `nregs` registers. One reserve and one
/// length update for the whole frame.
#[inline(always)]
fn open_frame(stack: &mut Vec<Value>, from: usize, n: usize, nregs: usize) {
    let len = stack.len();
    let size = n.max(nregs);
    debug_assert!(from + n <= len);
    stack.reserve(size);
    // SAFETY: capacity was reserved for `size` slots above `len`; the argument slots lie below
    // `len`, so they don't overlap them. Each argument is moved bitwise and its old slot is
    // overwritten with Unit without dropping, so nothing is dropped twice. Every new slot is
    // written before the length covers it.
    unsafe {
        let p = stack.as_mut_ptr();
        let (src, dst) = (p.add(from), p.add(len));
        for i in 0..n {
            std::ptr::write(dst.add(i), std::ptr::read(src.add(i)));
            std::ptr::write(src.add(i), Value::Unit);
        }
        for i in n..size {
            std::ptr::write(dst.add(i), Value::Unit);
        }
        stack.set_len(len + size);
    }
}

/// Where a Field instruction last found its name (see `Code::slots`).
#[derive(Default)]
pub(crate) struct FieldSlot {
    shape: std::sync::atomic::AtomicUsize,
    at: std::sync::atomic::AtomicUsize,
}

/// A place that a frame went on from with other code, by a call in tail position.
#[derive(Clone, Copy)]
struct Left {
    code: *const Code,
    /// After the call.
    pc: u32,
    /// So many places of the frame before this one are not kept.
    skipped: u32,
}

/// So many of a frame's places are kept: the first ones, and the last.
const PLACES: u32 = 8;

/// Where the frames of a run went on from with other code. A call in tail position reuses the
/// frame, so an error could not say otherwise how it got to the code that failed.
struct Trails {
    /// The places of every frame that has some, the innermost frame's last. Those from `own` to
    /// `top` are of the frame that runs.
    near: [MaybeUninit<Left>; PLACES as usize],
    /// Those that don't fit there, and what keeps code alive that nothing else does.
    far: Option<Box<Far>>,
    own: u32,
    top: u32,
}

#[derive(Default)]
struct Far {
    places: Vec<Left>,
    held: Vec<(usize, Arc<Code>)>,
}

impl Trails {
    fn new() -> Trails {
        Trails { near: [const { MaybeUninit::uninit() }; PLACES as usize], far: None, own: 0, top: 0 }
    }

    /// The frame that runs goes on with other code, from before `pc` of `code`.
    #[inline(always)]
    fn at(&mut self, code: *const Code, pc: usize) {
        let mut left = Left { code, pc: pc as u32, skipped: 0 };
        if self.top - self.own == PLACES {
            // The last one gives way.
            self.top -= 1;
            left.skipped = self.place(self.top as usize).skipped + 1;
        }
        match self.near.get_mut(self.top as usize) {
            Some(slot) => _ = slot.write(left),
            None => self.put_far(left),
        }
        self.top += 1;
    }

    #[cold]
    #[inline(never)]
    fn put_far(&mut self, left: Left) {
        let places = &mut self.far.get_or_insert_default().places;
        places.truncate(self.top as usize - self.near.len());
        places.push(left);
    }

    /// As `at`, for code that `held` keeps alive if anything has to.
    #[inline(never)]
    fn at_owned(&mut self, code: *const Code, pc: usize, held: Option<Arc<Code>>) {
        self.at(code, pc);
        if let Some(code) = held {
            let (n, all) = (self.top as usize - 1, &mut self.far.get_or_insert_default().held);
            // Those from there on are of places that are gone.
            all.truncate(all.partition_point(|(of, _)| *of < n));
            all.push((n, code));
        }
    }

    /// A call puts a frame on top. Gives what `back` takes when that one returns.
    #[inline(always)]
    fn enter(&mut self) -> u32 {
        std::mem::replace(&mut self.own, self.top)
    }

    #[inline(always)]
    fn back(&mut self, own: u32) {
        self.top = self.own;
        self.own = own;
    }

    fn place(&self, n: usize) -> Left {
        match self.near.get(n) {
            // SAFETY: those below `top` are written, and only they are asked for.
            Some(left) => unsafe { left.assume_init() },
            None => self.far.as_ref().map(|far| far.places[n - self.near.len()]).unwrap(),
        }
    }

    /// Say that an error comes out of the frame that runs, which is before `pc` of `code`.
    #[cold]
    fn tell(&self, t: &mut Trace, code: &Code, pc: usize) {
        let mut at = |code: &Code, pc: usize, skipped| {
            if let Some(&address) = code.at.get(pc.wrapping_sub(1)) {
                t.calls(&code.comp, &code.owner, address, skipped);
            }
            t.leave();
        };
        at(code, pc, 0);
        let mut skipped = 0;
        for n in (self.own..self.top).rev() {
            let left = self.place(n as usize);
            // SAFETY: `held` keeps the code alive, or what holds the code of the frame does.
            at(unsafe { &*left.code }, left.pc as usize, skipped as usize);
            skipped = left.skipped;
        }
    }
}

/// What keeps `code` alive after the frame that ran it as `own` or as that of `clo` went on with
/// other code. None if something else does: whoever runs `root`, or what holds the frame's code.
fn held(code: *const Code, root: &Code, own: Option<Arc<Code>>, clo: Option<Arc<Closure>>) -> Option<Arc<Code>> {
    if std::ptr::eq(code, root) {
        return None;
    }
    own.or_else(|| clo?.vm.as_ref().map(|vm| vm.code.clone()))
}

/// A caller's state while a compiled call it made runs (see `exec`).
struct Saved {
    cp: *const Code,
    own: Option<Arc<Code>>,
    clo: Option<Arc<Closure>>,
    dp: *const Arc<[Value]>,
    pc: usize,
    base: usize,
    dst: Reg,
    trail: u32,
}

fn pooled() -> Vec<Value> {
    POOL.with(|p| p.borrow_mut().pop()).unwrap_or_default()
}

fn unpool(mut regs: Vec<Value>) {
    if regs.capacity() > 1024 {
        return;
    }
    regs.clear();
    POOL.with(|p| {
        let mut p = p.borrow_mut();
        if p.len() < 256 {
            p.push(regs);
        }
    });
}

/// A frame for `code`: the arguments (fitted to its parameters; checked code always passes the
/// right number), then Unit in every other register. Taken from the pool, so no allocation.
fn frame(a: Vec<Value>, code: &Code) -> Vec<Value> {
    let mut f = pooled();
    f.reserve(code.nregs as usize);
    let n = code.nparams as usize;
    f.extend(a.into_iter().take(n));
    f.resize(code.nregs as usize, Value::Unit);
    f
}

// Instructions stay 24 bytes: the fused ones keep their fuel in what was padding.
const _: () = assert!(std::mem::size_of::<Ins>() <= 24);
