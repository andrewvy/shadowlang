//! The evaluator: a tree-walking interpreter over hash-linked definitions.
//!
//! Code is loaded by hash on demand, so any number of versions can be resident
//! at once. Every effect goes through one handler chosen by the environment
//! (`EffectHandler::perform`), which is where grants are enforced and where the
//! effect calls of a run are recorded. Evaluation itself is pure and
//! deterministic: the same code, arguments and effect results always take the
//! same steps and use the same fuel.
//!
//! Evaluation is synchronous. A server runs it on a blocking thread and its
//! handler waits for the store or the network there.
//!
//! A run may also have a wall-clock deadline (a server's own for each request, or
//! `Layer.timeout`), checked with the fuel. Only a
//! server's runs keep time (`Runtime::keeping_time`): tests, `shadow run` and promote never
//! set a deadline, so what they compute does not depend on how fast the machine is.

use crate::atomic::{Atomic, Transaction};
use crate::builtins;
use crate::images;
use crate::receive::{Incoming, step_of};
use crate::regions::{HNode, Handlers, Mark};
use crate::structural::{attributes_dict, structural_dict};
use crate::turns::{self, aside};
use crate::value::*;
use indexmap::IndexMap;
use shadow_core::ast::{Def, Expr, ExprKind, HandleClause, Pat, TermDef, Type, TypeDef, plain_name};
use shadow_core::error::ShadowError;
use shadow_core::hash::short_hash;
use shadow_core::text::{grouped, start};
use shadow_core::trace::address;
use shadow_lang::column::ColumnType;
use shadow_lang::core::{
    DerivedDict, FieldTypes, PUBLIC, builtin_typedef, calls_origin, direct_deps, effect_of_op, erase_effect_args, flat_bounds, grant_covers,
    is_builtin_typedef, is_effect_op, table_core, walk_expr,
};
use shadow_lang::fits::leaves_open;
use shadow_lang::regions::Edge;
use shadow_lang::why::NOTE;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub type Error = Box<ShadowError>;

/// A definition's type says it takes nothing and does nothing but compute (no effects, not
/// even an effect variable).
pub(crate) fn is_constant(sig: &Type) -> bool {
    matches!(sig, Type::Fn { params, eff, .. } if params.is_empty() && eff.is_empty())
}

pub fn rt_error(code: &str, msg: impl Into<String>) -> Error {
    Box::new(ShadowError::simple(code, msg))
}

pub fn rt_error_with(code: &str, msg: impl Into<String>, detail: &[(&str, &str)]) -> Error {
    let mut e = ShadowError::simple(code, msg);
    for (k, v) in detail {
        e.detail.insert((*k).into(), serde_json::Value::String((*v).into()));
    }
    Box::new(e)
}

/// `e`, which ended the request that `Layer.requestId` gave the `id`.
pub(crate) fn of_request(mut e: Error, id: &str) -> Error {
    e.detail.entry("request").or_insert_with(|| id.into());
    e
}

/// The id of the request that `e` ended, if `Layer.requestId` gave it one.
pub fn request_of(e: &Error) -> Option<&str> {
    e.detail.get("request").and_then(|id| id.as_str())
}

/// Where definitions come from: loaded by hash, on demand.
pub trait Defs: Send + Sync {
    fn get(&self, h: &str) -> Result<Arc<Def>, Error>;
    /// The bytes of a source asset in the code store, by their sha-256 (hex). None if it isn't there.
    fn asset_bytes(&self, _sha: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(None)
    }
    /// The tags a table's row shape `t` has in the other hash versions this build reads, if
    /// this can work them out from the code store (`shadow_codebase::rehash::shape_tags`):
    /// rows stored under one of them are rows of this very shape.
    fn shape_tags(&self, _t: &shadow_core::ast::Type) -> Vec<String> {
        vec![]
    }
}

/// Give `see` each definition that `entries` reach through the code they name, once: functions,
/// tables and what a table's migrations call. Not types.
pub fn each_reached<'a>(
    defs: &dyn Defs,
    entries: impl IntoIterator<Item = &'a str>,
    see: &mut dyn FnMut(&str, &Def) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut todo: Vec<String> = entries.into_iter().map(str::to_string).collect();
    while let Some(h) = todo.pop() {
        if seen.contains(&h) {
            continue;
        }
        let d = defs.get(&h)?;
        see(&h, &d)?;
        if !matches!(&*d, Def::Type(_)) {
            todo.extend(direct_deps(&d).0);
        }
        // Members of the same component, referred to by index.
        if let Some((comp, _)) = h.rsplit_once('.')
            && let Some(t) = d.as_term()
        {
            walk_expr(&t.body, &mut |e| {
                if let ExprKind::CRef { i, .. } = &e.k {
                    todo.push(format!("{comp}.{i}"));
                }
            });
        }
        seen.insert(h);
    }
    Ok(())
}

/// The environment's effect handler: every granted effect call goes through it.
pub trait EffectHandler: Send + Sync {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error>;
    /// An effect that can't be undone (`Http.send`) with an idempotency key:
    /// the same key twice means the same call, made again after a crash (durable.rs). A handler
    /// passes it on (`Idempotency-Key`), so an API that keeps keys acts once.
    fn perform_keyed(&self, op: &str, args: &[Value], key: &str) -> Result<Value, Error> {
        let _ = key;
        self.perform(op, args)
    }
    /// Whether the tables and the job queue are in one database, so that a transaction's jobs go
    /// in with its writes: then `Table.write` takes changes to `JOBS_TABLE` too. Otherwise the
    /// runtime queues a transaction's jobs once its writes are in.
    fn jobs_with_tables(&self) -> bool {
        false
    }
    /// Jobs went into the tables' database with the writes of a transaction that is in now
    /// (only where `jobs_with_tables`), so what runs jobs may look for them at once.
    fn jobs_went_in(&self) {}
    /// Start a transaction on the tables, for `Table.atomic` or `Table.update` (atomic.rs).
    /// `tries` is how often it ran before and another transaction got in its way. `row` (table
    /// and key) says that all it does is read that row and then write it, so those that change
    /// the same one can wait for each other instead of getting in each other's way.
    fn begin(self: Arc<Self>, tries: u32, row: Option<[&Value; 2]>) -> Result<Box<dyn Transaction>, Error> {
        let _ = (tries, row);
        Err(rt_error("runtime", "there are no tables here to run a transaction on"))
    }
}

/// The table that jobs queued inside a transaction (`Table.atomic`, or a handler of `Db.write`)
/// are written to. It is no table of the program's, so code can't name it. A change's key is the
/// job's id in the transaction, its row a `JobEntry` as JSON text.
pub const JOBS_TABLE: &str = "$jobs";

pub fn is_jobs_table(t: &Value) -> bool {
    t.as_str() == Some(JOBS_TABLE)
}

#[derive(Debug, Clone)]
pub struct EffectEvent {
    pub op: String,
    pub args: Vec<Value>,
    pub result: Value,
    /// Where in the run it happened: "" outside any `Task` branch, "2.1" in the first branch of
    /// the run's second `Task` call, "2.1.1.3" in the third branch of that branch's first.
    pub at: Str,
}

pub struct RuntimeOptions {
    pub handler: Arc<dyn EffectHandler>,
    /// Effects this environment grants. None = all (local dev).
    pub granted: Option<HashSet<String>>,
    /// Evaluation step budget per run, so a runaway patch cannot take down the runtime.
    pub fuel: Option<i64>,
}

/// Default fuel for a run.
pub const DEFAULT_FUEL: i64 = 20_000_000;
/// The largest Text (in UTF-16 units) and List a program can build.
pub const MAX_TEXT: usize = 16 * 1024 * 1024;
pub const MAX_LIST: usize = 2_000_000;
/// How often (in evaluation steps) a run with a deadline looks at the clock.
pub const DEADLINE_STEPS: i64 = 1024;
/// The error code of a run whose deadline passed.
pub const TIMEOUT: &str = "timeout";
/// The error code of a write that gave up waiting for what others hold, such as the tables while
/// a server changes them. It wrote nothing, and may work in a moment.
pub const BUSY: &str = "busy";
/// How long a server lets a request run where no `Layer.timeout` says otherwise, in ms. An
/// outbound call may wait 30 s, and proxies commonly give up on an answer after 60 s.
pub const REQUEST_MS: i64 = 60_000;

/// What a run noted of a part of a test ([`Runtime::noting`]).
#[derive(Clone, Debug, Default)]
pub struct Note {
    /// When the part last had a value, as a number that grows. None: never.
    pub when: Option<usize>,
    /// How often that was false.
    pub falses: usize,
    pub value: Value,
}

/// When a run is out of time.
#[derive(Clone, Copy, Debug)]
pub struct Deadline {
    pub at: Instant,
    /// The server's own limit on a request ([REQUEST_MS]): a `Layer.timeout` takes its place.
    pub default: bool,
}
/// Effect operations that change nothing outside the run (reads, the clock, randomness, a log
/// line): a request that performed only these can be retried or restarted safely.
pub const READ_OPS: [&str; 20] = [
    "Table.get",
    "Table.getMany",
    "Table.keys",
    "Table.rows",
    "Table.count",
    "Table.query",
    "Table.queryCount",
    "Db.get",
    "Db.keys",
    "Clock.now",
    "Random.int",
    "Random.bytes",
    "Config.get",
    "RateLimit.take",
    "Log.info",
    "Log.warn",
    "Log.error",
    "Log.infoWith",
    "Log.warnWith",
    "Log.errorWith",
];

/// How evaluation stops early: an error, or control flow of handlers and `?`.
pub enum Ctl {
    Err(Error),
    /// A clause ended its `handle` with a value (or `?` returned early from the function around the handle).
    Abort {
        id: u64,
        value: Value,
        early: bool,
    },
    /// An operation that never returns, performed in a branch of a `Task` call for the `handle`
    /// around the call: it ends the branch and the call, and its clause runs at the `handle`.
    Raise {
        id: u64,
        op: String,
        args: Vec<Value>,
    },
    /// `?` on Err or None: the enclosing function returns the value.
    Early(Value),
}

impl From<Error> for Ctl {
    fn from(e: Error) -> Ctl {
        Ctl::Err(e)
    }
}

pub type R<T> = Result<T, Ctl>;

pub(crate) fn fail<T>(code: &str, msg: impl Into<String>) -> R<T> {
    Err(Ctl::Err(rt_error(code, msg)))
}

/// An error that came out of a function has left it, for the one that called it.
#[cold]
fn left(stop: &mut Ctl) {
    if let Ctl::Err(e) = stop {
        e.trace_mut().leave();
    }
}

/// An error that came out of `e` was there.
#[cold]
fn at(stop: &mut Ctl, e: &Expr, fr: &Frame) {
    if let (Ctl::Err(err), Some(owner)) = (stop, &fr.owner) {
        err.trace_mut().at(&fr.comp, owner, address(e));
    }
}

/// What a running definition can see besides its locals: its cycle (for cref), its
/// trait dictionaries, and the definition its code belongs to.
#[derive(Clone)]
pub(crate) struct Frame {
    pub(crate) comp: Str,
    pub(crate) dicts: Arc<[Value]>,
    pub(crate) owner: Option<Arc<Def>>,
}

/// An installed handler of an effect.
pub(crate) struct Handler {
    pub(crate) eff: String,
    pub(crate) id: u64,
    /// The `handle` expression, for its clauses.
    handle: Option<ExprRef>,
    env: Env,
    fr: Frame,
    has_state: bool,
    state: RefCell<Value>,
    /// A builtin handler (catch): its operation ends the handle with Err(the argument).
    native: bool,
    /// The rest of each clause that resumed with `let rest = resume(v); ...`, innermost last: they
    /// run once the handled body is done, each given what the one after it ended with.
    afters: RefCell<Vec<(ExprRef, Env)>>,
}

impl Handler {
    /// The operations it has clauses for.
    pub(crate) fn ops(&self) -> impl Iterator<Item = &String> {
        let clauses = match self.handle.as_ref().map(|e| &e.get().k) {
            Some(ExprKind::Handle { ops, .. }) => &ops[..],
            _ => &[],
        };
        clauses.iter().map(|c| &c.op)
    }
}

/// What a `Task` branch is waiting on while it is suspended (see task.rs): whether it may be
/// dropped there when it is stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Wait {
    /// Nothing in particular (a yield to other requests, loading code): it may.
    Free,
    /// An effect that changes nothing (READ_OPS, Http.read): it may.
    Read,
    /// Any other effect: it finishes first, so nothing is cut off halfway.
    Write,
    /// Branches of its own: they stop themselves.
    Join,
}

/// Whether a branch stopped waiting on this effect could be dropped with nothing cut off halfway.
pub(crate) fn changes_nothing(op: &str) -> bool {
    READ_OPS.contains(&op) || op == "Http.read" || op == "Http.readStream"
}

/// The same for one call: a GET of a code store reads it, any other request may write.
fn only_reads(op: &str, args: &[Value]) -> bool {
    let method = || args.first().and_then(|req| req.field("method")).and_then(|m| m.as_str());
    changes_nothing(op) || (op == "CodeStore.serve" && method() == Some("GET"))
}

/// A branch's stop flag; a branch is stopped when its own or any enclosing branch's is set.
pub(crate) struct Stop {
    flag: Cell<bool>,
    parent: Option<Rc<Stop>>,
}

impl Stop {
    pub(crate) fn new(parent: Option<Rc<Stop>>) -> Rc<Stop> {
        Rc::new(Stop { flag: Cell::new(false), parent })
    }
    pub(crate) fn set(&self) {
        self.flag.set(true);
    }
    pub(crate) fn stopped(&self) -> bool {
        self.flag.get() || self.parent.as_ref().is_some_and(|p| p.stopped())
    }
}

/// What each `Task` branch of a run has of its own; everything else (definitions, the handler,
/// grants, fuel, the effect log, caches) its branches share. Swapped into the runtime while the
/// branch runs (`Runtime::swap_own`).
pub(crate) struct Own {
    handlers: Handlers,
    /// The handlers around the `Task` call: a branch may not perform an effect of the program's
    /// own that is handled there (its state would depend on timing).
    boundary: Handlers,
    in_branch: bool,
    deadline: Option<Deadline>,
    depth: u32,
    pub(crate) stop: Option<Rc<Stop>>,
    pub(crate) wait: Wait,
    at: Str,
    calls: u32,
    /// Effects performed so far in this branch: with `at`, an effect's position in a workflow's journal.
    effects: u32,
    /// The transaction it runs in, if it is in one (atomic.rs).
    transaction: Option<Rc<Atomic>>,
    /// The recipes being made here, innermost last, so one that waits on itself fails.
    making: Vec<Str>,
}

/// Where a `Task` call is made: what each of its branches starts with. It is noted when the call
/// is made, because a branch starts while the call waits, and what the branch that made the call
/// has of its own is not in the runtime then.
pub(crate) struct Caller {
    pub(crate) in_branch: bool,
    handlers: Handlers,
    deadline: Option<Deadline>,
    depth: u32,
    pub(crate) stop: Option<Rc<Stop>>,
    /// The call's position: the path of the branch that makes it, and the call's number there.
    at: String,
    transaction: Option<Rc<Atomic>>,
    making: Vec<Str>,
}

impl Caller {
    /// The state of the call's `i`th branch (from 0): it starts where the call is (handlers,
    /// deadline, call depth, transaction) and is stopped with it.
    pub(crate) fn branch(&self, i: usize) -> Own {
        Own {
            handlers: self.handlers.clone(),
            boundary: self.handlers.clone(),
            in_branch: true,
            deadline: self.deadline,
            depth: self.depth + crate::task::BRANCH_CALLS,
            stop: Some(Stop::new(self.stop.clone())),
            wait: Wait::Free,
            at: Arc::from(format!("{}.{}", self.at, i + 1)),
            calls: 0,
            effects: 0,
            transaction: self.transaction.clone(),
            making: self.making.clone(),
        }
    }
}

/// Where a transaction started: what is put back before its function runs again.
pub(crate) struct Start {
    calls: u32,
    effects: u32,
    /// The program's handlers around it, each with its state and how many clauses wait in it.
    handlers: Vec<(Rc<Handler>, Value, usize)>,
}

/// What calling a definition runs: its code (with its cycle's hash, and its edge if it has one),
/// or a jet.
#[derive(Clone)]
enum Called {
    Code(Arc<Def>, Str, Option<Arc<Edge>>),
    Jet(crate::jets::Jet),
}

/// A queued job's operation and its arguments, by the key and the row that a handler of `Db.write`
/// is given for it.
type QueuedJobs = HashMap<(String, String), (String, Vec<Value>)>;

