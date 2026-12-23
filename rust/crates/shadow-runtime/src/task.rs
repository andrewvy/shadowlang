//! `Task.*`: several things at once inside one run (docs/concurrency.md).
//!
//! There are no future values: each `Task` function takes functions and gives back plain values,
//! and every branch it started has ended (finished, failed or been stopped) before it returns, so
//! nothing can be forgotten, stored, or outlive the request.
//!
//! Inside a coroutine (a server answering a request, a job) each branch runs in a child
//! coroutine on the same thread: while one waits on the store or the network the others run.
//! Branches share the run's definitions, handler, grants, fuel and effect log; what each has of
//! its own (local handlers, deadline, call depth, stop flag, position) is swapped into the
//! runtime while it runs (`Runtime::swap_own`). Everywhere else (tests, `shadow run`, promote)
//! the branches run one after the other in list order, so those stay deterministic. A branch takes
//! the same steps to start either way.
//!
//! The first failure stops the rest. A branch is stopped between effects: one waiting on an
//! effect that changes something finishes it first; one waiting on a read (or on nothing in
//! particular) is dropped where it waits, since nothing is cut off halfway.

use crate::co;
use crate::eval::{Caller, Ctl, Own, R, Runtime, Stop, Wait, fail};
use crate::value::*;
use std::any::Any;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

/// Most branches of one run waiting at once (a `Task` call always runs at least one of its own).
pub const MAX_WAITING: usize = 16;
/// Calls `Task.map` keeps in flight.
pub const MAP_AT_ONCE: usize = 8;
/// The longest `Task.timeout`, in ms: ten minutes, as for `Layer.timeout`.
pub const MAX_TIMEOUT_MS: i64 = 600_000;
/// How many calls a branch counts for in the depth of calls (`compile::MAX_CALL_DEPTH`). It has a
/// stack of its own, so only some 900 may be inside one another.
pub(crate) const BRANCH_CALLS: u32 = 20;
/// The error code a stopped branch ends with (never the answer of a `Task` call that finished).
pub const STOPPED: &str = "stopped";

/// One branch's work: a function and its arguments.
struct Work {
    f: Value,
    args: Vec<Value>,
}

