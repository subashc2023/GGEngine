# Paint's text

Status: approved and implemented 2026-12-17, then taken over by
[ui-draw-chain.md](ui-draw-chain.md). Its goal held for gg-ui, but the windowed check still failed:
the next buffer down the chain grew. See Progress. The chain's step 1 replaced `painted_at_most`
with `Paint::most`.

## Goal

A warm UI's paint never grows `Paint::text` because scrolling shows more text.

- The windowed frames test fails about 1 plain run in 5 with "110 frames antialiased temporally
  allocated 3 times". Every traced allocation was `Painter::text`'s `push_str`, from
  `GameUi::draw` in the test's settings list.
- A scratch growth log: `Paint::text` grew 146 → 292 → 584 bytes. The 292 crossing came at frame
  118 in a passing run, and at frame 354, inside a counted window, in a failing one.
- Cause: paint copies only the texts in view (paint.rs, `Painter::text`). Input moves the list's
  scroll, and with it which rows and which choices' ‹› show. So a frame can show more text than
  any warm-up frame did.
- Fixed-width numbers in the test don't fix it: one run's last growth came at frame 513, between
  windows.
- Done when gg-ui's new test passes and fails without the change, and 15 plain windowed runs pass.

## What bounds a frame's text

- Paint copies each drawn text node's `broken_text` once: its range of `Tree::wrapped`, or else
  its range of `Tree::text`.
- Every node's and option's range is live text: `text.len() - binds.dead` (tree.rs, `compact`).
- `wrapped` doesn't change with scrolling: layout breaks a scroll's whole content.
  layout's `a_warmed_tree_allocates_nothing` scrolls a warm tree with no allocation.
- The leaving tree paints from its own `text` and `wrapped`, so it counts the same way.

So a paint copies at most, over the tree and the leaving tree, `text.len() - dead +
wrapped.len()`. A menu has a few KB at most.

## Options

| Option | For | Against |
|---|---|---|
| A. `paint` reserves that bound before painting, twice it when short, as data.rs's `reserve` does | gg-ui only: paint.rs and one `Tree` method. O(1) a frame | Room for text out of view, up to the UI's whole text: KBs, held by the paint gg-engine shares across UIs |
| B. The frames test scrolls its list end to end during warm-up | Test only | A game still allocates the first time a player scrolls further. Hides the bug |
| C. `Piece::Text` names its text in the UI's tree, and `Paint` loses `text` | No copy at all | `Paint` is public, and gg-engine keeps one between frames (`uis.paint`). A borrowing `Paint` can't be kept, so gg-engine's draw and every test reading `paint.text` change |

My pick: A.

## Open question: `Paint::pieces`

- Same class: how many pieces a frame draws depends on what's in view.
- Not seen allocating: all 8 traces of the failing runs were text. Its room after warm-up is spare
  by doubling, which is luck, not a bound.
- A bound costs more. A node draws up to 13 pieces (shadow, nine cuts, panel, image or text, glow),
  each perhaps after a clip. A tight bound counts what each shown node would draw if in view: a
  second copy of paint's conditions, which can drift.
- My pick: leave pieces out, and add them to docs/DEFECTS.md (UI) in the same commit: an allocation
  the first time a scroll shows more pieces than ever, fixed by that count, worth it once a test or
  run catches it.
- Alternative: count now, with a `debug_assert!` that each paint stays within the count, so a drift
  fails gg-ui's tests.

## Interfaces

No public change. In tree.rs, beside `compact`, so `Binds::dead` stays private. A free function,
as tree.rs's others are:

```rust
/// The most text a paint copies of `tree`: every node's and option's text, and its broken lines.
pub(crate) fn painted_at_most(tree: &Tree) -> usize {
    tree.text.len() - tree.binds.dead + tree.wrapped.len()
}
```

At the start of `paint::paint`:

```rust
// Scrolls move what's in view, so room for all the UI's text keeps a warm paint from growing.
let most = tree::painted_at_most(&ui.tree) + tree::painted_at_most(&ui.leaving);
if into.text.capacity() - into.text.len() < most {
    into.text.reserve(2 * most);
}
```

`Ui::paint`'s doc gains: "`into` grows as the UI's texts do, not as scrolling shows more of them."

## Tests

- Kept, in paint/tests.rs beside `painting_allocates_nothing`: a scroll of 30 identical rows whose
  texts lengthen down the list, in a view that shows 4.
  - Paint at the top, scroll to the end, and paint into the same `Paint`, counting: 0 allocations.
  - It asserts the end paints more than twice the top's text, so the test can't pass by luck.
  - Without the reserve, the end's `push_str` grows the room the top left.
- End to end: `cargo test -p gg-engine --test frames -- --windowed`, under posted moves and clicks
  (the scratch runner). 15 plain runs, then 3 with freezes. Before: 1 of 5 plain runs failed.
- `cargo gg gates`.

## Steps

1. One behavioral commit: the method, the reserve, `Ui::paint`'s doc, the test, and DEFECTS.md's
   pieces entry if that pick holds. Watch the test fail without the reserve first.
2. The windowed runs and gates, then commit when asked.

## Risks and rollback

- An allocation moves from a scrolled frame to the frame a UI's texts first outgrow the room: a
  rebuild or a longer value. Doubling makes those rare, as for the tree's own text.
- A wrong bound costs only an allocation, as today: paint's output doesn't change.
- Rollback: revert the commit.

## Assumptions, checked by reading

- No two nodes share a text range: a build cuts each node's from the text it just appended
  (build.rs, `put`), and an edit rewrites only its node's (edit.rs, `put`). If some did, the bound
  would undercount.
- `Painter::text` is paint's only writer of `Paint::text`.

## Progress (2026-12-17)

- Built as planned, with `painted_at_most` a free function. The pieces went to DEFECTS.md.
- `scrolling_to_longer_texts_allocates_nothing` counted 3 allocations without the reserve, the
  room doubling 16 → 128 bytes, and 0 with it. gg-ui's tests pass: 255 unit, 81 others.
- Windowed runs: 6 of 15 plain and 2 of 3 frozen failed, every one "110 frames antialiased
  temporally allocated 2 times". The first is now `Vec::reserve` in gg-renderer's
  `Draws::extend_quads`, from `Canvas::draw_moving_glyphs`, from `GameUi::draw`. Before the fix,
  the same runs allocated 3 times: paint's text hid it.
- So the plan's bound covers one link of a chain. Every buffer from paint to the GPU is sized by
  what's in view at its peak:
  - gg-ui's `Paint::text` (fixed here) and `Paint::pieces`;
  - gg-engine's laid-out glyphs (`font/layout.rs`, `glyphs`) and the canvas's `texts`;
  - gg-renderer's `Draws`: transforms, IDs and parameters, ~124 bytes a glyph. The canvas swaps
    its `Draws` with the frame's each frame (canvas.rs, `place`), so each copy reaches its peak
    on its own, as the semaphores' slots did.
- The windowed check can't pass until the whole chain is bounded. That spans gg-ui, gg-engine and
  gg-renderer, with a public reserve on `Draws`: a plan of its own.
