//! `co.rs` for WebAssembly, which has no coroutines: one stack, one thread, and nothing to wait
//! for (tables are in memory, and there are no sockets). Code that would suspend runs on.

use std::cell::Cell;
use std::rc::Rc;

/// How many levels of evaluation may nest. The stack belongs to the browser: it can't grow, how
/// much is left can't be asked, and running out ends the whole module. A tab gives a worker about
/// 1 MB, and a level takes up to a few hundred bytes of it, more in a build without optimization.
const MAX_LEVELS: u32 = 700;

thread_local! {
    static LEVELS: Cell<u32> = const { Cell::new(0) };
}

/// Never: evaluation runs on the one stack there is.
pub fn in_coroutine() -> bool {
    false
}

/// Wait for a future from synchronous code: it blocks the thread, which is fine for one that is
/// ready, as all of them are here.
pub fn co_await<T: 'static, F: Future<Output = T> + 'static>(fut: F) -> T {
    crate::tables::block_on(fut)
}

/// No one else is waiting for this thread.
pub fn tick_maybe() {}

/// Run `f`, one level deeper, or None when there is no room for it.
#[inline(always)]
pub(crate) fn with_room<T>(f: impl FnOnce() -> T) -> Option<T> {
    let n = LEVELS.get();
    if n >= MAX_LEVELS {
        return None;
    }
    LEVELS.set(n + 1);
    let out = f();
    LEVELS.set(n);
    Some(out)
}

/// What the driver of a coroutine asks of the code that started it (see `co.rs`).
pub(crate) trait Hooks: 'static {
    fn swap(&self);
    fn abandon(&self) -> bool;
}

/// Run a `Task` branch to its end, before the next one starts.
pub(crate) async fn drive<R: 'static, H: Hooks>(body: impl FnOnce() -> R + 'static, hooks: H, _memory: Rc<Cell<isize>>) -> Option<std::thread::Result<R>> {
    if hooks.abandon() {
        return None;
    }
    hooks.swap();
    let out = body();
    hooks.swap();
    Some(Ok(out))
}