pub struct Runtime {
    defs: Arc<dyn Defs>,
    handler: Arc<dyn EffectHandler>,
    pub(crate) granted: Option<HashSet<String>>,
    fuel: Cell<i64>,
    /// The steps it was given in all, and what gives a run like this more (`more_steps_with`).
    given: Cell<i64>,
    more_steps: Option<Arc<str>>,
    events: RefCell<Vec<EffectEvent>>,
    handlers: RefCell<Handlers>,
    impl_cache: RefCell<CodeMap<String, Value>>,
    /// Structural dictionaries already built in this run, by the `Derive` node that asked
    /// for them, with the dictionaries they were built from: the same node with the same
    /// dictionaries gives the same dictionary, so it is built once.
    derived: RefCell<CodeMap<usize, (Vec<Value>, Value)>>,
    /// Definitions this run has called, with their cycle's hash.
    def_cache: RefCell<CodeMap<String, Called>>,
    /// Shapes of the named types this run has walked values by, by hash (one per arguments).
    shapes: RefCell<CodeMap<String, Vec<Rc<Shape>>>>,
    /// Whether std definitions with a jet run natively (see jets.rs). Always, except in the
    /// tests that compare each jet with its definition.
    jets: bool,
    /// The (shared) empty dictionary list.
    pub(crate) no_dicts: Arc<[Value]>,
    next_id: Cell<u64>,
    /// What this run noted of the parts of a test, if it runs a copy that notes them.
    notes: Option<RefCell<Vec<Note>>>,
    /// Whether this run keeps wall-clock time (a server's), so a deadline can be set.
    keeps_time: bool,
    /// The most memory a call may hold, when the program counts it (memory.rs).
    memory_limit: Option<usize>,
    /// When the innermost `Layer.timeout` running now gives up, or the server does.
    deadline: Cell<Option<Deadline>>,
    /// The id that `Layer.requestId` gave the request running now, for the lines it logs.
    request: RefCell<Option<String>>,
    /// The request ids this run numbered (`req-1`, ...) when it does not keep time.
    request_ids: Cell<u64>,
    /// Whether definitions run as compiled bytecode (compile.rs) rather than by walking the tree.
    vm: bool,
    /// Compiled calls in progress, tail calls not counted (see compile::MAX_CALL_DEPTH).
    pub(crate) depth: Cell<u32>,
    pub(crate) max_depth: Cell<u32>,
    /// A register stack kept for the next closure that a builtin calls (`call_vm`), so a
    /// `List.map` over many items doesn't fetch one from the thread's pool each time.
    pub(crate) spare: Cell<Vec<Value>>,
    /// Recipes this run linked in markup (`<img src={recipe}>`), for the server to note so it
    /// can make them when their URL is asked for.
    linked: RefCell<Vec<Arc<DerivedVal>>>,
    /// How many constants are being computed, and every recipe linked since the first of them began.
    linking: RefCell<(usize, Vec<Arc<DerivedVal>>)>,
    /// The running branch's own state (see `Own`): the handlers around its `Task` call, whether
    /// it is a branch, its stop flag, what it waits on, its position, its `Task` calls so far, ...
    boundary: RefCell<Handlers>,
    in_branch: Cell<bool>,
    stop: RefCell<Option<Rc<Stop>>>,
    wait: Cell<Wait>,
    at: RefCell<Str>,
    calls: Cell<u32>,
    effects: Cell<u32>,
    transaction: RefCell<Option<Rc<Atomic>>>,
    making: RefCell<Vec<Str>>,
    /// Branches of this run started and not yet ended, for the cap on them (task.rs).
    pub(crate) branches: Cell<usize>,
    /// A workflow's journal (durable.rs): with one, every granted effect is answered from it or recorded in it.
    journal: Option<Arc<dyn crate::durable::Journal>>,
    /// Jobs queued where a handler in the program wraps Db.write, until it writes them (`job_via_core`).
    queued: RefCell<QueuedJobs>,
    /// Where `Stream.write` sends, while the body of a `Response.stream` runs (`run_stream_body`).
    sink: RefCell<Option<Sink>>,
    /// Where the body of the request being served comes from, if the route reads it itself (receive.rs).
    incoming: RefCell<Option<Arc<dyn Incoming>>>,
}

/// Where a streamed answer's parts go: the server sends each one on (waiting while the client
/// is slow), a test keeps them. Err when the client has gone, which stops the body.
pub type Sink = Arc<dyn Fn(Vec<u8>) -> Result<(), String> + Send + Sync>;

/// The error a body gets when its client has gone; the server stops it quietly.
pub const CLIENT_GONE: &str = "clientGone";

/// The fuel of a run that no request waits for: a job, a scheduled run, or the making of a recipe
/// that a page links. What such a run waits for itself, it pays for (`Derive.get`). It is about a
/// minute of work, or 16 megapixels of AVIF.
pub const BACKGROUND_FUEL: i64 = 1_000_000_000;

/// The steps for a function that somebody runs by hand (`shadow run`): as many as it gets on a
/// server, where only what runs in the background may wait for recipes.
pub fn fuel_by_hand(f: &Type) -> i64 {
    let waits = matches!(f, Type::Fn { eff, .. } if eff.iter().any(|e| e == "Derive" || e.starts_with("Derive<")));
    if waits { BACKGROUND_FUEL } else { DEFAULT_FUEL }
}

/// How deep recipes may wait on recipes.
pub const MAX_DERIVE_DEPTH: usize = 64;

/// The error of a run that used up its steps: how it begins, before how many those were, and why
/// that may be, unless it was making a recipe.
const OUT_OF_FUEL: &str = "evaluation ran out of fuel after ";
const MAY_BE: &str = "an endless loop, or too much data for one run";

/// Whether runs use compiled code unless told otherwise: yes, unless `SHADOW_COMPILE=0`.
pub(crate) fn compile_default() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHADOW_COMPILE").map_or(true, |v| v != "0"))
}

impl Drop for Runtime {
    fn drop(&mut self) {
        crate::profile::flush();
    }
}

impl Runtime {
    pub fn new(defs: Arc<dyn Defs>, opts: RuntimeOptions) -> Runtime {
        Runtime {
            defs,
            handler: opts.handler,
            granted: opts.granted,
            linked: RefCell::new(Vec::new()),
            linking: Default::default(),
            fuel: Cell::new(opts.fuel.unwrap_or(DEFAULT_FUEL)),
            given: Cell::new(opts.fuel.unwrap_or(DEFAULT_FUEL)),
            more_steps: None,
            events: RefCell::new(Vec::new()),
            handlers: RefCell::new(None),
            impl_cache: RefCell::new(CodeMap::default()),
            derived: RefCell::new(CodeMap::default()),
            def_cache: RefCell::new(CodeMap::default()),
            shapes: RefCell::new(CodeMap::default()),
            jets: true,
            no_dicts: Arc::from(Vec::new()),
            next_id: Cell::new(0),
            notes: None,
            keeps_time: false,
            memory_limit: Some(crate::memory::DEFAULT_LIMIT),
            deadline: Cell::new(None),
            request: RefCell::new(None),
            request_ids: Cell::new(0),
            vm: compile_default() && !crate::profile::on(),
            depth: Cell::new(0),
            max_depth: Cell::new(0),
            spare: Cell::new(Vec::new()),
            boundary: RefCell::new(None),
            in_branch: Cell::new(false),
            stop: RefCell::new(None),
            wait: Cell::new(Wait::Free),
            at: RefCell::new(Arc::from("")),
            calls: Cell::new(0),
            effects: Cell::new(0),
            transaction: RefCell::new(None),
            making: RefCell::new(Vec::new()),
            branches: Cell::new(0),
            journal: None,
            queued: RefCell::new(HashMap::new()),
            sink: RefCell::new(None),
            incoming: RefCell::new(None),
        }
    }

    /// A run that uses compiled code (or the evaluator, with false), whatever SHADOW_COMPILE says.
    pub fn compiled(mut self, on: bool) -> Runtime {
        self.vm = on && self.jets && !crate::profile::on();
        self
    }

    pub fn is_compiled(&self) -> bool {
        self.vm
    }

    /// A run of a copy of a test that notes what so many parts of it are (`shadow_lang::why`).
    pub fn noting(mut self, parts: usize) -> Runtime {
        self.notes = Some(RefCell::new(vec![Note::default(); parts]));
        self
    }

    /// What it noted, by the number of each part.
    pub fn notes(&self) -> Vec<Note> {
        self.notes.as_ref().map(|n| n.borrow().clone()).unwrap_or_default()
    }

    /// A run that keeps wall-clock time: `Layer.timeout` sets a deadline in it. Only a server
    /// answering a request makes one; everywhere else a timeout layer just runs what it wraps.
    pub fn keeping_time(mut self) -> Runtime {
        self.keeps_time = true;
        self
    }

    /// What sets another limit on the steps of a run like this, `shadow env set live --request-steps`,
    /// for the error of one that used up its own.
    pub fn more_steps_with(mut self, command: &Arc<str>) -> Runtime {
        self.more_steps = Some(command.clone());
        self
    }

    /// Stop a call that comes to hold more than `bytes` more memory than when it began (None: no
    /// limit), instead of `memory::DEFAULT_LIMIT`. Counted only in a program whose allocator is
    /// `memory::Counting`.
    pub fn memory_limit(mut self, bytes: Option<usize>) -> Runtime {
        self.memory_limit = bytes;
        self
    }

    /// A workflow's run: its effects are answered from this journal and recorded in it (durable.rs).
    pub fn with_journal(mut self, j: Arc<dyn crate::durable::Journal>) -> Runtime {
        self.journal = Some(j);
        self
    }

    pub(crate) fn journal(&self) -> Option<&Arc<dyn crate::durable::Journal>> {
        self.journal.as_ref()
    }

    /// The running branch's path ("" outside any `Task` branch).
    pub(crate) fn at_path(&self) -> Str {
        self.at.borrow().clone()
    }

    /// Count one more effect of the running branch, and give its number (from 1).
    pub(crate) fn next_effect(&self) -> u32 {
        let n = self.effects.get() + 1;
        self.effects.set(n);
        n
    }

    /// A run that evaluates every definition as written, jets or not (for checking jets).
    pub fn without_jets(mut self) -> Runtime {
        self.jets = false;
        self.vm = false;
        self
    }

    /// Take `n` steps at once (a run of compiled operations), as `step` takes one.
    #[inline]
    pub(crate) fn charge_steps(&self, n: i64) -> R<()> {
        let before = self.fuel.get();
        let f = before - n;
        self.fuel.set(f);
        if f < 0 {
            return self.out_of_fuel();
        }
        self.check_memory()?;
        if before / DEADLINE_STEPS != f / DEADLINE_STEPS {
            self.between_steps()?;
        }
        Ok(())
    }

    /// Take the steps that `units` of a builtin's work are worth, beside its call's own (cost.rs).
    #[inline]
    pub(crate) fn work(&self, units: usize) -> R<()> {
        if units < crate::cost::STEP {
            return Ok(());
        }
        self.charge_steps((units / crate::cost::STEP) as i64)
    }

    #[cold]
    fn out_of_fuel<T>(&self) -> R<T> {
        self.fuel.set(-1);
        fail("fuel", format!("{OUT_OF_FUEL}{} steps: {MAY_BE}{}", grouped(self.given.get()), self.how_to_get_more()))
    }

    fn how_to_get_more(&self) -> String {
        self.more_steps.as_ref().map(|command| format!(" (`{command}` sets another limit)")).unwrap_or_default()
    }

    /// `a == b`: a step for every eight pairs of values it compares, and it stops with the run.
    pub(crate) fn equal(&self, a: &Value, b: &Value) -> R<bool> {
        const PAIRS: usize = 8;
        let most = (self.fuel.get().max(0) as usize).saturating_mul(PAIRS).saturating_add(PAIRS - 1);
        let mut left = most;
        let Some(same) = equals_within(a, b, &mut left) else { return self.out_of_fuel() };
        let steps = (most - left) / PAIRS;
        if steps > 0 {
            self.charge_steps(steps as i64)?;
        }
        Ok(same)
    }

    pub(crate) fn no_dicts(&self) -> Arc<[Value]> {
        self.no_dicts.clone()
    }

    // ---------- branches (task.rs) ----------

    /// The running branch, as the one that makes the `Task` call with this number now.
    pub(crate) fn caller(&self, call: u32) -> Caller {
        let at = self.at.borrow();
        Caller {
            in_branch: self.in_branch.get(),
            handlers: self.handlers.borrow().clone(),
            deadline: self.deadline.get(),
            depth: self.depth.get(),
            stop: self.stop_flag(),
            at: if at.is_empty() { call.to_string() } else { format!("{at}.{call}") },
            transaction: self.transaction(),
            making: self.making.borrow().clone(),
        }
    }

    /// Exchange the runtime's own state with `o`'s: before a branch runs and after it stops.
    pub(crate) fn swap_own(&self, o: &mut Own) {
        std::mem::swap(&mut *self.handlers.borrow_mut(), &mut o.handlers);
        std::mem::swap(&mut *self.boundary.borrow_mut(), &mut o.boundary);
        o.in_branch = self.in_branch.replace(o.in_branch);
        o.deadline = self.deadline.replace(o.deadline);
        o.depth = self.depth.replace(o.depth);
        std::mem::swap(&mut *self.stop.borrow_mut(), &mut o.stop);
        o.wait = self.wait.replace(o.wait);
        std::mem::swap(&mut *self.at.borrow_mut(), &mut o.at);
        o.calls = self.calls.replace(o.calls);
        o.effects = self.effects.replace(o.effects);
        std::mem::swap(&mut *self.transaction.borrow_mut(), &mut o.transaction);
        std::mem::swap(&mut *self.making.borrow_mut(), &mut o.making);
    }

    /// Whether this is part of a recipe's work.
    pub(crate) fn makes_recipe(&self) -> bool {
        !self.making.borrow().is_empty()
    }

    /// Run a recipe's work: with the run's fuel, memory, time and stop flag, and none of its
    /// handlers. The run's journal and the positions in it are left as they were: a workflow that
    /// runs again finds the output made and does none of this.
    fn as_recipe<T>(&self, key: &str, work: impl FnOnce() -> T) -> T {
        let mut own = Own {
            handlers: None,
            boundary: None,
            in_branch: self.in_branch.get(),
            deadline: self.deadline.get(),
            depth: self.depth.get(),
            stop: self.stop_flag(),
            wait: self.wait.get(),
            at: self.at_path(),
            calls: 0,
            effects: 0,
            transaction: self.transaction(),
            making: self.making.borrow().iter().cloned().chain([Arc::from(key)]).collect(),
        };
        self.swap_own(&mut own);
        let r = work();
        self.swap_own(&mut own);
        r
    }

    // ---------- transactions (atomic.rs) ----------

    /// The transaction running now, the innermost if one is inside another.
    pub(crate) fn transaction(&self) -> Option<Rc<Atomic>> {
        self.transaction.borrow().clone()
    }

    pub(crate) fn set_transaction(&self, a: Option<Rc<Atomic>>) -> Option<Rc<Atomic>> {
        self.transaction.replace(a)
    }

    pub(crate) fn handler(&self) -> &Arc<dyn EffectHandler> {
        &self.handler
    }

    /// A table operation in the environment: in the transaction, if one is running.
    fn tables(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        match self.transaction() {
            Some(a) => a.perform(self, op, args),
            None => self.handler.perform(op, args),
        }
    }

    pub(crate) fn start(&self) -> Start {
        let mut handlers = Vec::new();
        let mut n = self.handlers.borrow().clone();
        while let Some(node) = n {
            if let Some(h) = node.handler() {
                handlers.push((h.clone(), h.state.borrow().clone(), h.afters.borrow().len()));
            }
            n = node.next.clone();
        }
        Start { calls: self.calls.get(), effects: self.effects.get(), handlers }
    }

    /// Put back all that `m` marked, for a transaction that runs again.
    pub(crate) fn back_to(&self, m: &Start) {
        self.calls.set(m.calls);
        self.effects.set(m.effects);
        for (h, state, afters) in &m.handlers {
            *h.state.borrow_mut() = state.clone();
            h.afters.borrow_mut().truncate(*afters);
        }
    }

    /// Put back the program's own handlers of `Db` for a transaction that failed: tables kept
    /// in a handler's state (a test's) are undone like those of a database.
    pub(crate) fn tables_back_to(&self, m: &Start) {
        for (h, state, afters) in m.handlers.iter().filter(|(h, ..)| h.eff == "Db") {
            *h.state.borrow_mut() = state.clone();
            h.afters.borrow_mut().truncate(*afters);
        }
    }

    /// Fail as an effect call would if `effect` is not granted here (`op` names the caller).
    pub(crate) fn require_granted(&self, effect: &str, op: &str) -> R<()> {
        if let Some(g) = &self.granted
            && !grant_covers(g.iter(), effect)
        {
            return Err(Ctl::Err(rt_error_with(
                "denied",
                format!("effect {effect} is not granted in this environment (called {op})"),
                &[("effect", effect), ("op", op)],
            )));
        }
        Ok(())
    }

    /// The number of the `Task` call being made now in the running branch (from 1).
    pub(crate) fn next_call(&self) -> u32 {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        n
    }

    /// What the running branch waits on, set around a wait (task.rs sets Join).
    pub(crate) fn set_wait(&self, w: Wait) -> Wait {
        self.wait.replace(w)
    }

    /// The running branch's stop flag, if it is a branch.
    pub(crate) fn stop_flag(&self) -> Option<Rc<Stop>> {
        self.stop.borrow().clone()
    }

