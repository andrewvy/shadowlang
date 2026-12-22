//! How much memory one run may hold, so that a request that keeps building values stops with an
//! error rather than taking the server down.
//!
//! A program that wants limits installs [Counting] as its global allocator. It counts down, for
//! each thread, the bytes the running code may still take; freeing gives them back. Without it
//! nothing is counted and no limit applies. A run stays on one thread (its coroutine does too),
//! so what it allocates and frees is its own.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;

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

/// Run `f` allowed to hold `limit` more bytes than are held now; what it does past that fails at
/// its next step (see `over`). Inside a run that already has a limit, that one stays.
pub(crate) fn limited<T>(limit: Option<usize>, f: impl FnOnce() -> T) -> T {
    struct Outer(isize);
    impl Drop for Outer {
        fn drop(&mut self) {
            LEFT.set(self.0);
        }
    }
    let Some(limit) = limit.filter(|_| left() > UNLIMITED / 2) else { return f() };
    let _outer = Outer(replace(isize::try_from(limit).map_or(UNLIMITED, |l| l.min(UNLIMITED))));
    f()
}

/// Whether the running code holds more than its limit.
#[inline]
pub(crate) fn over() -> bool {
    LEFT.get() < 0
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
