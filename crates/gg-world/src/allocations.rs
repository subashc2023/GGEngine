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
    /// Net live bytes on this thread so far. Freeing memory allocated on another thread can drop
    /// it below zero, so it is signed.
    static LIVE: Cell<isize> = const { Cell::new(0) };
    /// High-water mark of `LIVE` since `peak_bytes` last reset it.
    static PEAK: Cell<isize> = const { Cell::new(0) };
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

/// Adjusts this thread's live bytes by `delta` and raises its peak mark if surpassed.
fn live_change(delta: isize) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a thread whose locals are gone goes uncounted"
    )]
    let _ = LIVE.try_with(|live| {
        let next = live.get().saturating_add(delta);
        live.set(next);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a thread whose locals are gone goes uncounted"
        )]
        let _ = PEAK.try_with(|peak| {
            if next > peak.get() {
                peak.set(next);
            }
        });
    });
}

// SAFETY: each method forwards to System's with the caller's arguments, so System keeps the
// contract. Counting touches only thread-local `Cell`s and never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller keeps `alloc`'s contract, which is System's.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            live_change(layout.size() as isize);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller keeps `alloc_zeroed`'s contract, which is System's.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            live_change(layout.size() as isize);
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: the caller keeps `realloc`'s contract: `ptr` is System's, from `layout`.
        let next = unsafe { System.realloc(ptr, layout, new_size) };
        if !next.is_null() {
            live_change(new_size as isize - layout.size() as isize);
        }
        next
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        live_change(-(layout.size() as isize));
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

/// The most net live bytes this thread held above its starting mark while `run` ran, and what
/// `run` returned.
pub fn peak_bytes<R>(run: impl FnOnce() -> R) -> (u64, R) {
    let before = LIVE.with(Cell::get);
    let outer_peak = PEAK.with(Cell::get);
    PEAK.with(|peak| peak.set(before));
    let returned = run();
    let inner_peak = PEAK.with(Cell::get);
    PEAK.with(|peak| peak.set(outer_peak.max(inner_peak)));
    (inner_peak.saturating_sub(before).max(0) as u64, returned)
}

#[cfg(test)]
mod tests {
    use super::{bytes, peak_bytes};

    #[test]
    fn peak_bytes_measures_live_high_water_mark_not_cumulative_churn() {
        let (peak, total) = peak_bytes(|| {
            let (total, ()) = bytes(|| {
                for _ in 0..8 {
                    let buf = std::hint::black_box(vec![0u8; 64 * 1024]);
                    drop(buf);
                }
            });
            total
        });
        assert!(total >= 8 * 64 * 1024, "cumulative {total}");
        assert!(
            (64 * 1024..128 * 1024).contains(&peak),
            "peak {peak} vs cumulative {total}"
        );
    }
}