    /// Fail if the running branch was stopped (a sibling failed, a race was won, a timeout passed).
    #[inline]
    pub(crate) fn check_stop(&self) -> R<()> {
        if let Some(s) = &*self.stop.borrow()
            && s.stopped()
        {
            return fail(crate::task::STOPPED, "this branch of a Task call was stopped");
        }
        Ok(())
    }

    /// A constant's value, remembered per thread (see `constant`).
    pub(crate) fn constant_of(&self, h: &str, compute: impl FnOnce() -> R<Value>) -> R<Value> {
        self.constant(h, compute)
    }

    /// Call a definition the general way (what compiled code does when it can't go straight there).
    pub(crate) fn apply_def_general(&self, h: &str, args: Vec<Value>) -> R<Value> {
        self.apply_def(h, None, args)
    }

    /// A dictionary expression of definition `owner`, as the evaluator finds it.
    pub(crate) fn eval_dict(&self, e: &Expr, comp: &Str, dicts: &Arc<[Value]>, owner: &Arc<Def>) -> R<Value> {
        self.dict(e, &Env::default(), &Frame { comp: comp.clone(), dicts: dicts.clone(), owner: Some(owner.clone()) })
    }

    /// Evaluate a node of definition `owner` by walking it, in this environment.
    pub(crate) fn eval_tree(&self, e: &Expr, env: &Env, comp: &Str, dicts: &Arc<[Value]>, owner: &Arc<Def>) -> R<Value> {
        self.eval(e, env, &Frame { comp: comp.clone(), dicts: dicts.clone(), owner: Some(owner.clone()) })
    }

    /// Take `n` more steps of fuel (a jet's work) and one for the call, failing as evaluation
    /// does when it runs out.
    pub(crate) fn charge(&self, n: usize) -> R<()> {
        self.charge_steps(n.min(i64::MAX as usize - 1) as i64 + 1)
    }

    /// May this run perform `effect`? Every effect, when the run grants all (a test).
    pub fn may(&self, effect: &str) -> bool {
        self.granted.as_ref().is_none_or(|g| grant_covers(g.iter(), effect))
    }

    pub fn keeps_time(&self) -> bool {
        self.keeps_time
    }

    /// The deadline in force, if any.
    pub fn deadline(&self) -> Option<Deadline> {
        self.deadline.get()
    }

    /// Set (or clear) the deadline. Ignored by a run that does not keep time.
    pub fn set_deadline(&self, d: Option<Deadline>) {
        if self.keeps_time {
            self.deadline.set(d);
        }
    }

    /// Move the server's own limit on a request back by `by`; a `Layer.timeout` stays as it is.
    pub(crate) fn push_default_deadline(&self, by: std::time::Duration) {
        if let Some(d) = self.deadline.get().filter(|d| d.default) {
            self.deadline.set(Some(Deadline { at: d.at + by, ..d }));
        }
    }

    /// Give a run `steps` more (receive.rs).
    pub(crate) fn refuel(&self, steps: i64) {
        self.fuel.set(self.fuel.get().saturating_add(steps));
        self.given.set(self.given.get().saturating_add(steps));
    }

    /// Fail if this run, or the branch that is running, is to stop.
    pub(crate) fn check_running(&self) -> R<()> {
        self.check_stop()?;
        self.check_time()
    }

    /// Read the body of the request being served from here; gives back where it came from before.
    pub fn set_incoming(&self, from: Option<Arc<dyn Incoming>>) -> Option<Arc<dyn Incoming>> {
        self.incoming.replace(from)
    }

    pub(crate) fn incoming(&self) -> Option<Arc<dyn Incoming>> {
        self.incoming.borrow().clone()
    }

    /// Whether the deadline in force has passed.
    pub fn late(&self) -> bool {
        self.deadline.get().is_some_and(|d| Instant::now() >= d.at)
    }

    pub(crate) fn check_time(&self) -> R<()> {
        if self.late() { fail(TIMEOUT, "the request ran out of time") } else { Ok(()) }
    }

    /// Set (or clear) the id of the request running now; returns the one it replaces.
    pub(crate) fn set_request(&self, id: Option<String>) -> Option<String> {
        self.request.replace(id)
    }

    /// Runs what goes on once the request `id` has its answer, such as the body of a stream. The lines
    /// that it logs and an error that ends it have the id, as below `Layer.requestId`.
    pub fn for_request<T>(&self, id: Option<&str>, run: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        let outer = self.set_request(id.map(String::from));
        let r = run();
        self.set_request(outer);
        r.map_err(|e| id.into_iter().fold(e, of_request))
    }

    /// A run that can do nothing but compute, for code that runs before anybody asks for something: a table's migrations and
    /// rules, a router, the pages that are always the same.
    pub fn pure(defs: Arc<dyn Defs>) -> Runtime {
        Runtime::new(defs, RuntimeOptions { handler: Arc::new(crate::handlers::NoEffects), granted: Some(HashSet::new()), fuel: Some(1_000_000) })
    }

    /// A new request id: random in a run that keeps time (a server's), numbered otherwise
    /// (`req-1`, `req-2`, ...), so a test's answers stay a function of its inputs.
    pub fn new_request_id(&self) -> String {
        if !self.keeps_time {
            self.request_ids.set(self.request_ids.get() + 1);
            return format!("req-{}", self.request_ids.get());
        }
        use sha2::Digest;
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let seed = format!("{now}:{n}:{}:{:p}", std::process::id(), &COUNT);
        hex::encode(&sha2::Sha256::digest(seed.as_bytes())[..12])
    }

    /// The effect calls this run made, in order.
    pub fn events(&self) -> Vec<EffectEvent> {
        self.events.borrow().clone()
    }

    pub fn fuel_left(&self) -> i64 {
        self.fuel.get()
    }

    pub fn defs(&self) -> &Arc<dyn Defs> {
        &self.defs
    }

    /// Call a definition by hash.
    pub fn call(&self, h: &str, args: Vec<Value>) -> Result<Value, Error> {
        self.call_value(&Value::fn_ref(h), args)
    }

    /// Call a function value.
    /// Run the body of a `Response.stream`, its `Stream.write`s going to `sink`.
    pub fn run_stream_body(&self, body: &Value, sink: Sink) -> Result<(), Error> {
        let before = self.sink.replace(Some(sink));
        let r = self.call_value(body, vec![]);
        self.sink.replace(before);
        r.map(|_| ())
    }

    pub fn call_value(&self, f: &Value, args: Vec<Value>) -> Result<Value, Error> {
        match crate::memory::limited(self.memory_limit, || self.apply(f, args)) {
            Ok(v) => Ok(v),
            Err(Ctl::Err(e)) => Err(e),
            Err(Ctl::Early(v)) => Ok(v),
            Err(Ctl::Abort { .. } | Ctl::Raise { .. }) => Err(rt_error("runtime", "a handler ended outside its handle")),
        }
    }

    /// The values of the rules above the table `h`.
    pub(crate) fn rules(&self, h: &str, table: &Arc<Def>) -> Result<Vec<Value>, Error> {
        let Def::Table(t) = &**table else { return Ok(vec![]) };
        let fr = Frame { comp: Arc::from(h), dicts: self.no_dicts.clone(), owner: Some(table.clone()) };
        match crate::memory::limited(self.memory_limit, || self.eval_args(&t.rules, &Env::default(), &fr)) {
            Ok(rules) => Ok(rules),
            Err(Ctl::Err(e)) => Err(e),
            Err(_) => Err(rt_error("runtime", "a rule ended before it gave a value")),
        }
    }

    // ---------- dictionaries ----------

    fn dicts(&self, ds: &[Expr], env: &Env, fr: &Frame) -> R<Vec<Value>> {
        let mut out = Vec::with_capacity(ds.len());
        for d in ds {
            out.push(self.dict(d, env, fr)?);
        }
        Ok(out)
    }

    /// A dictionary: a bound of the running definition, a structural one, or an impl applied to its own dictionaries.
    fn dict(&self, e: &Expr, env: &Env, fr: &Frame) -> R<Value> {
        match &e.k {
            ExprKind::Dict { i } => return Ok(fr.dicts.get(*i as usize).cloned().unwrap_or_default()),
            ExprKind::Derive { trait_, ty, d } => {
                let parts = DerivedDict::of(d);
                let mut ds = self.dicts(parts.params, env, fr)?;
                for o in parts.others {
                    if let ExprKind::Derive { d, .. } = &o.k {
                        ds.extend(self.dicts(d, env, fr)?);
                    }
                }
                let node = e as *const Expr as usize;
                if let Some((was, v)) = self.derived.borrow().get(&node)
                    && was.len() == ds.len()
                    && was.iter().zip(&ds).all(|(a, b)| same_dict(a, b))
                {
                    return Ok(v.clone());
                }
                // A Handler's dictionary has no methods; it carries the impls of Respond the
                // handler's value answers through (the value, the Ok, the Err), so a router
                // run in a test (Router.handle) answers as promote's route would.
                // After them, one dictionary per parameter, for the extractors that fill it.
                let v = if trait_ == "Handler" {
                    let n = ds.len().min(3);
                    let mut f = Fields::new();
                    f.insert("answers".into(), Value::list(ds[..n].to_vec()));
                    f.insert("extractors".into(), Value::list(ds[n..].to_vec()));
                    Value::rec(f)
                } else if trait_ == "Column" {
                    self.column_dict(ty)?
                } else if trait_ == "FieldAttribute" {
                    // Which type it is, for `Field.attributes` to find those of that type.
                    let Type::Named { h, .. } = ty else { return fail("runtime", "expected the type of an attribute") };
                    Value::rec(Fields::from_iter([("kind", Value::text(h.as_str()))]))
                } else {
                    let impls = parts.impls.iter().map(|i| self.impl_inside(i, fr)).collect::<R<_>>()?;
                    let others = parts.others.iter().zip(&ds[parts.params.len()..]).filter_map(|(o, v)| match &o.k {
                        ExprKind::Derive { trait_, ty, .. } => Some((trait_.clone(), ty.clone(), v.clone())),
                        _ => None,
                    });
                    let with = With { params: ds[..parts.params.len()].to_vec(), impls, others: others.collect() };
                    if trait_ == "Attributes" { attributes_dict(self, ty, &with)? } else { structural_dict(trait_, ty, &Arc::new(with))? }
                };
                self.derived.borrow_mut().insert(node, (ds, v.clone()));
                return Ok(v);
            }
            _ => {}
        }
        if let ExprKind::Ref { h, d: None } = &e.k {
            return self.impl_dict(h, vec![]);
        }
        let f = self.eval(e, env, fr)?;
        self.apply(&f, vec![])
    }

    /// The dictionary of a `Column` has no methods either: it holds the type, for `Field.cell`, and
    /// the values of one whose constructors take no arguments, for `Field.values`.
    fn column_dict(&self, t: &Type) -> R<Value> {
        let (of, nullable) = if let Type::Option { a } = t { (&**a, true) } else { (t, false) };
        let values = match self.column_type(of)? {
            ColumnType::Name(all) => {
                let all = all.iter().map(|n| Value::ctor(n, vec![]));
                Some(Value::list(if nullable { std::iter::once(Value::none()).chain(all.map(Value::some)).collect() } else { all.collect() }))
            }
            _ => None,
        };
        let of = Structural { trait_: "Column".into(), m: "of".into(), ty: t.clone(), with: Arc::default() };
        Ok(Value::rec(Fields::from_iter([("of", Value::Sd(Arc::new(of))), ("values", Value::opt(values))])))
    }

    fn column_type(&self, t: &Type) -> R<ColumnType> {
        let def = &mut |h: &str| Ok::<_, Ctl>(Some(self.type_def(h)?));
        ColumnType::of(t, def)?.map_or_else(|| fail("runtime", "not the type of a column"), Ok)
    }

    /// `Field.cell`: what a column holds for `v`, by the dictionary of its `Column`.
    pub(crate) fn cell_json(&self, column: &Value, v: &Value) -> R<Value> {
        let Some(Value::Sd(of)) = column.field("of") else { return fail("runtime", "expected a Column") };
        let (t, v) = match (&of.ty, v) {
            (Type::Option { .. }, Value::Ctor(c)) if c.a.is_empty() => return Ok(Value::json(serde_json::Value::Null)),
            (Type::Option { a }, Value::Ctor(c)) => (&**a, &c.a[0]),
            (t, v) => (t, v),
        };
        match crate::cells::Cell::of(&self.column_type(t)?, v) {
            Some(c) => Ok(Value::json(c.json())),
            None => fail("runtime", "expected a value of the column's type"),
        }
    }

    /// An impl that a structural dictionary uses for a type inside its own: what it is for.
    fn impl_inside(&self, e: &Expr, fr: &Frame) -> R<Impl> {
        let h = match &e.k {
            ExprKind::Ref { h, .. } => h.clone(),
            ExprKind::CRef { i, .. } => format!("{}.{i}", fr.comp),
            _ => return fail("runtime", "not an impl"),
        };
        let d = self.defs.get(&h)?;
        let Some(TermDef { sig: Type::Fn { ret, .. }, tparams, .. }) = d.as_term().map(|t| &**t) else {
            return fail("runtime", format!("{} is not an impl", short_hash(&h)));
        };
        let Type::Named { args: Some(head), .. } = &**ret else { return fail("runtime", format!("{} is not an impl", short_hash(&h))) };
        let bounds = flat_bounds(tparams.as_deref()).into_iter().map(|(i, t)| (i as u32, t)).collect();
        Ok(Impl { head: erase_effect_args(head.first().cloned().unwrap_or(Type::Unit)), bounds, h })
    }

    /// The dictionary that the impl `h` makes from those it needs.
    pub(crate) fn impl_dict(&self, h: &str, needs: Vec<Value>) -> R<Value> {
        if !needs.is_empty() {
            return self.apply(&Value::Fn(Arc::new(FnVal { h: h.to_string(), dicts: Some(needs) })), vec![]);
        }
        if let Some(v) = self.impl_cache.borrow().get(h) {
            return Ok(v.clone());
        }
        let v = self.apply(&Value::fn_ref(h), vec![])?;
        self.impl_cache.borrow_mut().insert(h.to_string(), v.clone());
        Ok(v)
    }

    // ---------- calls ----------

    pub(crate) fn apply(&self, f: &Value, args: Vec<Value>) -> R<Value> {
        if crate::profile::on() {
            let what = match f {
                Value::Fn(fv) => format!("fn {}", fv.h),
                Value::Builtin(b) => format!("builtin {}", b.name),
                _ => return self.apply_now(f, args),
            };
            return crate::profile::time(|| what, || self.apply_now(f, args));
        }
        self.apply_now(f, args)
    }

    /// `apply` with one argument, without a Vec when `f` is compiled.
    pub(crate) fn apply1(&self, f: &Value, a: Value) -> R<Value> {
        match f {
            Value::Clo(c) if c.vm.is_some() => self.call_vm(c, [a]),
            _ => self.apply(f, vec![a]),
        }
    }

    /// `apply` with two arguments, without a Vec when `f` is compiled.
    pub(crate) fn apply2(&self, f: &Value, a: Value, b: Value) -> R<Value> {
        match f {
            Value::Clo(c) if c.vm.is_some() => self.call_vm(c, [a, b]),
            _ => self.apply(f, vec![a, b]),
        }
    }

    fn apply_now(&self, f: &Value, args: Vec<Value>) -> R<Value> {
        match f {
            Value::Fn(fv) => self.apply_def(&fv.h, fv.dicts.as_deref(), args),
            Value::Clo(c) if c.vm.is_some() => self.call_vm(c, args),
            Value::Clo(c) => {
                self.apply_lam(c.lam.get(), c.env.clone(), Frame { comp: c.comp.clone(), dicts: c.dicts.clone(), owner: Some(c.lam.owner().clone()) }, args)
            }
            Value::Builtin(b) => self.builtin(&b.name, args, b.dicts.as_deref().unwrap_or(&[])),
            Value::Mk(c) => Ok(Value::Ctor(Arc::new(CtorVal { c: c.clone(), a: args }))),
            Value::Op(o) => self.perform_local(&o.eff, &o.op, args),
            Value::Sd(s) => self.structural(s, &args),
            Value::Scoped(s) => self.call_scoped(s, args),
            _ => fail("runtime", format!("cannot call {}", stringify(&to_json(f)))),
        }
    }

    /// A definition, and the cycle its code belongs to, as this run has seen them. Definitions
    /// never change under a hash, so each is looked up once per run.
    fn def_of(&self, h: &str) -> R<Called> {
        if let Some(x) = self.def_cache.borrow().get(h) {
            return Ok(x.clone());
        }
        let jet = if self.jets { crate::jets::jet(h) } else { None };
        if let Some(j) = jet {
            // A jet runs without the definition's code.
            let c = Called::Jet(j);
            self.def_cache.borrow_mut().insert(h.to_string(), c.clone());
            return Ok(c);
        }
        let d = self.defs.get(h)?;
        let comp: Str = match h.rfind('.') {
            Some(i) => Arc::from(&h[..i]),
            None => Arc::from(h),
        };
        let edge = d.as_term().and_then(|t| crate::regions::edge_of(&*self.defs, h, t));
        let c = Called::Code(d, comp, edge);
        self.def_cache.borrow_mut().insert(h.to_string(), c.clone());
        Ok(c)
    }

