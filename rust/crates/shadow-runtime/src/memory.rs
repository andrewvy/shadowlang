//! How much memory one run may hold, so that a request that keeps building values stops with an
//! error rather than taking the server down.
//!
//! A program that wants limits installs [Counting] as its global allocator. It counts down, for
//! each thread, the bytes the running code may still take; freeing gives them back. Without it
//! nothing is counted and no limit applies. A run stays on one thread (its coroutine does too),
//! as do the futures it waits on, so what they allocate is counted against it. What another
//! thread allocates for it (some reads of files and sockets) is not, nor what is made for every
//! run at once (see `apart`).

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;

/// What a run may hold unless something else is said: 256 MiB.
pub const DEFAULT_LIMIT: usize = 256 << 20;

/// What code without a limit may take. Counting goes on there too and moves the figure a
/// little, so anything above half of this is no limit.
const UNLIMITED: isize = isize::MAX / 2;

thread_local! {
    static LEFT: Cell<isize> = const { Cell::new(UNLIMITED) };
}

/// The allocator `A`, counting what each thread holds.
pub struct Counting<A>(pub A);

#[inline]
fn take(bytes: isize) {
    // Never fails or allocates: the cell needs no setting up and no tearing down.
    let _ = LEFT.try_with(|l| l.set(l.get().wrapping_sub(bytes)));
}

// SAFETY: every request goes to `A` unchanged, and counting touches only a thread-local integer.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Counting<A> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        take(layout.size() as isize);
        // SAFETY: the caller's contract, passed on.
        unsafe { self.0.alloc(layout) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        take(layout.size() as isize);
        // SAFETY: the caller's contract, passed on.
        unsafe { self.0.alloc_zeroed(layout) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        take(-(layout.size() as isize));
        // SAFETY: the caller's contract, passed on.
        unsafe { self.0.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        take(new_size as isize - layout.size() as isize);
        // SAFETY: the caller's contract, passed on.
        unsafe { self.0.realloc(ptr, layout, new_size) }
    }
}

/// What the code outside may still take, put back when this is dropped.
struct Outer(isize);

impl Drop for Outer {
    fn drop(&mut self) {
        LEFT.set(self.0);
    }
}

/// Run `f` allowed to hold `limit` more bytes than are held now; what it does past that fails at
/// its next step (see `over`). Inside a run that already has a limit, that one stays.
pub(crate) fn limited<T>(limit: Option<usize>, f: impl FnOnce() -> T) -> T {
    let Some(limit) = limit.filter(|_| left() > UNLIMITED / 2) else { return f() };
    let _outer = Outer(replace(isize::try_from(limit).map_or(UNLIMITED, |l| l.min(UNLIMITED))));
    f()
}

/// Wait for `f` without counting what it takes: it works on what a server keeps for all of its
/// runs, or hands it to another thread, so nothing of that is given back to the run that waits.
/// The answer is that run's: [`adopt`] it.
pub async fn apart<F: Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    std::future::poll_fn(|cx| {
        let _outer = Outer(replace(UNLIMITED));
        f.as_mut().poll(cx)
    })
    .await
}

/// Count `bytes` that were made [`apart`] as the running code's, which frees them.
pub fn adopt(bytes: usize) {
    take(isize::try_from(bytes).unwrap_or(isize::MAX));
}

/// Whether the running code holds more than its limit.
#[inline]
pub(crate) fn over() -> bool {
    LEFT.get() < 0
}

/// Let the running code take no more than `limit` from here on, when it has a limit.
pub(crate) fn cap(limit: usize) {
    let left = left();
    if left <= UNLIMITED / 2 && left > 0 {
        LEFT.set(left.min(isize::try_from(limit).unwrap_or(isize::MAX)));
    }
}

/// How much memory this machine has, or its container may use, where the system says (Linux).
pub fn of_machine() -> Option<u64> {
    let read = |f: &str| std::fs::read_to_string(f).ok();
    let kib = read("/proc/meminfo")?.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok())?;
    let limit = read("/sys/fs/cgroup/memory.max").or_else(|| read("/sys/fs/cgroup/memory/memory.limit_in_bytes"));
    let limit = limit.and_then(|l| l.trim().parse::<u64>().ok()).unwrap_or(u64::MAX);
    Some(limit.min(kib << 10))
}

/// What the running code may still take.
pub(crate) fn left() -> isize {
    LEFT.get()
}

/// Set what the running code may still take; returns what it was. Coroutines keep their own
/// figure this way, and the branches of a `Task` call share their run's.
pub(crate) fn replace(left: isize) -> isize {
    LEFT.replace(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limited_run_is_capped_at_its_limit() {
        limited(Some(1000), || {
            assert_eq!(left(), 1000);
            // As after freeing what another thread allocated.
            replace(5000);
            cap(1000);
            assert_eq!(left(), 1000);
            // A limit inside a limited run does not replace it.
            limited(Some(9000), || assert_eq!(left(), 1000));
        });
        let none = left();
        cap(1000);
        assert_eq!(left(), none, "a run without a limit gets none from this");
    }
}
