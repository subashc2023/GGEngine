//! Counts the allocations a unit test's thread makes, and their bytes, so a test can show code
//! doesn't allocate, or allocates little.
//!
//! Each thread counts its own, so tests running beside it don't add to its count. The `ticks` and
//! `frames` tests count every thread's, in processes of their own.
//!
//! A test binary installs [`Counting`] as its global allocator: the world's own here, and
//! gg-engine's at its root.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// The thread's allocations so far. It has no destructor, so allocating while the thread
    /// ends still reads it.
    static ALLOCATED: Cell<u64> = const { Cell::new(0) };
    /// The bytes the thread's allocations asked for so far, like `ALLOCATED`.
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

/// System's allocator, counting each allocation and reallocation on its thread, and their bytes.
pub struct Counting;

/// Counts an allocation of `bytes`. A reallocation counts its new size whole.
fn count(bytes: usize) {
    // A thread's locals can be gone as it ends. Its allocations then go uncounted.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a thread whose locals are gone goes uncounted"
    )]
    let _ = ALLOCATED.try_with(|allocated| allocated.set(allocated.get() + 1));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a thread whose locals are gone goes uncounted"
    )]
    let _ = BYTES.try_with(|total| total.set(total.get() + bytes as u64));
}

// SAFETY: each method forwards to System's with the caller's arguments, so System keeps the
// contract. Counting touches only thread-local `Cell`s and never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller keeps `alloc`'s contract, which is System's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller keeps `alloc_zeroed`'s contract, which is System's.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: the caller keeps `realloc`'s contract: `ptr` is System's, from `layout`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller keeps `dealloc`'s contract: `ptr` is System's, from `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[cfg(test)]
#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The allocations and reallocations this thread made while `run` ran, and what it returned.
pub fn counted<R>(run: impl FnOnce() -> R) -> (u64, R) {
    let before = ALLOCATED.with(Cell::get);
    let returned = run();
    (ALLOCATED.with(Cell::get) - before, returned)
}

/// The bytes this thread's allocations and reallocations asked for while `run` ran, and what it
/// returned. A reallocation counts its new size whole.
pub fn bytes<R>(run: impl FnOnce() -> R) -> (u64, R) {
    let before = BYTES.with(Cell::get);
    let returned = run();
    (BYTES.with(Cell::get) - before, returned)
}
