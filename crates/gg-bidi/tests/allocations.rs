//! Resolving a paragraph no longer than one resolved before allocates nothing, nor do directions,
//! scripts and their runs.
//!
//! Each thread counts its own allocations, so tests running beside one don't add to its count.

// Counting allocations takes a global allocator, which is unsafe code.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

use gg_bidi::{Bidi, Direction, class, direction, script, script_runs};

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

/// The allocations and reallocations this thread made while `run` ran.
fn counted(run: impl FnOnce()) -> u64 {
    let before = ALLOCATED.with(Cell::get);
    run();
    ALLOCATED.with(Cell::get) - before
}

/// Text of both directions with what fills each of the buffers: numbers, brackets, embeddings,
/// overrides, isolates nested and unmatched, marks, and a paragraph separator.
const MIXED: &str = "The title «عنوان (رئيسي) ٣٤» is \u{2067}שלום [עולם] 12.5%\u{2069}, \
                     \u{202B}inside \u{202E}over\u{202C}\u{202C} \u{2068}مرحبا\u{2069}\u{0301}. \
                     \u{2066}\u{2067}nested (deep [ער{ab}]) \u{2069}\u{2069}\u{2069}\u{202C}\n\
                     \u{2068}(a)\tב ";

#[test]
fn a_paragraph_no_longer_than_one_before_allocates_nothing() {
    let longest = MIXED.repeat(8);
    // At least as many bytes as `longest`, of four a character: the buffers are reserved for the
    // bytes, so a paragraph that fills none of them warms them all.
    let wide = "😀".repeat(longest.len().div_ceil(4));
    let mut bidi = Bidi::default();
    bidi.resolve(&wide, None);
    black_box(bidi.runs());

    // As many bytes again, each a character, and a run each but where two characters pair.
    let ascii: String = (0..wide.len())
        .map(|index| ['a', '(', '1', ' ', ')', '+'][index % 6])
        .collect();
    let texts = [
        longest.as_str(),
        &MIXED.repeat(3),
        MIXED,
        &ascii,
        &"(".repeat(wide.len()),
        &"\u{2067}".repeat(wide.len() / 3),
        &"a\u{202E}".repeat(wide.len() / 4),
        "",
        "a",
    ];
    let directions = [
        None,
        Some(Direction::LeftToRight),
        Some(Direction::RightToLeft),
    ];
    for text in texts {
        assert!(text.len() <= wide.len(), "no text is longer than the first");
        for given in directions {
            let allocations = counted(|| {
                bidi.resolve(text, given);
                black_box(bidi.levels());
                black_box(bidi.runs());
            });
            assert_eq!(allocations, 0, "{} bytes, {given:?}", text.len());
            let line_allocations = counted(|| {
                bidi.resolve_paragraphs(text, given);
                let mid = text
                    .char_indices()
                    .nth(text.chars().count() / 2)
                    .map_or(0, |(i, _)| i);
                black_box(bidi.line_runs(0..mid));
                black_box(bidi.line_runs(mid..text.len()));
            });
            assert_eq!(
                line_allocations,
                0,
                "line_runs {} bytes, {given:?}",
                text.len()
            );
        }
    }
}

#[test]
fn directions_scripts_and_script_runs_allocate_nothing() {
    let text = MIXED.repeat(4);
    let allocations = counted(|| {
        black_box(direction(&text));
        script_runs(&text, |bytes, script| {
            black_box((bytes, script));
        });
        for character in text.chars() {
            black_box((class(character), script(character)));
        }
    });
    assert_eq!(allocations, 0);
}