    /// Call the definition `h` with these dictionaries for its bounds.
    fn apply_def(&self, h: &str, dicts: Option<&[Value]>, args: Vec<Value>) -> R<Value> {
        let (d, comp, edge) = match self.def_of(h)? {
            Called::Code(d, comp, edge) => (d, comp, edge),
            Called::Jet(j) => return j(self, &args, dicts.unwrap_or_default()),
        };
        let Some(t) = d.as_term() else {
            return fail("runtime", format!("{} is a {}, not a function", short_hash(h), def_kind(&d)));
        };
        let dicts: Arc<[Value]> = match dicts {
            Some(ds) if !ds.is_empty() => ds.into(),
            _ => self.no_dicts.clone(),
        };
        if let Some(edge) = edge {
            // Its functions belong to one call of it, so it is never a constant.
            if self.stays(&edge, &args)? {
                return self.run_def(h, &d, t, comp, dicts, args, false);
            }
            return self.in_region(&edge, args, |args| self.run_def(h, &d, t, comp, dicts, args, false));
        }
        // A test is never a constant: it may use effects its type doesn't name.
        let constant = args.is_empty() && dicts.is_empty() && matches!(*d, Def::Fn(_)) && is_constant(&t.sig);
        self.run_def(h, &d, t, comp, dicts, args, constant)
    }

    /// Run the code of definition `h`, compiled if this run uses compiled code.
    #[allow(clippy::too_many_arguments)]
    fn run_def(&self, h: &str, d: &Arc<Def>, t: &TermDef, comp: Str, dicts: Arc<[Value]>, args: Vec<Value>, constant: bool) -> R<Value> {
        if self.vm
            && let Some(code) = crate::compile::code_for(h, d)
            && code.nparams as usize == args.len()
        {
            if constant {
                return self.constant(h, || self.run_code(code, None, dicts, args));
            }
            return self.run_code(code, None, dicts, args);
        }
        if constant {
            return self.constant(h, || self.apply_lam(&t.body, Env::default(), Frame { comp, dicts, owner: Some(d.clone()) }, args));
        }
        self.apply_lam(&t.body, Env::default(), Frame { comp, dicts, owner: Some(d.clone()) }, args)
    }

    /// The value of a pure definition that takes nothing: the same every time, since it is
    /// named by its hash and can do nothing but compute. It is computed once per thread, and
    /// each later call charges the fuel that computing it took, so a run takes the same fuel
    /// (and runs out at the same call) whether or not it was computed before. It notes the
    /// recipes that the value links too.
    fn constant(&self, h: &str, compute: impl FnOnce() -> R<Value>) -> R<Value> {
        /// Constants by hash: each value, the fuel computing it took and the recipes linked in it.
        type Constants = CodeMap<Box<str>, (Value, i64, Option<Arc<[Arc<DerivedVal>]>>)>;
        thread_local! {
            /// With and without jets (which take less fuel).
            static CONSTANTS: RefCell<[Constants; 2]> = RefCell::default();
        }
        const CONSTANTS_MAX: usize = 4096;
        let known = CONSTANTS.with(|c| c.borrow()[usize::from(self.jets)].get(h).cloned());
        if let Some((v, used, links)) = known {
            self.charge_steps(used)?;
            links.iter().flat_map(|l| l.iter()).for_each(|d| self.link(d));
            return Ok(v);
        }
        let before = self.fuel.get();
        let from = {
            let mut l = self.linking.borrow_mut();
            l.0 += 1;
            l.1.len()
        };
        let v = compute();
        let links = {
            let mut l = self.linking.borrow_mut();
            l.0 -= 1;
            // Another branch of a `Task` may have linked some meanwhile: noting those too does no harm.
            let mut seen = HashSet::new();
            let links: Vec<_> = l.1[from..].iter().filter(|d| seen.insert(&d.key)).cloned().collect();
            if l.0 == 0 {
                l.1.clear();
            }
            links
        };
        let v = v?;
        let used = before - self.fuel.get();
        CONSTANTS.with(|c| {
            let mut c = c.borrow_mut();
            let m = &mut c[usize::from(self.jets)];
            if m.len() >= CONSTANTS_MAX {
                m.clear();
            }
            m.insert(h.into(), (v.clone(), used, (!links.is_empty()).then(|| links.into())));
        });
        Ok(v)
    }

    fn apply_lam(&self, lam: &Expr, mut env: Env, fr: Frame, args: Vec<Value>) -> R<Value> {
        let ExprKind::Lam { body, .. } = &lam.k else { return fail("runtime", "a function's body is not a lambda") };
        for a in args {
            env = env.push(a);
        }
        let mut r = self.eval(body, &env, &fr);
        match &mut r {
            Err(Ctl::Early(v)) => return Ok(std::mem::take(v)),
            Err(stop) => left(stop),
            Ok(_) => {}
        }
        r
    }

    pub(crate) fn call_method(&self, dict: &Value, m: &str, args: Vec<Value>) -> R<Value> {
        match dict.field(m) {
            Some(f) => {
                let f = f.clone();
                self.apply(&f, args)
            }
            None => fail("runtime", format!("dictionary has no method {m}")),
        }
    }

    pub(crate) fn builtin(&self, name: &str, args: Vec<Value>, dicts: &[Value]) -> R<Value> {
        // Operators (`+`, `==`, `++`, ..: every builtin name this short) are pure: straight there.
        if name.len() <= 2
            && let Some(r) = builtins::operator(self, name, &args, dicts)
        {
            return r;
        }
        if let Some(r) = builtins::call_known(self, name, &args, dicts) {
            return r;
        }
        if name == NOTE
            && let (Some(notes), [part, v]) = (&self.notes, &args[..])
        {
            let mut notes = notes.borrow_mut();
            let when = notes.iter().filter_map(|n| n.when).max().map_or(0, |n| n + 1);
            if let Some(n) = part.as_int().and_then(|i| notes.get_mut(i as usize)) {
                *n = Note { when: Some(when), falses: n.falses + usize::from(matches!(v, Value::Bool(false))), value: v.clone() };
            }
            return Ok(v.clone());
        }
        if name == "Table.update" {
            return self.update(&args);
        }
        // The one that gives an Option had the name to itself once (`RENAMED` in shadow-lang).
        if name == "Table.atomic@1" {
            return self.atomic(args);
        }
        if name == "Table.atomic" {
            return self.try_atomic(args);
        }
        if name == "Table.attempt" {
            return self.attempt(args);
        }
        if name == "Derived.url" {
            // The URL a page links (as markup does), noted so the server can make it on first ask.
            let Some(Value::Derived(d)) = args.first() else { return fail("runtime", "Derived.url needs a recipe") };
            self.link(d);
            return Ok(Value::text(format!("/_shadow/d/{}", d.hex())));
        }
        if name == "Island.of" {
            return crate::island::of(self, &args);
        }
        if name.starts_with("Task.") {
            return self.task(name, args);
        }
        if name.starts_with("Stream.") {
            return self.stream_write(name, args);
        }
        if name == "Http.readStream" || name == "Http.sendStream" {
            return self.http_stream(name, args);
        }
        if matches!(name, "Request.readStream" | "Request.readForm" | "Files.receive") {
            return self.receive(name, args);
        }
        if name.starts_with("Durable.") {
            return self.durable(name, args);
        }
        // Secret.map runs the program's own function on the value: no handler can do that, so the
        // runtime does, and checks its grant (builtins.rs).
        if is_effect_op(name) && name != "Secret.map" {
            return self.perform(name, args);
        }
        if name == "catch" {
            let id = self.fresh_id();
            let h = Rc::new(Handler {
                eff: "Fail".into(),
                id,
                handle: None,
                env: Env::default(),
                fr: Frame { comp: Arc::from(""), dicts: Arc::from(Vec::new()), owner: None },
                has_state: false,
                state: RefCell::new(Value::Unit),
                native: true,
                afters: RefCell::new(Vec::new()),
            });
            let f = args.into_iter().next().unwrap_or_default();
            let (done, v) = self.with_handler(&h, || self.apply(&f, vec![]))?;
            return Ok(if done { Value::ctor("Ok", vec![v]) } else { v });
        }
        builtins::call(self, name, args, dicts)
    }

    // ---------- effects ----------

    pub(crate) fn record(&self, op: &str, args: Vec<Value>, result: Value) {
        let at = self.at.borrow().clone();
        self.event(EffectEvent { op: op.to_string(), args, result, at });
    }

    /// Log an effect performed: a transaction's go to the run's log once it ends.
    pub(crate) fn event(&self, e: EffectEvent) {
        match self.transaction() {
            Some(a) => a.event(e),
            None => self.events.borrow_mut().push(e),
        }
    }

    pub(crate) fn perform(&self, op: &str, args: Vec<Value>) -> R<Value> {
        // A stopped branch, or a run out of time, starts no new effect; one it has started
        // finishes (or, if it changes nothing, may be dropped while it waits: task.rs).
        self.check_stop()?;
        self.check_time()?;
        self.allowed_here(op)?;
        let transaction = self.transaction();
        // A read in a transaction is a use of its connection, which can't be cut off halfway.
        let w = self.wait.replace(if only_reads(op, &args) && transaction.is_none() { Wait::Read } else { Wait::Write });
        let journal = match &transaction {
            Some(a) => a.journal(),
            None => self.journal.clone(),
        };
        let journal = journal.filter(|_| self.making.borrow().is_empty());
        // What a handler in the program answers is not journaled: it runs again as any code
        // does, and the effects it performs itself are.
        let here = self.answered_here(op);
        let journal = journal.filter(|_| !here);
        // The table that rows come from, for a handler to pass them on.
        let rows_of = if op == "Db.read" && !here { args.first().cloned() } else { None };
        let r = crate::profile::time(
            || format!("effect {op}"),
            || match journal {
                Some(j) => self.perform_journaled(j.as_ref(), op, args, |args, key| self.perform_now(op, args, key)),
                None => self.perform_now(op, args, None),
            },
        );
        self.wait.set(w);
        let Some(t) = rows_of else { return r };
        let part = |r: &Value, name: &str, what: Sealed| Value::sealed(what, &t, r.field(name).cloned().unwrap_or_default());
        let row = |r: &Value| crate::plan::table_row(part(r, "key", Sealed::Key), part(r, "value", Sealed::Row));
        r.map(|rows| Value::list(rows.as_list().unwrap_or_default().iter().map(row).collect()))
    }

    /// Whether a handler in the program gets effect `op`, itself or as an operation of the Db core.
    pub(crate) fn answered_here(&self, op: &str) -> bool {
        let core = match op {
            _ if self.handlers.borrow().is_none() => return false,
            _ if op.starts_with("Jobs.enqueue") => Some("Db.write"),
            _ => table_core(op),
        };
        self.wrappers(op).next().is_some() || core.is_some_and(|c| self.wrappers(c).next().is_some())
    }

    /// A `Durable` operation outside a workflow: a test's handler may answer it; a server refuses it.
    pub(crate) fn perform_unjournaled(&self, op: &str, args: Vec<Value>) -> R<Value> {
        if self.granted.is_some() {
            return fail("runtime", format!("{op} runs only in a workflow (one started with Workflows.start)"));
        }
        self.check_stop()?;
        self.perform_now(op, args, None)
    }

