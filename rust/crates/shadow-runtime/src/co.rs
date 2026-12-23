//! Evaluation in coroutines, so a handler waiting on I/O holds no OS thread.
//!
//! The evaluator is synchronous: a tree walk on the Rust stack. A server runs
//! each request's evaluation in a stackful coroutine on an evaluation thread.
//! When code inside needs I/O (an effect, a table read, a store write) it calls
//! [`co_await`], which suspends the coroutine and hands the future to the
//! thread's async runtime; other requests run meanwhile, and the coroutine
//! resumes with the result. Outside a coroutine (tests, the CLI) the same call
//! simply blocks. Every 16k evaluation steps a coroutine also yields, so one
//! busy request cannot starve the others on its thread.
//!
//! Deep recursion: coroutine stacks are large reservations whose pages are only
//! touched as needed. Evaluation checks the room left on the coroutine's own
//! stack and stops with an error before it would run out.

use corosensei::stack::{DefaultStack, Stack};
use corosensei::{Coroutine, CoroutineResult, Yielder};
use futures::future::LocalBoxFuture;
use std::any::Any;
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;

type Boxed = Box<dyn Any>;
type Pending = LocalBoxFuture<'static, Boxed>;
type CoYielder = Yielder<Boxed, Pending>;

/// The stack reserved for each coroutine. Only touched pages use memory.
pub const CO_STACK: usize = 64 * 1024 * 1024;
/// Stop evaluating with this much stack left, so errors unwind with room to spare.
const RED_ZONE: usize = 256 * 1024;
/// Yield to other requests after this many evaluation steps.
pub const TICK_STEPS: i64 = 16 * 1024;
/// Finished coroutines' stacks a thread keeps for the next ones, so a request neither reserves a
/// stack nor faults its pages in again.
const SPARE_STACKS: usize = 8;
/// A stack whose coroutine went deeper than this is given back to the system instead of kept,
/// so one deep recursion doesn't hold its memory for good.
const SPARE_MAX_USED: usize = 1024 * 1024;

thread_local! {
    static CURRENT: Cell<*const CoYielder> = const { Cell::new(std::ptr::null()) };
    static LIMIT: Cell<usize> = const { Cell::new(0) };
    /// The lowest stack address the running coroutine has checked its room at.
    static LOW: Cell<usize> = const { Cell::new(usize::MAX) };
    static SPARE: std::cell::RefCell<Vec<DefaultStack>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Is this code running inside an evaluation coroutine?
pub fn in_coroutine() -> bool {
    !CURRENT.with(|c| c.get()).is_null()
}

/// Wait for a future from synchronous code. Inside a coroutine this suspends it
/// until the future is done; elsewhere it blocks the thread.
pub fn co_await<T: 'static, F: Future<Output = T> + 'static>(fut: F) -> T {
    let y = CURRENT.with(|c| c.get());
    if y.is_null() {
        return crate::tables::block_on(fut);
    }
    // SAFETY: CURRENT is set only while this thread runs inside the coroutine that owns the
    // yielder, and cleared whenever that coroutine is suspended or finished.
    let y: &CoYielder = unsafe { &*y };
    let limit = LIMIT.with(|l| l.get());
    let out = y.suspend(Box::pin(async move { Box::new(fut.await) as Boxed }));
    // Back on this coroutine: the driver restored CURRENT and LIMIT for it.
    debug_assert_eq!(LIMIT.with(|l| l.get()), limit);
    *out.downcast::<T>().expect("co_await resumed with the value of its own future")
}

/// Let other coroutines on this thread run. Does nothing outside a coroutine.
pub fn tick() {
    if in_coroutine() {
        co_await(tokio::task::yield_now());
    }
}

/// Called every `DEADLINE_STEPS` evaluation steps: yields every `TICK_STEPS` of them.
pub fn tick_maybe() {
    thread_local! {
        static N: Cell<i64> = const { Cell::new(0) };
    }
    let every = (TICK_STEPS / crate::eval::DEADLINE_STEPS).max(1);
    let n = N.with(|n| {
        let v = n.get() + 1;
        n.set(v);
        v
    });
    if n % every == 0 {
        tick();
    }
}

/// Room left on the current coroutine's stack, or None outside one.
pub fn stack_room() -> Option<usize> {
    let limit = LIMIT.with(|l| l.get());
    if limit == 0 {
        return None;
    }
    let here = 0u8;
    let sp = &here as *const u8 as usize;
    LOW.with(|l| l.set(l.get().min(sp)));
    Some(sp.saturating_sub(limit))
}

/// Is there room to evaluate one more level here? Outside a coroutine the caller grows its stack instead.
pub fn deep_enough_to_stop() -> bool {
    stack_room().is_some_and(|r| r < RED_ZONE)
}

/// Run `f`, one level deeper on the Rust stack, or None when there is no room for it. A
/// coroutine's stack is a large reservation, so stop before it runs out; elsewhere the stack
/// grows instead of overflowing.
#[inline(always)]
pub(crate) fn with_room<T>(f: impl FnOnce() -> T) -> Option<T> {
    if in_coroutine() {
        return if deep_enough_to_stop() { None } else { Some(f()) };
    }
    Some(stacker::maybe_grow(128 * 1024, 2 * 1024 * 1024, f))
}

struct Restore {
    current: *const CoYielder,
    limit: usize,
    low: usize,
}

impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.with(|c| c.set(self.current));
        LIMIT.with(|l| l.set(self.limit));
        LOW.with(|l| l.set(self.low));
    }
}

