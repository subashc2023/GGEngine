//! Counts the allocations a unit test's thread makes, so a test can show code makes none.
//!
//! Each thread counts its own, so tests running beside it don't add to its count.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// The thread's allocations so far. It has no destructor, so allocating while the thread ends
    /// still reads it.
    static ALLOCATED: Cell<u64> = const { Cell::new(0) };
}

/// System's allocator, counting each allocation and reallocation on its thread.
struct Counting;

fn count() {
    // A thread's locals can be gone as it ends. Its allocations then go uncounted.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a thread whose locals are gone goes uncounted"
    )]
    let _ = ALLOCATED.try_with(|allocated| allocated.set(allocated.get() + 1));
}

// SAFETY: each method forwards to System's with the caller's arguments, so System keeps the
// contract. Counting touches only a thread-local `Cell` and never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller keeps `alloc`'s contract, which is System's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller keeps `alloc_zeroed`'s contract, which is System's.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: the caller keeps `realloc`'s contract: `ptr` is System's, from `layout`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller keeps `dealloc`'s contract: `ptr` is System's, from `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The allocations and reallocations this thread made while `run` ran, and what it returned.
pub(crate) fn counted<R>(run: impl FnOnce() -> R) -> (u64, R) {
    let before = ALLOCATED.with(Cell::get);
    let returned = run();
    (ALLOCATED.with(Cell::get) - before, returned)
}