    fn perform_now(&self, op: &str, args: Vec<Value>, key: Option<&str>) -> R<Value> {
        // These wait for nothing outside the run: the handler works on what it is given.
        if matches!(op.split_once('.'), Some(("Secrets" | "Random" | "Signing" | "Seal", _)))
            && let Some(units) = crate::cost::of(op).before
        {
            self.work(units(&args))?;
        }
        if op == "Http.forward" || op == "CodeStore.serve" {
            crate::receive::whole_body(op, args.get(usize::from(op == "Http.forward")).unwrap_or(&Value::Unit))?;
        }
        // Db.write names a table per change: each one's grant is checked.
        let effects = if op == "Db.write" { self.write_atoms(&args)? } else { vec![self.effect_atom(op, &args)?] };
        for effect in &effects {
            if let Some(g) = &self.granted
                && !grant_covers(g.iter(), effect)
            {
                if op == "Derive.get" {
                    return Err(Ctl::Err(rt_error_with(
                        "denied",
                        "a request never waits on a transform: link the recipe in markup, or wait on it in a job or schedule",
                        &[("effect", effect), ("op", op)],
                    )));
                }
                return Err(Ctl::Err(rt_error_with(
                    "denied",
                    format!("effect {effect} is not granted in this environment (called {op})"),
                    &[("effect", effect), ("op", op)],
                )));
            }
        }
        // A handler of Db.write may run its body again, or write nothing: what can't be undone
        // waits in a job, which goes in with its writes. (`allowed_here` checks `Table.atomic`.)
        if irreversible(op) && self.in_write_handler() {
            return fail(
                "runtime",
                format!(
                    "{op} ran inside a handler of Db.write, which may run its body again or write nothing: queue a job that does it instead, since Jobs.enqueue there goes in with its writes"
                ),
            );
        }
        if op.starts_with("Jobs.enqueue")
            && let Some(r) = self.job_via_core(op, &args)
        {
            return r;
        }
        // Inside a handler that wraps Db.read or Db.write, table operations are performed as
        // those, so the handler sees them.
        if let Some(core) = table_core(op)
            && let Some(r) = self.table_via_core(op, core, &args)
        {
            return r;
        }
        // A handler in the program that wraps this effect (`handle ... with Db { get(k) => .. }`)
        // gets the operation first; inside its clause the operation goes on outwards.
        if let Some(node) = self.wrapper_checked(op, op)? {
            return self.run_at(node, op, args);
        }
        let transaction = self.transaction();
        if let Some(a) = &transaction
            && let Some(r) = self.perform_later(a, op, &args)
        {
            return r;
        }
        match op {
            "Db.read" => {
                // The table's rows for a plan. `perform` seals them.
                let t = args.first().cloned().unwrap_or_default();
                let plan = self.unsealed(Sealed::Plan, args.get(1), &t)?;
                let rows = self.tables("Table.query", &[t, plan])?;
                self.record(op, args, Value::Int(rows.as_list().map_or(0, |l| l.len() as i64)));
                Ok(rows)
            }
            "Db.write" => {
                let changes = self.core_changes(args.first().unwrap_or(&Value::Unit))?;
                let n = changes.len();
                let part = |c: &Value, i: usize| c.as_list().and_then(|l| l.get(i)).cloned().unwrap_or_default();
                let (jobs, rows): (Vec<Value>, Vec<Value>) = changes.iter().cloned().partition(|c| is_jobs_table(&part(c, 0)));
                let jobs = self.queued_jobs(jobs.iter().map(|c| (part(c, 1), part(c, 3))))?;
                // Where jobs are kept apart from the tables, the jobs are queued once the rows are in.
                let later = !jobs.is_empty() && !self.handler.jobs_with_tables();
                let result = if !later {
                    self.tables("Table.write", &[Value::list(changes)])?
                } else if rows.is_empty() {
                    Value::Bool(true)
                } else {
                    self.tables("Table.write", &[Value::list(rows)])?
                };
                self.record(op, vec![Value::Int(n as i64)], result.clone());
                if result.truthy() {
                    for (id, (jop, jargs)) in jobs {
                        self.queued.borrow_mut().retain(|(q, _), _| *q != id);
                        if let Some(a) = &transaction {
                            a.after(Some(id), &jop, jargs, !later);
                        } else if later {
                            let r = self.handler.perform(&jop, &jargs)?;
                            self.record(&jop, jargs, r);
                        } else {
                            self.handler.jobs_went_in();
                            self.record(&jop, jargs, Value::Unit);
                        }
                    }
                }
                Ok(result)
            }
            "Net.connect" => {
                match args.first() {
                    Some(Value::Origin(o)) if o.url.starts_with("tcp://") => {}
                    Some(Value::Origin(o)) => {
                        return fail("runtime", format!("Net.connect opens tcp:// origins, such as `origin db = \"tcp://db.internal:5432\"` (got {})", o.url));
                    }
                    _ => return fail("runtime", "Net.connect needs an origin"),
                }
                // Only a grant naming this origin lets it reach a private address (a database on the internal network).
                let call = vec![args[0].clone(), Value::Bool(self.public_only(op, &args)?)];
                let result = self.handler.perform(op, &call)?;
                self.record(op, args, result.clone());
                Ok(result)
            }
            "Net.send" | "Net.recv" => {
                // The event keeps how much went each way, never the bytes (passwords, rows).
                let result = self.handler.perform(op, &args)?;
                let size = |v: &Value| match v {
                    Value::Bytes(b) => Value::Int(b.len() as i64),
                    Value::Ctor(c) => c.a.first().map(|x| if let Value::Bytes(b) = x { Value::Int(b.len() as i64) } else { x.clone() }).unwrap_or_default(),
                    other => other.clone(),
                };
                let shown = if op == "Net.send" { vec![args[0].clone(), size(args.get(1).unwrap_or(&Value::Unit))] } else { args.clone() };
                self.record(op, shown, size(&result));
                Ok(result)
            }
            "Http.forward" => {
                // The request as it is, to the same path on the origin: the handler gets the origin's URL.
                let origin = http_origin(op, args.first())?;
                let req = args.get(1).cloned().unwrap_or_default();
                let path = req.field("path").and_then(|p| p.as_str()).unwrap_or_default().to_string();
                if !path.starts_with('/') || path.starts_with("//") || path.chars().any(|c| c == '\\' || js_space(c)) {
                    return fail("runtime", format!("Http.forward forwards a request whose path is absolute, such as \"/docs\" (got {})", quote(&path)));
                }
                let call = vec![Value::text(&origin), req, Value::Bool(self.public_only(op, &args)?)];
                let result = self.handler.perform("Http.forward", &call)?;
                // The event keeps where it went and how it answered, not the request's headers (cookies, tokens).
                self.record("Http.forward", vec![Value::text(format!("{origin}{path}"))], result.field("status").cloned().unwrap_or_default());
                Ok(result)
            }
            "Http.read" | "Http.send" => {
                // A request to a path on the origin: the handler gets the origin's URL, the request
                // (with its credentials, if any) and whether only public addresses may be reached.
                let (origin, req, shown) = self.outbound(op, &args)?;
                let call = vec![Value::text(&origin), req, Value::Bool(self.public_only(op, &args)?)];
                let result = match key {
                    Some(k) if op == "Http.send" => self.handler.perform_keyed(op, &call, k)?,
                    _ => self.handler.perform(op, &call)?,
                };
                // The event keeps where it went and how it answered, not the request's headers or body.
                let answered = match &result {
                    Value::Ctor(c) if &*c.c == "Ok" => c.a.first().and_then(|r| r.field("status").cloned()).unwrap_or_default(),
                    Value::Ctor(c) => c.a.first().map(|f| Value::text(crate::http::failure_shown(f))).unwrap_or_default(),
                    other => other.clone(),
                };
                self.record(op, shown, answered);
                Ok(result)
            }
            "Derive.get" => {
                let Some(Value::Derived(d)) = args.first() else { return fail("runtime", "Derive.get needs a recipe") };
                let d = d.clone();
                let v = self.derive(&d).map_err(|e| match e {
                    // The one that took it, not those that wait for it.
                    Ctl::Err(e) if e.code == "fuel" && e.text.contains(MAY_BE) => Ctl::Err(rt_error(
                        "fuel",
                        format!(
                            "{OUT_OF_FUEL}{} steps, while it made a recipe (its work is {}). Making one counts as work of the run that waits for it: if there are many, queue a job for each, and make a large picture smaller before it is encoded{}",
                            grouped(self.given.get()),
                            short_hash(&d.work),
                            self.how_to_get_more()
                        ),
                    )),
                    e => e,
                })?;
                // The event names the recipe by its key; its output can be large.
                self.record(op, vec![Value::text(&d.key)], Value::Unit);
                Ok(v)
            }
            "Image.decode@1" => {
                let Some(Value::Asset(a)) = args.first() else { return fail("runtime", "Image.decode needs an image asset") };
                let sha = a.meta.sha256.clone();
                let bytes = self.asset_bytes(&sha)?;
                let units = images::work_of_decode(&bytes).map_err(|e| Ctl::Err(rt_error("runtime", e)))?;
                self.work(units)?;
                // The run keeps `bytes` and frees them itself: they count as what it holds.
                let file = bytes.clone();
                let img = aside(units, self.makes_recipe(), move || images::decode(&file), |r| r.as_ref().map_or(0, images::held))
                    .map_err(|e| Ctl::Err(rt_error("runtime", e)))?;
                drop(bytes);
                self.record(op, vec![Value::text(&sha)], Value::Unit);
                Ok(Value::Pixels(Arc::new(img)))
            }
            "Image.encode@1" => {
                let Some(Value::Pixels(p)) = args.first() else { return fail("runtime", "Image.encode needs decoded pixels") };
                let format = args.get(1).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                let quality = args.get(2).and_then(|v| v.as_int()).unwrap_or(0);
                let units = images::work_of_encode(p, &format, quality);
                self.work(units)?;
                let (p, to) = (p.clone(), format.clone());
                let work = move || images::encode(&p, &to, quality);
                let bytes = aside(units, self.makes_recipe(), work, |r| r.as_ref().map_or(0, Vec::capacity)).map_err(|e| Ctl::Err(rt_error("runtime", e)))?;
                let meta = shadow_core::asset::sniff(&format!("out.{}", if format == "jpeg" { "jpg" } else { &format }), &bytes)
                    .map_err(|e| Ctl::Err(rt_error("runtime", e)))?;
                // The environment keeps the bytes; the program gets an asset that names them.
                self.handler.perform("Derive.write", &[Value::Bytes(Arc::new(bytes)), Value::text(&meta.media)])?;
                self.record(op, vec![Value::text(&meta.sha256)], Value::Unit);
                Ok(Value::Asset(Arc::new(AssetVal { h: String::new(), meta })))
            }
            "Asset.text" => {
                let Some(Value::Asset(a)) = args.first() else { return fail("runtime", "Asset.text needs an asset") };
                if !(a.meta.media.starts_with("text/") || a.meta.media == "image/svg+xml" || a.meta.media == "application/json") {
                    return fail("runtime", format!("Asset.text reads text assets, not {}", a.meta.media));
                }
                let sha = a.meta.sha256.clone();
                let bytes = self.asset_bytes(&sha)?;
                self.charge(bytes.len() / 64)?;
                self.record(op, vec![Value::text(&sha)], Value::Unit);
                match std::str::from_utf8(&bytes) {
                    Ok(t) => Ok(Value::text(t)),
                    Err(_) => fail("runtime", "the asset is not UTF-8 text"),
                }
            }
            "Css.of" | "Js.of" => {
                // Text a recipe made, kept as a file like any other output.
                let text = args.first().and_then(|v| v.as_str()).unwrap_or_default().to_string();
                let name = if op == "Css.of" { "out.css" } else { "out.js" };
                self.charge(text.len() / 64)?;
                let meta = shadow_core::asset::sniff(name, text.as_bytes()).map_err(|e| Ctl::Err(rt_error("runtime", e)))?;
                self.handler.perform("Derive.write", &[Value::Bytes(Arc::new(text.into_bytes())), Value::text(&meta.media)])?;
                self.record(op, vec![Value::text(&meta.sha256)], Value::Unit);
                Ok(Value::Asset(Arc::new(AssetVal { h: String::new(), meta })))
            }
            "asPublic" => {
                // Like declassify: the event keeps the reason, never the value.
                let reason = args.get(1).cloned().unwrap_or_default();
                self.record(op, vec![Value::text("<labelled>"), reason], Value::text("<public>"));
                Ok(args.into_iter().next().unwrap_or_default())
            }
            "declassify" => {
                let reason = args.get(1).cloned().unwrap_or_default();
                self.record(op, vec![Value::text("<secret>"), reason], Value::text("<declassified>"));
                match args.into_iter().next() {
                    // An environment secret's value is with the server: it hands it over only here,
                    // and with it what a key derived from it is.
                    Some(k) if crate::crypto::is_sealed(&k) => {
                        self.work(crate::crypto::work_of_recipes(&k))?;
                        Ok(self.handler.perform("Secrets.reveal", &[k])?)
                    }
                    Some(Value::Secret(v)) => Ok((*v).clone()),
                    _ => Ok(Value::Unit),
                }
            }
            _ if op.starts_with("Log.") => {
                // The handler gets the message, its fields if it has any, and which request it is of.
                let request = self.request.borrow().as_ref().map(Value::text).unwrap_or_default();
                let given = |n: usize| args.get(n).cloned().unwrap_or_default();
                let result = self.handler.perform(op, &[given(0), given(1), request])?;
                self.record(op, args, result.clone());
                Ok(result)
            }
            _ => {
                if let (Some(what), Some(x)) = (carried(op), args.last()) {
                    check_kept(x, what)?;
                }
                let result = match key {
                    _ if op.starts_with("Table.") => self.tables(op, &args)?,
                    Some(k) => self.handler.perform_keyed(op, &args, k)?,
                    None => self.handler.perform(op, &args)?,
                };
                self.record(op, args, result.clone());
                Ok(result)
            }
        }
    }

    /// An asset's bytes: a source asset from the code store, or a file a recipe made.
    fn asset_bytes(&self, sha: &str) -> R<Arc<Vec<u8>>> {
        if let Some(b) = self.defs.asset_bytes(sha)? {
            return Ok(Arc::new(b));
        }
        match self.handler.perform("Derive.read", &[Value::text(sha)])? {
            Value::Ctor(c) if &*c.c == "Some" => match c.a.first() {
                Some(Value::Bytes(b)) => Ok(b.clone()),
                _ => fail("runtime", "Derive.read gave something other than bytes"),
            },
            _ => fail("runtime", format!("the bytes of asset {} are not in this environment", start(sha, 12))),
        }
    }

    /// Note a recipe linked in markup.
    pub(crate) fn link(&self, d: &Arc<DerivedVal>) {
        let mut constants = self.linking.borrow_mut();
        if constants.0 > 0 {
            constants.1.push(d.clone());
        }
        let mut l = self.linked.borrow_mut();
        if !l.iter().any(|x| x.key == d.key) {
            l.push(d.clone());
        }
    }

    /// The recipes this run linked in markup, taken.
    pub fn take_linked(&self) -> Vec<Arc<DerivedVal>> {
        std::mem::take(&mut *self.linked.borrow_mut())
    }

    /// Make (or find) a recipe's output, as `Derive.get` would: for promote, and for a server when
    /// its URL is asked for. The run is for this alone.
    pub fn realize(&self, d: &DerivedVal) -> Result<Value, Error> {
        crate::memory::limited(self.memory_limit, || self.derive(d)).map_err(|c| match c {
            Ctl::Err(e) => e,
            _ => rt_error("runtime", "a recipe's work ended early"),
        })
    }

    /// A recipe's output: the one the environment kept for its key, or else made now, and handed to
    /// the environment to keep (whoever keeps one first wins).
    fn derive(&self, d: &DerivedVal) -> R<Value> {
        if let Some(v) = self.derived(d)? {
            return Ok(v);
        }
        if self.making.borrow().iter().any(|k| **k == *d.key) {
            return fail("runtime", format!("recipe {} waits on its own output", d.key));
        }
        if self.making.borrow().len() >= MAX_DERIVE_DEPTH {
            return fail("runtime", format!("recipes wait on recipes more than {MAX_DERIVE_DEPTH} deep"));
        }
        let turn = if self.makes_recipe() { None } else { turns::of_recipe() };
        if turn.as_ref().is_some_and(|t| t.waited)
            && let Some(v) = self.derived(d)?
        {
            return Ok(v);
        }
        let out = self.as_recipe(&d.key, || {
            if d.work == crate::island::WORK {
                return self.island_script(&d.input);
            }
            let work = Value::Fn(Arc::new(FnVal { h: d.work.clone(), dicts: None }));
            self.apply(&work, vec![d.input.clone()])
        })?;
        writable(&out, "a recipe's output")?;
        if let Err(e) = recipe_json(&out) {
            return fail("runtime", format!("recipe {}: its output must be plain data ({e})", d.key));
        }
        Ok(self.handler.perform("Derive.keep", &[Value::text(&d.key), out])?)
    }

    /// The output that the environment keeps for a recipe, if there is one.
    fn derived(&self, d: &DerivedVal) -> R<Option<Value>> {
        let Value::Ctor(c) = self.handler.perform("Derive.lookup", &[Value::text(&d.key)])? else { return Ok(None) };
        let v = c.a.first().filter(|_| &*c.c == "Some");
        // An island's script is an asset that only this makes: anything else kept by its key is not one.
        let fits = |v: &Value| d.work != crate::island::WORK || matches!(v, Value::Asset(a) if a.h == crate::island::ASSET);
        Ok(v.filter(|v| fits(v)).cloned())
    }

    /// The script of an island (island.rs), kept as a file.
    fn island_script(&self, input: &Value) -> R<Value> {
        let js = crate::island::script(&*self.defs, input)?;
        let meta = shadow_core::asset::sniff("island.js", js.as_bytes()).map_err(|e| Ctl::Err(rt_error("runtime", e)))?;
        self.handler.perform("Derive.write", &[Value::Bytes(Arc::new(js.into_bytes())), Value::text(&meta.media)])?;
        Ok(Value::Asset(Arc::new(AssetVal { h: crate::island::ASSET.into(), meta })))
    }

    /// `Stream.write`, `Stream.writeBytes` and `Stream.event`: the next part of a streamed answer,
    /// sent on at once. Only the body of a `Response.stream` can write.
    fn stream_write(&self, op: &str, args: Vec<Value>) -> R<Value> {
        let Some(sink) = self.sink.borrow().clone() else {
            return fail("runtime", format!("{op} writes the body of a streamed answer: call it inside the function given to Response.stream"));
        };
        self.check_stop()?;
        self.allowed_here(op)?;
        let text = |i: usize| args.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let part = match op {
            "Stream.write" => text(0).into_bytes(),
            "Stream.writeBytes" => match args.first() {
                Some(Value::Bytes(b)) => b.to_vec(),
                _ => return fail("runtime", "Stream.writeBytes takes Bytes"),
            },
            "Stream.event" => crate::sse::frame(&text(0), &text(1))?.into_bytes(),
            _ => return fail("runtime", format!("unknown builtin {op}")),
        };
        self.charge(part.len() / 64 + 1)?;
        let w = self.wait.replace(Wait::Write);
        let r = sink(part);
        self.wait.set(w);
        match r {
            Ok(()) => Ok(Value::Unit),
            // The client went away: the body stops here, and the server says nothing of it.
            Err(_) => Err(Ctl::Err(rt_error(CLIENT_GONE, "the client went away; the streamed answer stopped"))),
        }
    }

    /// `Http.readStream` and `Http.sendStream`: the request goes out as with `Http.read` or
    /// `Http.send`; `start` gets the answer's status and headers, then `step` each part of its
    /// body as it comes, until either says `Stop` or the body ends. The handler holds the open
    /// answer (`Http.open`, `Http.next`, `Http.close`); the runtime runs the program's functions.
    fn http_stream(&self, op: &str, args: Vec<Value>) -> R<Value> {
        if self.journal.is_some() {
            return fail(
                "runtime",
                format!(
                    "{op} can't run in a workflow: a step that runs again after a crash can't read the same stream again; use Http.read or Http.send there"
                ),
            );
        }
        self.check_stop()?;
        self.allowed_here(op)?;
        let atom = self.effect_atom(op, &args)?;
        if let Some(g) = &self.granted
            && !grant_covers(g.iter(), &atom)
        {
            return Err(Ctl::Err(rt_error_with(
                "denied",
                format!("effect {atom} is not granted in this environment (called {op})"),
                &[("effect", &atom), ("op", op)],
            )));
        }
        if irreversible(op) && self.in_write_handler() {
            return fail(
                "runtime",
                format!("{op} ran inside a handler of Db.write, which may run its body again or write nothing: queue a job that does it instead"),
            );
        }
        if let Some(node) = self.wrapper_checked(op, op)? {
            return self.run_at(node, op, args);
        }
        let (origin, req, shown) = self.outbound(op, &args)?;
        let (start, step) = (args.get(2).cloned().unwrap_or_default(), args.get(3).cloned().unwrap_or_default());
        let kind = if op == "Http.readStream" { "read" } else { "send" };
        let call = vec![Value::text(&origin), req, Value::Bool(self.public_only(op, &args)?), Value::text(kind)];
        let waiting = if changes_nothing(op) { Wait::Read } else { Wait::Write };
        let w = self.wait.replace(waiting);
        let opened = self.handler.perform("Http.open", &call);
        self.wait.set(w);
        let opened = opened?;
        let (response, id) = match &opened {
            Value::Ctor(c) if &*c.c == "Ok" => {
                let o = c.a.first().cloned().unwrap_or_default();
                (o.field("response").cloned().unwrap_or_default(), o.field("stream").cloned().unwrap_or_default())
            }
            Value::Ctor(c) => {
                self.record(op, shown, c.a.first().map(|f| Value::text(crate::http::failure_shown(f))).unwrap_or_default());
                return Ok(opened);
            }
            other => return fail("runtime", format!("{op}: the handler answered {}", show_value(other))),
        };
        self.record(op, shown, response.field("status").cloned().unwrap_or_default());
        // However this ends (Stop, the end of the body, a failure, an error in `step`, a stopped
        // branch), the handler lets go of the answer.
        struct Close(Arc<dyn EffectHandler>, Value);
        impl Drop for Close {
            fn drop(&mut self) {
                let _ = self.0.perform("Http.close", std::slice::from_ref(&self.1));
            }
        }
        let _close = Close(self.handler.clone(), id.clone());
        let (mut more, mut state) = step_of(op, self.apply(&start, vec![response])?)?;
        while more {
            self.check_stop()?;
            let w = self.wait.replace(waiting);
            let part = self.handler.perform("Http.next", std::slice::from_ref(&id));
            self.wait.set(w);
            match part? {
                Value::Bytes(b) => (more, state) = step_of(op, self.apply(&step, vec![state, Value::Bytes(b)])?)?,
                Value::Unit => break,
                failed @ Value::Ctor(_) => return Ok(failed),
                other => return fail("runtime", format!("{op}: the handler answered {}", show_value(&other))),
            }
        }
        Ok(Value::ctor("Ok", vec![state]))
    }