/// A coroutine's memory figure (memory.rs) in place on this thread while this lives: what the
/// coroutine may still take, whatever else runs in between.
struct Charge<'a> {
    own: &'a Cell<isize>,
    outer: isize,
}

impl<'a> Charge<'a> {
    fn new(own: &'a Cell<isize>) -> Charge<'a> {
        Charge { own, outer: crate::memory::replace(own.get()) }
    }
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        self.own.set(crate::memory::replace(self.outer));
    }
}

/// Run `body` in a coroutine on this thread, awaiting each future it hands out.
/// Must be awaited on a single-threaded (local) executor: the coroutine stays on this thread.
pub async fn run<R: 'static>(body: impl FnOnce() -> R + 'static) -> std::thread::Result<R> {
    let memory = Rc::new(Cell::new(crate::memory::left()));
    drive(body, NoHooks, memory).await.expect("a coroutine without hooks is never abandoned")
}

/// What the driver of a coroutine asks of the code that started it (a `Task` branch, task.rs).
pub(crate) trait Hooks: 'static {
    /// Called just before the coroutine runs and again just after it stops running (suspended
    /// or done), so state of its own can be swapped in and out.
    fn swap(&self);
    /// Whether the coroutine, suspended now, is to be dropped instead of resumed.
    fn abandon(&self) -> bool;
}

struct NoHooks;

impl Hooks for NoHooks {
    fn swap(&self) {}
    fn abandon(&self) -> bool {
        false
    }
}

/// A suspended coroutine and the future it waits for. Fields drop in order: the future first,
/// then the coroutine (whose stack is unwound), since the future may borrow what lives there.
struct Live<C> {
    pending: Option<Pending>,
    co: C,
}