impl Work {
    fn thunk(f: Value) -> Work {
        Work { f, args: Vec::new() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Every branch must succeed; results in list order.
    All,
    /// The first to succeed wins.
    Race,
}

/// How a call's branches ended.
enum Ended {
    All(Vec<Value>),
    Won(Value),
    Failed(Ctl),
    /// Only stopped branches: the call itself was stopped, or its timeout passed.
    Stopped,
}

type Panic = Box<dyn Any + Send>;

impl Runtime {
    /// Run a `Task` builtin.
    pub(crate) fn task(&self, name: &str, args: Vec<Value>) -> R<Value> {
        let mut args = args.into_iter();
        let mut arg = || args.next().unwrap_or_default();
        let thunks = |v: Value| -> R<Vec<Work>> {
            match v.as_list() {
                Some(fs) => Ok(fs.iter().cloned().map(Work::thunk).collect()),
                None => fail("runtime", format!("{name} takes a list of functions")),
            }
        };
        if matches!(name, "Task.race" | "Task.timeout") && self.journal().is_some() {
            return fail(
                "runtime",
                format!(
                    "{name} can't run in a workflow: which branch finishes first depends on timing, so running the workflow again would not take the same path. Use Durable.wait with a time limit, or Durable.all"
                ),
            );
        }
        match name {
            "Task.all" => {
                let works = thunks(arg())?;
                self.all(works, MAX_WAITING).map(Value::list)
            }
            "Durable.all" => {
                let works = thunks(arg())?;
                if works.is_empty() {
                    return Ok(Value::list(Vec::new()));
                }
                match self.group(Mode::All, works, MAX_WAITING, None, true)? {
                    Ended::All(vs) => Ok(Value::list(vs)),
                    Ended::Failed(c) => Err(c),
                    _ => fail(STOPPED, "this branch of a Task call was stopped"),
                }
            }
            "Task.both" => {
                let (f, g) = (arg(), arg());
                let mut out = self.all(vec![Work::thunk(f), Work::thunk(g)], 2)?.into_iter();
                let mut r = Fields::new();
                r.insert("first".into(), out.next().unwrap_or_default());
                r.insert("second".into(), out.next().unwrap_or_default());
                Ok(Value::rec(r))
            }
            "Task.map" | "Task.mapUpTo" => {
                let mut xs = arg();
                let limit = if name == "Task.mapUpTo" {
                    let mut limit = arg();
                    // Code that was saved before 1.0 may give the limit first.
                    if let Value::Int(_) = xs {
                        std::mem::swap(&mut xs, &mut limit);
                    }
                    match limit {
                        Value::Int(n) if (1..=MAX_WAITING as i64).contains(&n) => n as usize,
                        other => return fail("runtime", format!("Task.mapUpTo: the limit is 1 to {MAX_WAITING}, not {}", show_value(&other))),
                    }
                } else {
                    MAP_AT_ONCE
                };
                let f = arg();
                let Some(xs) = xs.as_list() else { return fail("runtime", format!("{name} takes a list")) };
                let works = xs.iter().map(|x| Work { f: f.clone(), args: vec![x.clone()] }).collect();
                self.all(works, limit).map(Value::list)
            }
            "Task.race" => {
                let works = thunks(arg())?;
                if works.is_empty() {
                    return fail("runtime", "Task.race needs at least one function");
                }
                match self.group(Mode::Race, works, MAX_WAITING, None, false)? {
                    Ended::Won(v) => Ok(v),
                    Ended::Failed(c) => Err(c),
                    _ => fail(STOPPED, "this branch of a Task call was stopped"),
                }
            }
            "Task.timeout" => {
                let ms = match arg() {
                    Value::Int(n) if (1..=MAX_TIMEOUT_MS).contains(&n) => n,
                    other => return fail("runtime", format!("Task.timeout: ms is 1 to {MAX_TIMEOUT_MS}, not {}", show_value(&other))),
                };
                let f = arg();
                match self.group(Mode::All, vec![Work::thunk(f)], 1, Some(ms), false)? {
                    Ended::All(mut vs) => Ok(Value::some(vs.pop().unwrap_or_default())),
                    Ended::Failed(c) => Err(c),
                    Ended::Stopped if self.stop_flag().is_some_and(|s| s.stopped()) => fail(STOPPED, "this branch of a Task call was stopped"),
                    _ => Ok(Value::none()),
                }
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    }

    fn all(&self, works: Vec<Work>, limit: usize) -> R<Vec<Value>> {
        if works.is_empty() {
            return Ok(Vec::new());
        }
        match self.group(Mode::All, works, limit, None, false)? {
            Ended::All(vs) => Ok(vs),
            Ended::Failed(c) => Err(c),
            _ => fail(STOPPED, "this branch of a Task call was stopped"),
        }
    }

    /// Run `works` as branches of one `Task` call, at most `limit` at once, and wait until every
    /// branch has ended. With `timeout_ms`, branches still running then are stopped. With
    /// `durable` (`Durable.all`), a branch that suspends (sleeps or waits in a workflow) does not
    /// stop the others: the call suspends once every branch has finished or suspended.
    fn group(&self, mode: Mode, works: Vec<Work>, limit: usize, timeout_ms: Option<i64>, durable: bool) -> R<Ended> {
        let caller = self.caller(self.next_call());
        if caller.in_branch && self.journal().is_some_and(|j| !j.nests()) {
            return fail(
                crate::durable::REPLAY,
                "this workflow was started by an older build of Shadowlang, which mixed up the effects of a Task call in a branch of another; start it again",
            );
        }
        self.work(works.len().saturating_mul(crate::cost::BRANCH))?;
        if timeout_ms.is_some() {
            self.require_granted("Clock", "Task.timeout")?;
        }
        if !co::in_coroutine() {
            return self.in_order(mode, &caller, works, durable);
        }
        let n = works.len();
        let memory = Rc::new(std::cell::Cell::new(crate::memory::left()));
        let start = memory.get();
        let g = Group {
            rt: self as *const Runtime,
            memory: memory.clone(),
            mode,
            caller,
            waiting: works.into_iter().enumerate().collect(),
            running: Vec::new(),
            results: if mode == Mode::All { vec![None; n] } else { Vec::new() },
            limit: limit.max(1),
            failed: None,
            won: None,
            panic: None,
            stopping: false,
            durable,
            suspended: Vec::new(),
            timer: timeout_ms.map(|ms| Box::pin(tokio::time::sleep(std::time::Duration::from_millis(ms as u64)))),
        };
        let before = self.set_wait(Wait::Join);
        // SAFETY (for the pointer in Group and its branches): this call does not return until
        // the group's future has finished or been dropped, so the runtime outlives every branch.
        // If the run itself is dropped while it waits here, its driver drops this future (and
        // with it every branch) before it unwinds the stack the runtime lives on (co::Live).
        let out: Result<Ended, Panic> = co::co_await(g);
        self.set_wait(before);
        // What the branches took counts against this run.
        crate::memory::replace(crate::memory::left() - (start - memory.get()));
        match out {
            Ok(e) => Ok(e),
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    /// The branches one after the other in list order, outside a coroutine. A race ends at the
    /// first that succeeds; a timeout never passes (there is no clock to race).
    fn in_order(&self, mode: Mode, caller: &Caller, works: Vec<Work>, durable: bool) -> R<Ended> {
        let mut out = Vec::with_capacity(works.len());
        let mut last = None;
        let mut suspended = Vec::new();
        for (i, w) in works.into_iter().enumerate() {
            let mut own = caller.branch(i);
            self.swap_own(&mut own);
            let r = self.apply(&w.f, w.args);
            self.swap_own(&mut own);
            match (mode, r) {
                (Mode::All, Ok(v)) => out.push(v),
                (Mode::All, Err(Ctl::Err(e))) if durable && crate::durable::is_suspended(&e) => {
                    suspended.extend(crate::durable::suspended(&e));
                    out.push(Value::Unit);
                }
                (Mode::All, Err(c)) => return Ok(Ended::Failed(c)),
                (Mode::Race, Ok(v)) => return Ok(Ended::Won(v)),
                (Mode::Race, Err(c)) => last = Some(c),
            }
        }
        if !suspended.is_empty() {
            return Ok(Ended::Failed(Ctl::Err(crate::durable::suspend_error(&crate::durable::merge(&suspended)))));
        }
        Ok(match last {
            Some(c) => Ended::Failed(c),
            None => Ended::All(out),
        })
    }
}

/// A branch's own state while it is suspended (swapped out of the runtime), with its stop flag.
struct Slot {
    own: RefCell<Own>,
    stop: Rc<Stop>,
}

struct Hooks {
    rt: *const Runtime,
    slot: Rc<Slot>,
}

impl co::Hooks for Hooks {
    fn swap(&self) {
        // SAFETY: see `Runtime::group`.
        let rt = unsafe { &*self.rt };
        rt.swap_own(&mut self.slot.own.borrow_mut());
    }

    fn abandon(&self) -> bool {
        self.slot.stop.stopped() && matches!(self.slot.own.borrow().wait, Wait::Free | Wait::Read)
    }
}

type Branch = Pin<Box<dyn Future<Output = Option<std::thread::Result<R<Value>>>>>>;

/// One `Task` call's branches, as one future the calling coroutine waits on.
struct Group {
    rt: *const Runtime,
    mode: Mode,
    /// The branch that made this call, which waits for it.
    caller: Caller,
    /// Not started yet, with their positions.
    waiting: VecDeque<(usize, Work)>,
    running: Vec<(usize, Rc<Slot>, Branch)>,
    results: Vec<Option<Value>>,
    limit: usize,
    /// All: the first failure. Race: the last.
    failed: Option<Ctl>,
    won: Option<Value>,
    panic: Option<Panic>,
    /// Every branch still running has been told to stop; none more starts.
    stopping: bool,
    /// `Durable.all`: suspended branches, which stop no one.
    durable: bool,
    /// What the run may still take of memory, shared by the branches.
    memory: Rc<std::cell::Cell<isize>>,
    suspended: Vec<crate::durable::Suspended>,
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Group {
    fn rt(&self) -> &Runtime {
        // SAFETY: see `Runtime::group`.
        unsafe { &*self.rt }
    }

    fn start(&mut self, i: usize, w: Work) {
        let rt = self.rt();
        let own = self.caller.branch(i);
        let stop = own.stop.clone().expect("a branch has a stop flag");
        let slot = Rc::new(Slot { own: RefCell::new(own), stop });
        rt.branches.set(rt.branches.get() + 1);
        let p = self.rt;
        let hooks = Hooks { rt: p, slot: slot.clone() };
        let fut = co::drive(
            move || {
                // SAFETY: see `Runtime::group`.
                let rt = unsafe { &*p };
                rt.apply(&w.f, w.args)
            },
            hooks,
            self.memory.clone(),
        );
        self.running.push((i, slot, Box::pin(fut)));
    }

    fn stop_all(&mut self) {
        self.stopping = true;
        self.waiting.clear();
        for (_, s, _) in &self.running {
            s.stop.set();
        }
    }

    fn ended(&mut self, i: usize, stopped: bool, out: Option<std::thread::Result<R<Value>>>) {
        match out {
            // Dropped while it waited, after it was stopped.
            None => {}
            Some(Err(p)) => {
                if self.panic.is_none() {
                    self.panic = Some(p);
                }
                self.stop_all();
            }
            Some(Ok(Ok(v))) => match self.mode {
                Mode::All => self.results[i] = Some(v),
                Mode::Race => {
                    if self.won.is_none() {
                        self.won = Some(v);
                        self.stop_all();
                    }
                }
            },
            // A stopped branch's own error says only that it was stopped.
            Some(Ok(Err(Ctl::Err(e)))) if stopped && e.code == STOPPED => {}
            Some(Ok(Err(Ctl::Err(e)))) if self.durable && crate::durable::is_suspended(&e) => self.suspended.extend(crate::durable::suspended(&e)),
            Some(Ok(Err(c))) => match self.mode {
                Mode::All => {
                    if self.failed.is_none() {
                        self.failed = Some(c);
                        self.stop_all();
                    }
                }
                Mode::Race => self.failed = Some(c),
            },
        }
    }

    fn outcome(&mut self) -> Ended {
        if self.mode == Mode::All
            && let Some(c) = self.failed.take()
        {
            return Ended::Failed(c);
        }
        if !self.suspended.is_empty() && !self.stopping {
            return Ended::Failed(Ctl::Err(crate::durable::suspend_error(&crate::durable::merge(&self.suspended))));
        }
        if let Some(v) = self.won.take() {
            return Ended::Won(v);
        }
        if self.mode == Mode::Race {
            return match self.failed.take() {
                Some(c) if !self.stopping => Ended::Failed(c),
                _ => Ended::Stopped,
            };
        }
        if self.stopping || self.results.iter().any(|r| r.is_none()) {
            return Ended::Stopped;
        }
        Ended::All(std::mem::take(&mut self.results).into_iter().map(|r| r.unwrap_or_default()).collect())
    }
}

impl Future for Group {
    type Output = Result<Ended, Panic>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let g = self.get_mut();
        loop {
            let mut changed = false;
            if !g.stopping && g.caller.stop.as_ref().is_some_and(|s| s.stopped()) {
                g.stop_all();
                changed = true;
            }
            if !g.stopping
                && let Some(t) = &mut g.timer
                && t.as_mut().poll(cx).is_ready()
            {
                g.timer = None;
                g.stop_all();
                changed = true;
            }
            while !g.stopping && (g.running.is_empty() || (g.running.len() < g.limit && g.rt().branches.get() < MAX_WAITING)) {
                let Some((i, w)) = g.waiting.pop_front() else { break };
                g.start(i, w);
            }
            let mut k = 0;
            while k < g.running.len() {
                match g.running[k].2.as_mut().poll(cx) {
                    Poll::Ready(out) => {
                        let (i, slot, _) = g.running.swap_remove(k);
                        let rt = g.rt();
                        rt.branches.set(rt.branches.get() - 1);
                        g.ended(i, slot.stop.stopped(), out);
                        changed = true;
                    }
                    Poll::Pending => k += 1,
                }
            }
            if g.running.is_empty() && (g.waiting.is_empty() || g.stopping) {
                if let Some(p) = g.panic.take() {
                    return Poll::Ready(Err(p));
                }
                return Poll::Ready(Ok(g.outcome()));
            }
            if !changed {
                return Poll::Pending;
            }
        }
    }
}