    /// The checks of a request to an origin (Http.read, Http.send and their streams): its
    /// origin's URL, the request, and what its event shows (method and URL, and the secret's name).
    fn outbound(&self, op: &str, args: &[Value]) -> R<(String, Value, Vec<Value>)> {
        let origin = http_origin(op, args.first())?;
        let req = args.get(1).cloned().unwrap_or_default();
        crate::receive::whole_body(op, &req)?;
        let method = req.field("method").and_then(|m| m.as_str()).unwrap_or_default().to_string();
        if (op == "Http.read" || op == "Http.readStream") && method != "GET" && method != "HEAD" {
            return fail(
                "runtime",
                format!(
                    "{op} sends GET or HEAD, which change nothing elsewhere; a {method} request goes through Http.send or Http.sendStream, which perform Net"
                ),
            );
        }
        let path = req.field("path").and_then(|p| p.as_str()).unwrap_or_default().to_string();
        let same_origin =
            url::Url::parse(&origin).ok().and_then(|base| base.join(&path).ok()).map(|u| u.origin().ascii_serialization()) == Some(origin.clone());
        if !path.starts_with('/') || path.starts_with("//") || path.chars().any(|c| c == '@' || c == '\\' || js_space(c)) || !same_origin {
            return fail("runtime", format!("{op} sends a request whose path is absolute on {origin}, such as \"/v1/charges\" (got {})", quote(&path)));
        }
        let mut shown = vec![Value::text(format!("{method} {origin}{path}"))];
        if let Some(auth) = req.field("auth").filter(|a| !matches!(a, Value::Unit)) {
            // Credentials from a secret: the server puts the value onto the wire, and only if
            // the secret is for this origin. The event keeps the secret's name, not a value.
            self.require_granted("Secrets", op)?;
            shown.push(Value::text(crate::http::auth_shown(auth)));
        }
        Ok((origin, req, shown))
    }

    /// The effect a call performs, narrowed to its target: Db<table> for a table op, Http<origin> for Http.read,
    /// Net<origin> for Http.send, Http.forward and Net.connect.
    fn effect_atom(&self, op: &str, args: &[Value]) -> R<String> {
        let effect = effect_of_op(op);
        if (op.starts_with("Table.") || op == "Db.read")
            && let Some(Value::Fn(f)) = args.first()
        {
            let d = self.defs.get(&f.h)?;
            if let Def::Table(t) = &*d {
                return Ok(format!("{effect}<{}>", t.name));
            }
        }
        if calls_origin(op)
            && let Some(Value::Origin(o)) = args.first()
        {
            return Ok(format!("{effect}<{}>", o.url));
        }
        // A socket's operations are checked against the origin it was opened to.
        if op.starts_with("Net.")
            && let Some(o) = args.first().and_then(crate::net::socket_origin)
        {
            return Ok(format!("{effect}<{o}>"));
        }
        // Objects<key>: a grant narrowed to a prefix covers the keys under it.
        if let Some(t) = crate::objects::effect_target(op, args) {
            return Ok(t);
        }
        Ok(effect)
    }

    /// Whether a call on an origin may reach only addresses on the public internet: so when the
    /// environment grants no more than a bare `Http`/`Net` or `<public>`, or the code says no more
    /// (never in a run with no environment, such as a test or `shadow run`).
    fn public_only(&self, op: &str, args: &[Value]) -> R<bool> {
        let Some(g) = &self.granted else { return Ok(false) };
        if matches!(args.first(), Some(Value::Origin(o)) if o.public) {
            return Ok(true);
        }
        let atom = self.effect_atom(op, args)?;
        Ok(shadow_lang::core::public_only(g.iter(), &atom))
    }

    /// The grant each change of a Db.write needs: Db<table>.
    fn write_atoms(&self, args: &[Value]) -> R<Vec<String>> {
        let mut out = Vec::new();
        for c in args.first().and_then(|l| l.as_list()).unwrap_or_default() {
            let t = c.field("table").cloned().unwrap_or_default();
            let a = if is_jobs_table(&t) { "Jobs".to_string() } else { self.effect_atom("Table.get", &[t])? };
            if !out.contains(&a) {
                out.push(a);
            }
        }
        if out.is_empty() {
            out.push("Db".into());
        }
        Ok(out)
    }

    /// A job queued where a handler in the program wraps Db.write: one more change for that
    /// handler, to `JOBS_TABLE`, so the job is queued only if it writes it. None elsewhere.
    fn job_via_core(&self, op: &str, args: &[Value]) -> Option<R<Value>> {
        let around = self.wrapper_checked(op, "Db.write").transpose()?;
        Some((|| -> R<Value> {
            around?;
            let (id, body) = job_entry(op, args)?;
            self.queued.borrow_mut().insert((id.clone(), body.clone()), (op.to_string(), args.to_vec()));
            let t = Value::text(JOBS_TABLE);
            let mut fs = crate::value::Fields::new();
            fs.insert("expect".into(), Value::ctor("ExpectAny", vec![]));
            fs.insert("key".into(), Value::sealed(Sealed::Key, &t, Value::text(id)));
            fs.insert("then".into(), Value::ctor("ThenPut", vec![Value::sealed(Sealed::Row, &t, Value::text(body))]));
            fs.insert("table".into(), t);
            self.perform("Db.write", vec![Value::list(vec![Value::rec(fs)])])?;
            // Whether a job with this key is waiting already shows only once the changes are in.
            Ok(if op == "Jobs.enqueueOnce" { Value::Bool(true) } else { Value::Unit })
        })())
    }

    /// The definition of the table that `t` names.
    fn table_def(&self, t: &Value) -> R<Arc<Def>> {
        match t {
            Value::Fn(f) => Ok(self.defs.get(&f.h)?),
            _ => fail("runtime", "expected a table"),
        }
    }

    /// What is in `v`, which has to be `what` of the table `t`: a handler of `Db` may pass on what
    /// it got, but not to another table.
    fn unsealed(&self, what: Sealed, v: Option<&Value>, t: &Value) -> R<Value> {
        let name = |t: &Value| match self.table_def(t).as_deref() {
            Ok(Def::Table(d)) => format!("table {}", d.name),
            _ => "the queue of jobs".into(),
        };
        let same = |a: &Value| match (a, t) {
            (Value::Fn(a), Value::Fn(b)) => a.h == b.h,
            (a, b) => a.as_str().is_some() && a.as_str() == b.as_str(),
        };
        let part = match what {
            Sealed::Key => "a key",
            Sealed::Row => "a row",
            Sealed::Plan => "a plan",
        };
        match v.and_then(|v| v.unsealed(what)) {
            Some((of, v)) if same(of) => Ok(v.clone()),
            Some((of, _)) => {
                fail("runtime", format!("{part} of {} was passed on to {}: a handler of Db can pass it on only to where it came from", name(of), name(t)))
            }
            None => fail("runtime", format!("a handler of Db passed on something that is not {part} of {}", name(t))),
        }
    }

    /// A Db.write's changes as the environment's table store takes them: per change the table,
    /// the key, what must be there first (Unit for anything, else an Option of the row) and what
    /// to leave (an Option of the row, or Unit to only check).
    fn core_changes(&self, list: &Value) -> R<Vec<Value>> {
        let mut out = Vec::new();
        for c in list.as_list().unwrap_or_default() {
            let t = c.field("table").cloned().unwrap_or_default();
            let row = |field: &str, none: &str| match c.field(field) {
                Some(Value::Ctor(c)) if !c.a.is_empty() => self.unsealed(Sealed::Row, c.a.first(), &t).map(Value::some),
                Some(Value::Ctor(c)) if &*c.c == none => Ok(Value::none()),
                _ => Ok(Value::Unit),
            };
            let (key, expect, then) = (self.unsealed(Sealed::Key, c.field("key"), &t)?, row("expect", "ExpectAbsent")?, row("then", "ThenDelete")?);
            out.push(Value::list(vec![t, key, expect, then]));
        }
        Ok(out)
    }

    /// The jobs that changes to `JOBS_TABLE` stand for, given their keys and rows; of two with one
    /// key, the last. A handler may leave a job out, but what runs is what `Jobs.enqueue` was
    /// given: its caller has the job's effects, and its argument the type the job takes.
    fn queued_jobs(&self, changes: impl Iterator<Item = (Value, Value)>) -> R<IndexMap<String, (String, Vec<Value>)>> {
        let mut out = IndexMap::new();
        for (id, row) in changes {
            let entry = match &row {
                Value::Ctor(c) if &*c.c == "Some" => c.a.first().and_then(|x| x.as_str()),
                _ => None,
            };
            let named = (id.as_str().unwrap_or_default().to_string(), entry.unwrap_or_default().to_string());
            let Some(job) = self.queued.borrow().get(&named).cloned() else {
                return fail("runtime", "a handler of Db.write changed a job on its way to the queue: pass the change on once, as it is, or leave it out");
            };
            out.insert(named.0, job);
        }
        Ok(out)
    }

    /// A table operation as the Db core's Db.read or Db.write, when a handler in the program
    /// wraps that one; None otherwise (the operation goes to the environment as it is).
    fn table_via_core(&self, op: &str, core: &str, args: &[Value]) -> Option<R<Value>> {
        let read = core == "Db.read";
        let around = self.wrapper_checked(op, core).transpose()?;
        let t = args.first().cloned().unwrap_or_default();
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        Some((|| -> R<Value> {
            around?;
            if read {
                let wire = |k: &Value| crate::http::to_wire_json(k, 0).unwrap_or(serde_json::Value::Null);
                let ask = |plan: serde_json::Value| self.perform("Db.read", vec![t.clone(), Value::sealed(Sealed::Plan, &t, Value::json(plan))]);
                let key = |r: &Value| self.unsealed(Sealed::Key, r.field("key"), &t);
                let value = |r: &Value| self.unsealed(Sealed::Row, r.field("value"), &t);
                if op == "Table.getMany" {
                    // The rows come in any order, and a key without one gives None.
                    let name = |k: &Value| crate::tables::key_name(k).unwrap_or_default();
                    let keys = arg(1).as_list().unwrap_or_default().to_vec();
                    let mut found = HashMap::new();
                    for part in keys.chunks(crate::plan::MAX_PARAMS) {
                        let values: Vec<_> = part.iter().map(wire).collect();
                        let rows = ask(serde_json::json!({"cond": {"op": "in", "path": ["$key"], "values": values}}))?;
                        for r in rows.as_list().unwrap_or_default() {
                            found.insert(name(&key(r)?), value(r)?);
                        }
                    }
                    return Ok(Value::list(keys.iter().map(|k| Value::opt(found.get(&name(k)).cloned())).collect()));
                }
                let rows = ask(match op {
                    "Table.get" => serde_json::json!({"cond": {"op": "eq", "path": ["$key"], "value": wire(&arg(1))}, "limit": 1}),
                    "Table.query" | "Table.queryCount" => crate::value::plain_json(&arg(1)),
                    _ => serde_json::json!({}),
                })?;
                let rows = rows.as_list().unwrap_or_default();
                return match op {
                    "Table.get" => Ok(Value::opt(rows.first().map(value).transpose()?)),
                    "Table.keys" => Ok(Value::list(rows.iter().map(key).collect::<R<Vec<_>>>()?)),
                    "Table.rows" => Ok(Value::list(rows.iter().map(value).collect::<R<Vec<_>>>()?)),
                    "Table.count" | "Table.queryCount" => Ok(Value::Int(rows.len() as i64)),
                    _ => Ok(Value::list(rows.iter().map(|r| Ok(crate::plan::table_row(key(r)?, value(r)?))).collect::<R<Vec<_>>>()?)),
                };
            }
            for v in args.iter().skip(1) {
                writable(v, "a row")?;
            }
            let put = |v: &Value| Value::ctor("ThenPut", vec![Value::sealed(Sealed::Row, &t, v.clone())]);
            let row = |o: &Value| match o {
                Value::Ctor(c) if &*c.c == "Some" => Some(c.a.first().cloned().unwrap_or_default()),
                _ => None,
            };
            let (expect, then) = match op {
                "Table.put" => (Value::ctor("ExpectAny", vec![]), put(&arg(2))),
                "Table.insert" => (Value::ctor("ExpectAbsent", vec![]), put(&arg(2))),
                "Table.delete" => (Value::ctor("ExpectAny", vec![]), Value::ctor("ThenDelete", vec![])),
                "Table.swap" => (
                    row(&arg(2)).map_or_else(|| Value::ctor("ExpectAbsent", vec![]), |r| Value::ctor("ExpectRow", vec![Value::sealed(Sealed::Row, &t, r)])),
                    row(&arg(3)).map_or_else(|| Value::ctor("ThenDelete", vec![]), |r| put(&r)),
                ),
                _ => return fail("runtime", format!("{op} cannot run inside a handler of Db.write")),
            };
            let mut f = crate::value::Fields::new();
            f.insert("expect".into(), expect);
            f.insert("key".into(), Value::sealed(Sealed::Key, &t, arg(1)));
            f.insert("table".into(), t);
            f.insert("then".into(), then);
            let ok = self.perform("Db.write", vec![Value::list(vec![Value::rec(f)])])?;
            Ok(match op {
                "Table.put" | "Table.delete" => Value::Unit,
                _ => ok,
            })
        })())
    }

    /// An id that no other handler has, in this run or any other: a function that is kept for
    /// later knows the handlers it was given under by these (regions.rs).
    fn fresh_id(&self) -> u64 {
        const BLOCK: u64 = 1024;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = self.next_id.get();
        let id = if id.is_multiple_of(BLOCK) { NEXT.fetch_add(BLOCK, Ordering::Relaxed) } else { id };
        self.next_id.set(id + 1);
        id
    }

    pub(crate) fn handlers(&self) -> Handlers {
        self.handlers.borrow().clone()
    }

    pub(crate) fn set_handlers(&self, h: Handlers) {
        *self.handlers.borrow_mut() = h;
    }

    /// The handler for a local effect performed now, and where it is: the innermost one, past
    /// those that a function given to a region doesn't see (regions.rs). Whether it is past the
    /// handlers a `Task` branch started with too (outside the branch).
    fn handler_for(&self, eff: &str) -> Option<(Rc<HNode>, bool)> {
        let boundary = if self.in_branch.get() { self.boundary.borrow().clone() } else { None };
        let mut outside = false;
        // Where a region was entered, while going past its handlers.
        let mut past: Option<Rc<HNode>> = None;
        let mut n = self.handlers();
        while let Some(node) = n {
            outside = outside || boundary.as_ref().is_some_and(|b| Rc::ptr_eq(b, &node));
            match (&node.what, &past) {
                (Mark::Handler(h), None) if h.eff == eff => return Some((node.clone(), outside)),
                (Mark::Leave { entry, by }, None) if !by.names.iter().any(|n| n == eff) => past = Some(entry.clone()),
                (Mark::Enter(_), Some(p)) if Rc::ptr_eq(p, &node) => past = None,
                _ => {}
            }
            n = node.next.clone();
        }
        None
    }

    /// Run an operation of a local effect with the handler for it.
    fn perform_local(&self, eff: &str, op: &str, args: Vec<Value>) -> R<Value> {
        let found = self.handler_for(eff);
        if let Some((node, true)) = &found
            && let Some(h) = node.handler().filter(|h| !h.native)
        {
            if self.never_returns(eff, op)? {
                return Err(Ctl::Raise { id: h.id, op: op.to_string(), args });
            }
            let name = self.effect_name(eff);
            return Err(Ctl::Err(rt_error_with(
                "runtime",
                format!(
                    "{name}.{op} ran in a branch of a Task call but is handled outside it: handle it inside the branch, since state shared between branches would depend on timing"
                ),
                &[("effect", &name), ("op", op)],
            )));
        }
        let Some((node, _)) = found else {
            let name = self.effect_name(eff);
            let shown = args.iter().map(show_value).collect::<Vec<_>>().join(", ");
            return Err(Ctl::Err(rt_error_with(
                "runtime",
                format!("unhandled effect: {name}.{op}({shown}) ran with no handler for it"),
                &[("effect", &name), ("op", op)],
            )));
        };
        self.run_at(node, op, args)
    }

    /// What a local effect was called when it was made.
    fn effect_name(&self, eff: &str) -> String {
        match self.defs.get(eff).as_deref() {
            Ok(Def::Type(td)) => plain_name(&td.name).to_string(),
            _ if is_builtin_typedef(eff) => eff.to_string(),
            _ => short_hash(eff),
        }
    }

    /// Whether operation `op` of a local effect never returns: it can only end the `handle` it is for.
    fn never_returns(&self, eff: &str, op: &str) -> R<bool> {
        let of = |td: &TypeDef| td.record.iter().flatten().any(|(n, t)| n == op && matches!(t, Type::Fn { ret, .. } if matches!(**ret, Type::Never)));
        Ok(match builtin_typedef(eff) {
            Some(td) => of(td),
            None => matches!(&*self.defs.get(eff)?, Def::Type(td) if of(td)),
        })
    }