/// `run`, with hooks. None when the coroutine was abandoned (`Hooks::abandon`): dropped while
/// suspended, its stack unwound. `memory` is what it may still take (memory.rs), which the
/// branches of a `Task` call share.
pub(crate) async fn drive<R: 'static, H: Hooks>(body: impl FnOnce() -> R + 'static, hooks: H, memory: Rc<Cell<isize>>) -> Option<std::thread::Result<R>> {
    let stack = SPARE.with(|s| s.borrow_mut().pop()).unwrap_or_else(|| DefaultStack::new(CO_STACK).expect("reserving a coroutine stack"));
    let limit = stack.limit().get();
    let base = stack.base().get();
    let mut low = usize::MAX;
    let me: Rc<Cell<*const CoYielder>> = Rc::new(Cell::new(std::ptr::null()));
    let me2 = me.clone();
    let co: Coroutine<Boxed, Pending, std::thread::Result<R>, DefaultStack> = Coroutine::with_stack(stack, move |y: &CoYielder, _first: Boxed| {
        me2.set(y as *const CoYielder);
        CURRENT.with(|c| c.set(y as *const CoYielder));
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(body))
    });
    let mut live = Live { pending: None, co };
    let mut input: Boxed = Box::new(());
    loop {
        let step = {
            let _restore = Restore { current: CURRENT.with(|c| c.get()), limit: LIMIT.with(|l| l.get()), low: LOW.with(|l| l.get()) };
            CURRENT.with(|c| c.set(me.get()));
            LIMIT.with(|l| l.set(limit));
            LOW.with(|l| l.set(low));
            let _charge = Charge::new(&memory);
            hooks.swap();
            let step = live.co.resume(input);
            hooks.swap();
            low = LOW.with(|l| l.get());
            step
        };
        match step {
            CoroutineResult::Yield(fut) => {
                live.pending = Some(fut);
                let got = std::future::poll_fn(|cx| {
                    if hooks.abandon() {
                        return std::task::Poll::Ready(None);
                    }
                    // What the future brings in (an answer's bytes) is the coroutine's too.
                    let _charge = Charge::new(&memory);
                    live.pending.as_mut().expect("a pending future").as_mut().poll(cx).map(Some)
                })
                .await;
                live.pending = None;
                match got {
                    Some(v) => input = v,
                    None => return None,
                }
            }
            CoroutineResult::Return(r) => {
                if base.saturating_sub(low) <= SPARE_MAX_USED {
                    let stack = live.co.into_stack();
                    SPARE.with(|s| {
                        let mut s = s.borrow_mut();
                        if s.len() < SPARE_STACKS {
                            s.push(stack);
                        }
                    });
                }
                return Some(r);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deep(n: u64) -> u64 {
        if n == 0 {
            return co_await(async { 7u64 });
        }
        if n.is_multiple_of(50_000) {
            tick();
        }
        1 + deep(n - 1)
    }

    #[test]
    fn suspends_mid_recursion_and_interleaves() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        let (a, b) = local.block_on(&rt, async {
            let a = tokio::task::spawn_local(run(|| deep(200_000)));
            let b = tokio::task::spawn_local(run(|| {
                let x = co_await(async {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    40u64
                });
                x + 2
            }));
            (a.await.unwrap().unwrap(), b.await.unwrap().unwrap())
        });
        assert_eq!(a, 200_007);
        assert_eq!(b, 42);
    }

    #[test]
    fn stacks_are_used_again_unless_they_went_deep() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        let spare = || SPARE.with(|s| s.borrow().len());
        local.block_on(&rt, async {
            assert_eq!(run(|| deep(10)).await.unwrap(), 17);
            assert_eq!(spare(), 1);
            assert_eq!(run(|| deep(10)).await.unwrap(), 17);
            assert_eq!(spare(), 1, "the kept stack was taken and given back");
            // Deep enough to touch more than SPARE_MAX_USED: the stack is not kept.
            fn down(n: u64) -> u64 {
                let _ = stack_room();
                let pad = [n as u8; 512];
                if n == 0 { u64::from(pad[0]) } else { down(n - 1) + u64::from(std::hint::black_box(pad)[1]) }
            }
            assert_eq!(run(|| down(4000)).await.unwrap(), (1..=4000u64).map(|n| u64::from(n as u8)).sum::<u64>());
            assert_eq!(spare(), 0);
        });
    }

    #[test]
    fn each_coroutine_keeps_its_own_memory_figure() {
        use crate::memory::{left, replace};
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        let outside = left();
        // Both wait while the other runs: what one may still take is not the other's.
        let waits = |mine: isize, ms: u64| {
            move || {
                replace(mine);
                co_await(tokio::time::sleep(std::time::Duration::from_millis(ms)));
                left()
            }
        };
        let (a, b) = local.block_on(&rt, async {
            let a = tokio::task::spawn_local(run(waits(1000, 10)));
            let b = tokio::task::spawn_local(run(waits(5, 1)));
            (a.await.unwrap().unwrap(), b.await.unwrap().unwrap())
        });
        assert_eq!((a, b), (1000, 5));
        assert_eq!(left(), outside);
    }

    #[test]
    fn outside_a_coroutine_it_blocks() {
        assert!(!in_coroutine());
        assert_eq!(co_await(async { 3 }), 3);
        assert_eq!(stack_room(), None);
    }

    #[test]
    fn runs_out_of_room_cleanly() {
        fn down(n: u64) -> Result<u64, u64> {
            if deep_enough_to_stop() {
                return Err(n);
            }
            let r = down(n + 1)?;
            Ok(r + 1)
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let local = tokio::task::LocalSet::new();
        let r = local.block_on(&rt, run(|| down(0))).unwrap();
        assert!(r.is_err(), "stops before the stack runs out");
    }
}