    /// The handlers in the program that wrap the granted effect `op` belongs to with a clause for
    /// it, innermost first, and whether each is past the handlers a `Task` branch started with
    /// (outside the branch). Those that have ended are among them (`HNode::ended`). No other mark
    /// counts here: a handler around a granted effect sees all its body performs.
    fn wrappers<'a>(&self, op: &'a str) -> impl Iterator<Item = (Rc<HNode>, bool)> + use<'a> {
        let boundary = if self.in_branch.get() { self.boundary.borrow().clone() } else { None };
        let mut outside = false;
        HNode::chain(self.handlers()).filter_map(move |node| {
            outside = outside || boundary.as_ref().is_some_and(|b| Rc::ptr_eq(b, &node));
            let (eff, short) = op.split_once('.')?;
            node.answers(eff, short).then_some((node, outside))
        })
    }

    /// Whether a handler of Db.write is around the running code.
    fn in_write_handler(&self) -> bool {
        self.wrappers("Db.write").any(|(node, _)| node.handler().is_some())
    }

    /// The innermost handler wrapping `op`, performed as the operation `core`. Not one that has
    /// ended, nor one outside the running `Task` branch: its clauses (and their state) would see
    /// the branches' operations in an order that depends on timing.
    fn wrapper_checked(&self, op: &str, core: &str) -> R<Option<Rc<HNode>>> {
        let Some((node, outside)) = self.wrappers(core).next() else { return Ok(None) };
        node.ended(op)?;
        if outside {
            return fail(
                "runtime",
                format!(
                    "{core} ran in a branch of a Task call but a handler around the Task call wraps it: handle it inside the branch, since what the handler sees would depend on timing"
                ),
            );
        }
        Ok(Some(node))
    }

    /// Run handler `node`'s clause for `op` (or its short name), where its `handle` is.
    fn run_at(&self, node: Rc<HNode>, op: &str, args: Vec<Value>) -> R<Value> {
        let Some(h) = node.handler() else { return fail("runtime", "not a handler") };
        let op = op.rsplit_once('.').map_or(op, |(_, short)| short);
        // The clause runs where the `handle` is: its own effects go to the handlers around it.
        let prev = self.handlers.replace(node.next.clone());
        let r = self.run_clause(h, op, args);
        *self.handlers.borrow_mut() = prev;
        let r = r?;
        if let Value::Resume(rv) = r {
            if let Some(s) = &rv.s {
                *h.state.borrow_mut() = s.clone();
            }
            return Ok(rv.v.clone());
        }
        Err(Ctl::Abort { id: h.id, value: r, early: false })
    }

    fn run_clause(&self, h: &Rc<Handler>, op: &str, args: Vec<Value>) -> R<Value> {
        if h.native {
            let err = args.into_iter().next().unwrap_or_default();
            return Err(Ctl::Abort { id: h.id, value: Value::ctor("Err", vec![err]), early: false });
        }
        let Some(href) = &h.handle else { return fail("runtime", "a handler without clauses") };
        let ExprKind::Handle { ops, .. } = &href.get().k else { return fail("runtime", "a handler without clauses") };
        // Later clauses for the same operation win, as in a Map built from the list.
        let Some(c) = ops.iter().rev().find(|c| c.op == op) else { return fail("runtime", format!("no clause for {op}")) };
        let mut env = h.env.clone();
        if h.has_state {
            env = env.push(h.state.borrow().clone());
        }
        for a in args {
            env = env.push(a);
        }
        match self.eval_clause(h, href, &c.body, env) {
            Err(Ctl::Early(v)) => Err(Ctl::Abort { id: h.id, value: v, early: true }),
            Err(mut stop) => {
                left(&mut stop);
                Err(stop)
            }
            ok => ok,
        }
    }

    /// Evaluate a clause's body, walking its `let`s, `if`s and `match`es itself so that a
    /// `let rest = resume(v); ...` on the way can stop there: the resume goes back to the code
    /// that performed the operation, and the rest of the clause waits in the handler until the
    /// handled body is done. Steps and fuel are exactly those of `eval`.
    fn eval_clause(&self, h: &Rc<Handler>, href: &ExprRef, body: &Expr, env: Env) -> R<Value> {
        let mut e = body;
        let mut env = env;
        loop {
            match &e.k {
                ExprKind::Let { value, body, .. } if matches!(value.k, ExprKind::Resume { .. }) => {
                    let r = self.eval(value, &env, &h.fr)?;
                    h.afters.borrow_mut().push((ExprRef::new(href.owner(), body), env));
                    return Ok(r);
                }
                ExprKind::Let { value, body, .. } => {
                    let v = self.eval(value, &env, &h.fr)?;
                    env = env.push(v);
                    e = body;
                }
                ExprKind::If { c, t, e: el } => {
                    self.step()?;
                    e = if self.eval(c, &env, &h.fr)?.truthy() { t } else { el };
                }
                ExprKind::Match { scrut, cases, .. } => {
                    self.step()?;
                    let v = self.eval(scrut, &env, &h.fr)?;
                    let mut arm = None;
                    for c in cases {
                        let mut binds = Vec::new();
                        if match_pat(&c.pat, &v, &mut binds) {
                            arm = Some((c, binds));
                            break;
                        }
                    }
                    let Some((c, binds)) = arm else { return fail("runtime", "no match arm matched") };
                    for b in binds {
                        env = env.push(b);
                    }
                    e = &c.body;
                }
                _ => return self.eval(e, &env, &h.fr),
            }
        }
    }

    /// The rest of a `handle` expression `e` once its state's first value is known: run `body`
    /// (evaluated, or compiled code) with the handler installed, then the return clause. `env`
    /// holds the locals in scope at the `handle`; its clauses run on the evaluator in it.
    pub(crate) fn handle(&self, e: &Expr, env: &Env, fr: &Frame, init: Value, body: impl FnOnce() -> R<Value>) -> R<Value> {
        let ExprKind::Handle { eff, state, ret, .. } = &e.k else { return fail("runtime", "not a handler") };
        let Some(owner) = &fr.owner else { return fail("runtime", "a handler outside a definition") };
        let h = Rc::new(Handler {
            eff: eff.clone(),
            id: self.fresh_id(),
            handle: Some(ExprRef::new(owner, e)),
            env: env.clone(),
            fr: fr.clone(),
            has_state: state.is_some(),
            state: RefCell::new(init),
            native: false,
            afters: RefCell::new(Vec::new()),
        });
        let (done, mut v) = self.with_handler(&h, body)?;
        if let Some(ret) = ret.as_deref().filter(|_| done) {
            let ret: &HandleClause = ret;
            let mut env2 = env.clone();
            if h.has_state {
                env2 = env2.push(h.state.borrow().clone());
            }
            env2 = env2.push(v);
            v = self.eval(&ret.body, &env2, fr)?;
        }
        // Clauses that resumed mid-way finish now, innermost first, each with what the rest ended with.
        loop {
            let next = h.afters.borrow_mut().pop();
            let Some((rest, at)) = next else { return Ok(v) };
            v = self.eval(rest.get(), &at.push(v), fr)?;
        }
    }

    /// Run `body` with `h` installed; an abort from one of its clauses ends here with its value.
    fn with_handler(&self, h: &Rc<Handler>, body: impl FnOnce() -> R<Value>) -> R<(bool, Value)> {
        let prev = self.handlers.borrow().clone();
        *self.handlers.borrow_mut() = HNode::push(Mark::Handler(h.clone()), &prev);
        let r = body();
        *self.handlers.borrow_mut() = prev;
        let r = match r {
            Err(Ctl::Raise { id, op, args }) if id == h.id => self.run_clause(h, &op, args).and_then(|value| Err(Ctl::Abort { id, value, early: false })),
            r => r,
        };
        match r {
            Ok(v) => Ok((true, v)),
            Err(Ctl::Abort { id, value, early }) if id == h.id => {
                if early {
                    Err(Ctl::Early(value))
                } else {
                    Ok((false, value))
                }
            }
            Err(e) => Err(e),
        }
    }

    // ---------- evaluation ----------

    pub(crate) fn eval(&self, e: &Expr, env: &Env, fr: &Frame) -> R<Value> {
        // Fuel counts operations of the canonical bytecode (docs/compiling.md): one step per node
        // that is an operation; operands (literals, locals, references, `let` itself) are free.
        if costs_fuel(&e.k)
            && let Err(mut stop) = self.step()
        {
            at(&mut stop, e, fr);
            return Err(stop);
        }
        let mut r = crate::co::with_room(|| self.eval_node(e, env, fr)).unwrap_or_else(too_deep);
        if let Err(stop) = &mut r {
            at(stop, e, fr);
        }
        r
    }

    /// Take one step of fuel, failing when it runs out; between steps, check the deadline and let
    /// other requests on this thread run.
    #[inline]
    pub(crate) fn step(&self) -> R<()> {
        let f = self.fuel.get() - 1;
        self.fuel.set(f);
        if f < 0 {
            return self.out_of_fuel();
        }
        // What the last step built is checked here, so a run stops soon after it passes its
        // limit, by no more than one step's work.
        self.check_memory()?;
        // A run stops for time as it does for fuel: here, between steps, or before its next
        // effect (`perform`), so an effect call in progress finishes first (it may be a write;
        // cutting it off would not undo it).
        if f % DEADLINE_STEPS == 0 {
            self.between_steps()?;
        }
        Ok(())
    }

    /// Fail once the run holds more memory than its limit.
    #[inline]
    fn check_memory(&self) -> R<()> {
        if crate::memory::over() {
            return self.out_of_memory();
        }
        Ok(())
    }

    #[cold]
    fn out_of_memory(&self) -> R<()> {
        let limit = self.memory_limit.map(|n| format!(" of {} MiB", n >> 20)).unwrap_or_default();
        fail("limit", format!("evaluation used more memory than its limit{limit}"))
    }

    /// The checks made every DEADLINE_STEPS steps: the deadline, and a yield to other requests.
    #[cold]
    pub(crate) fn between_steps(&self) -> R<()> {
        // Freeing what another thread allocated (part of an answer) gives nothing back past the limit.
        if let Some(limit) = self.memory_limit {
            crate::memory::cap(limit);
        }
        self.check_time()?;
        self.check_stop()?;
        crate::co::tick_maybe();
        Ok(())
    }

    fn eval_args(&self, args: &[Expr], env: &Env, fr: &Frame) -> R<Vec<Value>> {
        let mut vs = Vec::with_capacity(args.len());
        for a in args {
            vs.push(self.eval(a, env, fr)?);
        }
        Ok(vs)
    }

    /// The arguments of a call on an origin, as the code around it says where that is (see [says_where]): its
    /// definition's signature or, in an impl, the type of the trait's method. `f` is the operation, in that code.
    fn as_said(&self, fr: &Frame, f: &Expr, op: &str, args: &[Expr], vs: &mut [Value]) -> R<()> {
        let Some(t) = fr.owner.as_ref().and_then(|d| if let Def::Fn(t) = &**d { Some(t) } else { None }) else { return Ok(()) };
        let said = match &t.impl_ {
            None => says_where(&t.sig, op, args),
            Some(im) => {
                let trait_ = self.defs.get(&im.trait_)?;
                let is_in = |e: &Expr| {
                    let mut found = false;
                    walk_expr(e, &mut |x| found |= std::ptr::eq(x, f));
                    found
                };
                let methods = if let ExprKind::Lam { body, .. } = &t.body.k { Some(body) } else { None };
                let methods = methods.and_then(|b| if let ExprKind::Record { fields, .. } = &b.k { Some(fields) } else { None });
                let method = methods.into_iter().flatten().find(|(_, e)| is_in(e)).map(|(n, _)| n);
                let types = trait_.as_type().and_then(|t| t.record.as_ref()).into_iter().flatten();
                types.into_iter().any(|(n, t)| Some(n) == method && says_where(t, op, args))
            }
        };
        if let Some(v) = vs.first_mut().filter(|_| !said) {
            only_public(v);
        }
        Ok(())
    }

    fn eval_node(&self, e: &Expr, env: &Env, fr: &Frame) -> R<Value> {
        match &e.k {
            ExprKind::Lit { v, .. } => Ok(lit(v)),
            ExprKind::FieldPath { names } => Ok(path_value(names)),
            ExprKind::Local { i } => Ok(env.get(*i).cloned().unwrap_or_default()),
            ExprKind::Ref { h, d } => Ok(Value::Fn(Arc::new(FnVal {
                h: h.clone(),
                dicts: match d {
                    Some(d) => Some(self.dicts(d, env, fr)?),
                    None => None,
                },
            }))),
            ExprKind::CRef { i, d } => Ok(Value::Fn(Arc::new(FnVal {
                h: format!("{}.{i}", fr.comp),
                dicts: match d {
                    Some(d) => Some(self.dicts(d, env, fr)?),
                    None => None,
                },
            }))),
            ExprKind::BRef { name, .. } => fail("runtime", format!("unhashed reference {name}")),
            ExprKind::Builtin { name, d } => Ok(Value::Builtin(Arc::new(BuiltinVal {
                name: name.clone(),
                dicts: match d {
                    Some(d) => Some(self.dicts(d, env, fr)?),
                    None => None,
                },
            }))),
            ExprKind::Method { m, d, .. } => {
                let Some(d) = d else { return fail("runtime", format!("method {m} has no impl (the definition was not checked)")) };
                let dict = self.dict(d, env, fr)?;
                Ok(dict.field(m).cloned().unwrap_or_default())
            }
            ExprKind::Dict { .. } | ExprKind::Derive { .. } => self.dict(e, env, fr),
            ExprKind::Call { f, args, .. } => {
                // short-circuit boolean operators
                if let ExprKind::Builtin { name, .. } = &f.k
                    && (name == "&&" || name == "||")
                    && args.len() == 2
                {
                    let l = self.eval(&args[0], env, fr)?;
                    if if name == "&&" { !l.truthy() } else { l.truthy() } {
                        return Ok(l);
                    }
                    return self.eval(&args[1], env, fr);
                }
                if !crate::profile::on() {
                    // A named definition or a builtin is called without making a function value first.
                    match &f.k {
                        ExprKind::Ref { h, d: None } => {
                            let vs = self.eval_args(args, env, fr)?;
                            return self.apply_def(h, None, vs);
                        }
                        ExprKind::Builtin { name, d: None } => {
                            let mut vs = self.eval_args(args, env, fr)?;
                            if calls_origin(name) {
                                self.as_said(fr, f, name, args, &mut vs)?;
                            }
                            return self.builtin(name, vs, &[]);
                        }
                        // A comparison by a dictionary is one operation too.
                        ExprKind::Builtin { name, d: Some(ds) } if name.len() <= 2 => {
                            let ds = self.dicts(ds, env, fr)?;
                            let vs = self.eval_args(args, env, fr)?;
                            return self.builtin(name, vs, &ds);
                        }
                        _ => {}
                    }
                }
                let fv = self.eval(f, env, fr)?;
                let mut vs = self.eval_args(args, env, fr)?;
                if let ExprKind::Builtin { name, .. } = &f.k
                    && calls_origin(name)
                {
                    self.as_said(fr, f, name, args, &mut vs)?;
                }
                self.apply(&fv, vs)
            }
            ExprKind::Lam { .. } => {
                let Some(owner) = &fr.owner else { return fail("runtime", "a lambda outside a definition") };
                Ok(Value::Clo(Arc::new(Closure { lam: ExprRef::new(owner, e), env: env.clone(), comp: fr.comp.clone(), dicts: fr.dicts.clone(), vm: None })))
            }
            ExprKind::Let { value, body, .. } => {
                let v = self.eval(value, env, fr)?;
                self.eval(body, &env.push(v), fr)
            }
            ExprKind::If { c, t, e: el } => {
                if self.eval(c, env, fr)?.truthy() {
                    self.eval(t, env, fr)
                } else {
                    self.eval(el, env, fr)
                }
            }
            ExprKind::Match { scrut, cases, .. } => {
                let v = self.eval(scrut, env, fr)?;
                for c in cases {
                    let mut binds = Vec::new();
                    if match_pat(&c.pat, &v, &mut binds) {
                        let mut env2 = env.clone();
                        for b in binds {
                            env2 = env2.push(b);
                        }
                        return self.eval(&c.body, &env2, fr);
                    }
                }
                fail("runtime", "no match arm matched")
            }
            ExprKind::Record { fields, .. } => {
                // The fields run in the order they are stored in, and a record holds them by name.
                let mut vs = Fields::with_capacity(fields.len());
                for (n, x) in fields {
                    vs.insert(n.as_str().into(), self.eval(x, env, fr)?);
                }
                Ok(Value::rec(vs))
            }
            ExprKind::Field { e: x, name } => {
                let r = self.eval(x, env, fr)?;
                Ok(r.field(name).cloned().unwrap_or_default())
            }
            ExprKind::Ctor { ctor, args, as_fn, .. } => {
                if *as_fn {
                    return Ok(Value::Mk(Arc::from(ctor.as_str())));
                }
                let mut a = Vec::with_capacity(args.len());
                for x in args {
                    a.push(self.eval(x, env, fr)?);
                }
                Ok(Value::ctor(ctor, a))
            }
            ExprKind::List { items } => {
                let mut out = Vec::with_capacity(items.len());
                for x in items {
                    out.push(self.eval(x, env, fr)?);
                }
                Ok(Value::list(out))
            }
            ExprKind::Hole { name } => {
                Err(Ctl::Err(rt_error_with("hole", format!("reached hole ?{}", if name.is_empty() { "hole" } else { name }), &[("hole", name)])))
            }
            ExprKind::Try { e: x } => {
                let v = self.eval(x, env, fr)?;
                if let Value::Ctor(c) = &v
                    && (&*c.c == "Ok" || &*c.c == "Some")
                {
                    return Ok(c.a.first().cloned().unwrap_or_default());
                }
                Err(Ctl::Early(v))
            }
            ExprKind::Op { eff, op } => Ok(Value::Op(Arc::new(OpVal { eff: eff.clone(), op: op.clone() }))),
            ExprKind::Origin { h } => {
                let d = self.defs.get(h)?;
                match d.as_type().and_then(|t| t.origin.clone()) {
                    Some(url) => Ok(Value::Origin(Arc::new(OriginVal { h: h.clone(), url, public: false }))),
                    None => fail("runtime", format!("{} is not an origin", short_hash(h))),
                }
            }
            ExprKind::Asset { h } => {
                let d = self.defs.get(h)?;
                match d.as_type().and_then(|t| t.asset.clone()) {
                    Some(meta) => Ok(Value::Asset(Arc::new(AssetVal { h: h.clone(), meta }))),
                    None => fail("runtime", format!("{} is not an asset", short_hash(h))),
                }
            }
            ExprKind::Signal { h } => {
                let d = self.defs.get(h)?;
                match d.as_type().filter(|t| t.signal.is_some()) {
                    Some(t) => Ok(crate::durable::signal_value(&t.name, h)),
                    None => fail("runtime", format!("{} is not a signal", short_hash(h))),
                }
            }
            // Only in the rules of a table, where nothing reads or writes the one it names.
            ExprKind::Table { name } => Ok(Value::fn_ref(name)),
            ExprKind::Resume { v, s } => {
                let v = self.eval(v, env, fr)?;
                let s = match s {
                    Some(s) => Some(self.eval(s, env, fr)?),
                    None => None,
                };
                Ok(Value::Resume(Arc::new(ResumeVal { v, s })))
            }
            ExprKind::Handle { state, body, .. } => {
                let init = match state {
                    Some(st) => self.eval(&st.init, env, fr)?,
                    None => Value::Unit,
                };
                self.handle(e, env, fr, init, || self.eval(body, env, fr))
            }
        }
    }

    // ---------- structural Eq, Order, Show, Hash, Render and forms ----------

    fn type_def(&self, h: &str) -> R<Arc<TypeDef>> {
        match builtin_typedef(h) {
            Some(td) => Ok(td.clone()),
            None => match &*self.defs.get(h)? {
                Def::Type(td) => Ok(td.clone()),
                _ => fail("runtime", format!("{} is not a type", short_hash(h))),
            },
        }
    }

    /// The shape of the named type `h<args>`, found once per run.
    pub(crate) fn shape_of(&self, h: &str, args: &[Type]) -> R<Rc<Shape>> {
        if let Some(s) = self.shapes.borrow().get(h).and_then(|ss| ss.iter().find(|s| s.args == args)) {
            return Ok(s.clone());
        }
        let td = self.type_def(h)?;
        // A parameter that is given nothing would be taken for one of the code around it.
        if !is_builtin_typedef(h) && leaves_open(&td, args) {
            return fail("runtime", format!("{} is given {} of the types it takes: save the code that names it again", td.name, args.len()));
        }
        let s = Rc::new(Shape { args: args.to_vec(), fields: FieldTypes::of(&td, h, args), td, defaults: OnceCell::new() });
        self.shapes.borrow_mut().entry(h.to_string()).or_default().push(s.clone());
        Ok(s)
    }

    fn structural(&self, f: &Structural, args: &[Value]) -> R<Value> {
        crate::structural::run(self, f, args)
    }
}

/// Whether evaluating this node is an operation of the canonical bytecode, and so takes a step
/// of fuel. Operands are free: literals, locals, references without dictionaries, builtins and
/// operations named as values, a dictionary of the running definition, origins, assets, signals, and
/// `let` (it only names a value). Every other node is one operation.
pub(crate) fn costs_fuel(k: &ExprKind) -> bool {
    !matches!(
        k,
        ExprKind::Lit { .. }
            | ExprKind::FieldPath { .. }
            | ExprKind::Local { .. }
            | ExprKind::Ref { d: None, .. }
            | ExprKind::CRef { d: None, .. }
            | ExprKind::Builtin { d: None, .. }
            | ExprKind::Op { .. }
            | ExprKind::Dict { .. }
            | ExprKind::Origin { .. }
            | ExprKind::Asset { .. }
            | ExprKind::Signal { .. }
            | ExprKind::Table { .. }
            | ExprKind::Let { .. }
            | ExprKind::Ctor { as_fn: true, .. }
    )
}

pub(crate) fn def_kind(d: &Def) -> &'static str {
    match d {
        Def::Fn(_) => "fn",
        Def::Test(_) => "test",
        Def::Type(_) => "type",
        Def::Table(_) => "table",
        Def::Lib(_) => "lib",
    }
}

/// A literal's value.
pub(crate) fn lit(v: &serde_json::Value) -> Value {
    use serde_json::Value as J;
    match v {
        J::Null => Value::Unit,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => Value::Int(json_int(n).unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64)),
        J::String(s) => Value::text(s),
        other => from_json(other).unwrap_or_default(),
    }
}

pub(crate) fn lit_eq(p: &serde_json::Value, v: &Value) -> bool {
    use serde_json::Value as J;
    match (p, v) {
        (J::Null, Value::Unit) => true,
        (J::Bool(a), Value::Bool(b)) => a == b,
        (J::Number(n), Value::Int(b)) => json_int(n) == Some(*b),
        (J::String(a), Value::Text(b)) => a.as_str() == &**b,
        _ => false,
    }
}

fn match_pat(p: &Pat, v: &Value, binds: &mut Vec<Value>) -> bool {
    match p {
        Pat::Wild => true,
        Pat::Bind { .. } => {
            binds.push(v.clone());
            true
        }
        Pat::Lit { v: l, .. } => lit_eq(l, v),
        Pat::Ctor { ctor, args, .. } => {
            let Value::Ctor(c) = v else { return false };
            if &*c.c != ctor.as_str() {
                return false;
            }
            args.iter().enumerate().all(|(i, ap)| match_pat(ap, c.a.get(i).unwrap_or(&Value::Unit), binds))
        }
    }
}

/// A named type with its arguments, as the structural walks use it.
pub(crate) struct Shape {
    pub td: Arc<TypeDef>,
    args: Vec<Type>,
    pub fields: FieldTypes,
    /// The values of its defaults, once a request leaves out a field that has one.
    defaults: OnceCell<HashMap<String, Value>>,
}

impl Shape {
    /// `#[default(0)] rank: Int`: what the field `f` is where a request leaves it out.
    pub(crate) fn default_of(&self, f: &str) -> Option<Value> {
        let all = self.td.defaults.as_ref()?;
        self.defaults.get_or_init(|| all.iter().filter_map(|(f, j)| Some((f.clone(), from_json(j).ok()?))).collect()).get(f).cloned()
    }

    /// The types of what variant `c` holds.
    pub(crate) fn variant(&self, c: &str) -> R<&[Type]> {
        match self.fields.variants.as_ref().and_then(|vs| vs.iter().find(|(n, _)| n == c)) {
            Some((_, ts)) => Ok(ts),
            None => fail("runtime", format!("no variant {c}")),
        }
    }
}

/// One more level of a walk that recurses over a value, guarded as `eval` is.
pub(crate) fn deeper<T>(f: impl FnOnce() -> R<T>) -> R<T> {
    crate::co::with_room(f).unwrap_or_else(too_deep)
}

/// What a run fails with when too many calls wait for one more.
pub const TOO_DEEP: &str = "calls are nested too deeply; one that is the last thing its function does takes no room";

/// What a run fails with when the stack has no room for one more level.
#[cold]
pub(crate) fn too_deep<T>() -> R<T> {
    fail("runtime", TOO_DEEP)
}

/// The `t` tag of a type, as messages name it.
pub(crate) fn type_tag(t: &Type) -> String {
    serde_json::to_value(t).ok().and_then(|v| v.get("t").and_then(|x| x.as_str()).map(String::from)).unwrap_or_default()
}

/// The most one encoding (a JSON or HTML document, a stored row) may build, in bytes. A value
/// shared in many places is written out each time, so a small value can encode to a huge one.
pub const MAX_ENCODED: usize = 64 * 1024 * 1024;

pub(crate) fn text_too_long<T>() -> R<T> {
    fail("limit", format!("a Text grew past {MAX_TEXT} characters"))
}

/// The UTF-8 size of `parts` joined with `sep`, checked against [MAX_TEXT] before anything is
/// built: a join allocates its whole result at once, so checking the result is too late.
pub(crate) fn joined_size<'a>(parts: impl Iterator<Item = &'a str> + Clone, sep: &str) -> R<usize> {
    let (mut bytes, mut n) = (0usize, 0usize);
    for p in parts.clone() {
        bytes = bytes.saturating_add(p.len());
        n += 1;
    }
    let bytes = bytes.saturating_add(sep.len().saturating_mul(n.saturating_sub(1)));
    // A Text's UTF-16 units are never more than its UTF-8 bytes, so only a longer result needs
    // counting; the count stops as soon as it is over.
    if bytes > MAX_TEXT {
        let between = utf16_len(sep);
        let mut units = 0usize;
        for (i, p) in parts.enumerate() {
            units = units.saturating_add(if i > 0 { between } else { 0 }).saturating_add(utf16_len(p));
            if units > MAX_TEXT {
                return text_too_long();
            }
        }
    }
    Ok(bytes)
}

/// [joined_size] for `n` copies of `t`.
pub(crate) fn repeated_size(t: &str, n: usize) -> R<usize> {
    let bytes = t.len().saturating_mul(n);
    if bytes > MAX_TEXT && utf16_len(t).saturating_mul(n) > MAX_TEXT {
        return text_too_long();
    }
    Ok(bytes)
}

/// Fail, before writing `v` out, if the result would be larger than [MAX_ENCODED]; `what`
/// names the result.
pub(crate) fn encodable(v: &Value, what: &str) -> R<()> {
    check_size(v, what).map_err(Ctl::Err)
}

/// [encodable] for data that is kept and read back (a row, a job's argument, a recipe's
/// output): it also may not nest more than [MAX_NESTING] deep.
pub(crate) fn writable(v: &Value, what: &str) -> R<()> {
    check_data(v, what).map_err(Ctl::Err)
}

/// An error when the value's encoding would pass `MAX_ENCODED`, for code outside the evaluator.
pub fn check_size(v: &Value, what: &str) -> Result<(), Error> {
    size_error(excess(v, MAX_ENCODED, usize::MAX), what)
}

/// [check_size], and the value may not nest more than [MAX_NESTING] deep either.
pub fn check_data(v: &Value, what: &str) -> Result<(), Error> {
    size_error(excess(v, MAX_ENCODED, MAX_NESTING), what)
}

/// [check_data] for what a server keeps until it is picked up: no secret may be in it, since it is
/// written down as it is, and nothing that is only there while the program runs. The checker sees
/// to that, but for code that is generic in the value.
pub fn check_kept(v: &Value, what: &str) -> Result<(), Error> {
    check_data(v, what)?;
    let Some(held) = v.unkept() else { return Ok(()) };
    Err(rt_error(
        "runtime",
        if held == "a secret" {
            let instead = "keep what the secret is found by, such as its name for Secrets.get, or the text that Seal.seal gives";
            format!("{what} holds a secret, and is written down as it is: {instead}")
        } else {
            format!("{what} holds {held}, which can't be written down and read back later: keep the data it is made from")
        },
    ))
}

/// What the last argument of `op` is, if a job, a workflow or a signal carries it.
fn carried(op: &str) -> Option<&'static str> {
    match op {
        "Jobs.enqueue" | "Jobs.enqueueAt" | "Jobs.enqueueOnce" => Some("a job's argument"),
        "Workflows.start" => Some("a workflow's argument"),
        "Workflows.signal" => Some("a signal's value"),
        _ => None,
    }
}

fn size_error(found: Option<Excess>, what: &str) -> Result<(), Error> {
    match found {
        None => Ok(()),
        Some(Excess::Size) => Err(rt_error("limit", format!("{what} grew past {} MiB", MAX_ENCODED >> 20))),
        Some(Excess::Depth) => Err(rt_error("limit", format!("{what} is nested more than {MAX_NESTING} deep"))),
    }
}

/// Size limits on what builtins build.
pub(crate) fn sized(v: Value) -> R<Value> {
    match &v {
        Value::Text(s) if s.len() > MAX_TEXT && utf16_len(s) > MAX_TEXT => text_too_long(),
        Value::List(xs) if xs.len() > MAX_LIST => fail("limit", format!("a List grew past {MAX_LIST} items")),
        _ => Ok(v),
    }
}

/// Whether two dictionaries are the same one (not just equal): dictionaries are records of
/// methods, shared by reference.
fn same_dict(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Rec(x), Value::Rec(y)) => Arc::ptr_eq(x, y),
        (Value::Obj(x), Value::Obj(y)) => Arc::ptr_eq(x, y),
        (Value::Unit, Value::Unit) => true,
        _ => false,
    }
}

/// A field path at run time: its names, outermost first.
pub(crate) fn path_value(names: &[String]) -> Value {
    Value::list(names.iter().map(Value::text).collect())
}

/// An effect that can't be undone, which a handler of Db.write must not perform (see perform_now).
fn irreversible(op: &str) -> bool {
    let eff = effect_of_op(op);
    eff != "Declassify" && shadow_lang::core::effect_info(&eff).is_some_and(|i| !i.reversible)
}

/// A random id for a job queued in a transaction.
fn job_id() -> String {
    use aes_gcm::aead::rand_core::RngCore;
    let mut b = [0u8; 12];
    aes_gcm::aead::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

/// A job queued in a transaction: its id there, and the `JobEntry` as JSON text. A key given to
/// enqueueOnce is the id, so the transaction queues it once.
pub(crate) fn job_entry(op: &str, args: &[Value]) -> R<(String, String)> {
    let int = |i: usize| args.get(i).and_then(|v| v.as_int());
    let (at, key, f, x) = match op {
        "Jobs.enqueue" => (None, None, args.first(), args.get(1)),
        "Jobs.enqueueAt" => (int(0), None, args.get(1), args.get(2)),
        _ => (None, args.first().and_then(|v| v.as_str()).map(str::to_string), args.get(1), args.get(2)),
    };
    let h = match f {
        Some(Value::Fn(f)) if f.dicts.is_none() => f.h.clone(),
        _ => return fail("runtime", "a job must be a named function (S0406)"),
    };
    x.zip(carried(op)).map_or(Ok(()), |(x, what)| check_kept(x, what))?;
    let arg = x.map(to_json).unwrap_or(serde_json::Value::Null);
    let max = crate::background::MAX_JOB_ARG;
    if arg.to_string().len() > max {
        return fail("runtime", format!("a job's argument is larger than {max} bytes as JSON; keep the data in a table and pass its key"));
    }
    let id = match &key {
        Some(k) => format!("once:{k}"),
        None => format!("job:{}", job_id()),
    };
    let entry = crate::background::JobEntry { f: h, arg, at: at.unwrap_or(0), key, enqueued: 0, hole: None };
    Ok((id, serde_json::to_string(&entry).unwrap_or_default()))
}

/// Does code with this signature say that a call of `op` in it may go where a grant lets it by name, to a private
/// address too? A bare `Net` says so, for whatever origin it gets. `Net<public>` says that it reaches public addresses,
/// and no more.
pub(crate) fn says_where(sig: &Type, op: &str, args: &[Expr]) -> bool {
    let Type::Fn { eff, .. } = sig else { return false };
    let any = effect_of_op(op);
    let says = |target: &str| eff.iter().any(|e| *e == format!("{any}<{target}>"));
    let named = match args.first().map(|a| &a.k) {
        // The checker holds code to the origin that it names, here or in the type of a function it returns. Code that
        // was saved before it did may say `Net<public>` instead.
        Some(ExprKind::Origin { h }) => says(h) || !says(PUBLIC),
        _ => false,
    };
    named || eff.contains(&any)
}

/// An origin that a call reaches only at a public address.
pub(crate) fn only_public(v: &mut Value) {
    if let Value::Origin(o) = v {
        *v = Value::Origin(Arc::new(OriginVal { h: o.h.clone(), url: o.url.clone(), public: true }));
    }
}

/// The URL of the http(s) origin an Http call names.
fn http_origin(op: &str, a: Option<&Value>) -> R<String> {
    match a {
        Some(Value::Origin(o)) if o.url.starts_with("http") => Ok(o.url.clone()),
        Some(Value::Origin(o)) => fail("runtime", format!("{op} needs an http:// or https:// origin; {} is for Net.connect", o.url)),
        _ => fail("runtime", format!("{op} needs an origin")),
    }
}
