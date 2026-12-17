# A UI's draw chain

Status: approved 2026-12-17, with shaping left out and the cap of 16,384 glyphs. It takes over
[paint-text.md](paint-text.md), whose gg-ui change, uncommitted, becomes step 1's.

## Goal

Scrolling a warm game UI allocates nothing anywhere between gg-ui's paint and the frame's draws.

- Every buffer a UI's draw fills is sized by the most a frame has drawn. What's in view moves with
  scrolls, so a frame can draw more than any before, and the buffer grows in a steady frame.
- The windowed frames check fails that way. With paint's text bounded, 8 of 18 runs failed in
  gg-renderer's `Draws::extend_quads`, from `Canvas::draw_moving_glyphs`, from `GameUi::draw`.
- A scratch counter keeping every allocation's backtrace, in 10 runs: both failing runs grew only
  the canvas's `Draws`, its IDs and transforms. Nothing else on the chain grew.
- Done when gg-engine's new test passes and fails without step 3, gg-ui's fails without step 1,
  15 plain and 3 frozen windowed runs pass, and the gates pass.

## The chain

| Link | Crate | Grows with | Seen growing |
|---|---|---|---|
| `Paint::text` | gg-ui | text bytes in view | yes, before paint-text |
| `Paint::pieces` | gg-ui | pieces in view | no |
| `Fonts::glyphs`, drained each text | gg-engine | the longest text in view, in glyph quads | no |
| `Drawn::texts` | gg-engine | texts in view | no |
| `Draws`: transforms, IDs, parameters, runs | gg-renderer | quads and runs in view | yes |
| Shaping: `Shapes`' arenas, `Scratch` | gg-engine | texts drawn in the last 60 frames; the longest line shaped | no |

- The canvas's `Draws` comes in two copies. `Drawn::place` swaps its copy with the frame's each
  frame, so each copy reaches its peak on its own frames, as the semaphores' slots did.
- A frame draws several UIs and the game's own canvas draws into the same `Draws`. So room for one
  UI must hold wherever the UIs before it ended.

## Options

| Option | For | Against |
|---|---|---|
| A. Paint counts the most each node can draw, by its look and not its place. Each link reserves from that count | A guarantee for every UI up to the cap. One count, made where paint decides what draws | Room for the UI's whole content, not what's in view: ~0.7 MB for the frames test's settings (estimate). Spans three crates, with a public type in gg-ui and one in gg-renderer |
| B. Buffers grow to twice what's needed, and the two `Draws` copies grow together | Small, generic | No guarantee: a frame drawing twice the warm-up's most still allocates. Doubles those buffers' memory. A policy for every `Draws`, the world's too |
| C. Bound each scroll by the most it can show at once: a sliding window over its children | Memory scales with the view, not the content | Layout works out each scroll's window, nested scrolls and wrapped rows included. Much more code and many more edge cases |
| D. Draw each UI once without culling whenever its content changes, into draws then taken back | Reuses all the drawing code: no count | UIs that rewrite text each frame, as settings screens do, would draw everything every frame |

My pick: A.

## Open questions

1. **Shaping.** Its cache keeps the texts drawn in the last 60 frames. A row scrolled back after
   longer than that is shaped again, so the cache grows with how fast the player scrolled. Its
   scratch grows with the longest line shaped, inside harfrust's buffer.
   - My pick: leave it out, with a DEFECTS.md row. It's a cache keyed by text, and its scratch
     can't be reserved through harfrust's API. The frames test can't show it either, because its
     rows repeat one label.
   - Alternative: reserve its arenas and entries for the UI's texts. That leaves the scratch.
2. **A cap.** A UI holding one 64 KiB text would reserve ~24 MB a `Draws` copy at three coats.
   - My pick: reserve at most 16,384 glyphs a UI, ~2 MB a copy. A UI past the cap keeps today's
     growth.
   - Alternative: no cap.

## Interfaces

gg-ui, public. `Paint` gains `most`, which `clear` empties, and paint reserves its own room from it.
This replaces paint-text's `painted_at_most`.

```rust
/// What a UI's paint holds at most, wherever its scrolls are and however its edges fade.
///
/// Paint counts it from each node's look. Room for it keeps paint, and what draws its pieces, from
/// allocating as the UI scrolls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Most {
    pub panels: usize,
    pub images: usize,
    pub texts: usize,
    /// The texts' bytes.
    pub text: usize,
    /// The glyphs the texts draw: a byte's worth each, again for a shadow, and again for an
    /// outline.
    pub glyphs: usize,
    /// The most glyphs one text draws.
    pub longest: usize,
}

pub struct Paint {
    pub pieces: Vec<Piece>,
    pub text: String,
    /// What the UIs painted into it hold at most, added up.
    pub most: Most,
}
```

- Each piece may follow a clip, so pieces need room for twice the panels, images and texts, plus
  one.
- In debug builds, paint asserts that each node draws within its count. So any gg-ui test that
  paints catches a count that drifts from paint's conditions.

gg-renderer, public:

```rust
/// What a caller may draw next, for [`Draws::reserve`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Room {
    /// Glyphs, in `texts` calls of [`Draws::extend_glyphs`].
    pub glyphs: usize,
    pub texts: usize,
    pub panels: usize,
    pub sprites: usize,
}

impl Draws {
    /// Makes room for `room` after what it holds and what earlier calls since the last
    /// [`clear`](Self::clear) made room for, drawn or not, with as much again to spare.
    ///
    /// So a caller that draws no more than it reserved allocates nothing, wherever the callers
    /// before it ended.
    pub fn reserve(&mut self, room: Room)
}
```

- Each text, panel and sprite starts at most one run, so runs need room for their sum.
- The parameters' room comes from each shader's size: 52 bytes a glyph or sprite, 132 a panel.

gg-engine, crate-private:
- `GameUi::draw` asks its canvas for the room after painting and before drawing.
- `Canvas::reserve(&Most)` caps the glyphs. It reserves `Fonts::glyphs` for the longest text,
  `Drawn::texts` past what earlier UIs this frame promised, and `Draws::reserve`.

## Tests

- **gg-ui**, paint/tests.rs: `scrolling_to_longer_texts_allocates_nothing` grows to rows whose later
  ones have a fill too. It asserts that the end paints more pieces and text than the top, and
  counts 0 allocations.
- **gg-renderer**, draws.rs: two callers reserve, the first draws less than it reserved and the
  second all of its own. No buffer's capacity changes. gg-renderer has no allocation counter, so
  capacity stands in for one.
- **gg-engine**, game_ui/tests.rs: a scroll of 30 rows with one label. The later rows show it twice
  over a fill, so the end draws more glyphs and panels than the top.
  - Draw at the top, focus the last row, then count allocations over the frames of the glide and
    after it, handed off as frames are: 0.
  - One label keeps shaping out of it.
  - Without step 3 it should fail in `Draws`, and I'll check that it does. If whole frames allocate
    for other reasons, it counts `GameUi::draw` and hand-off alone.
- **End to end**: the windowed frames check, 15 plain runs and 3 with freezes, by the scratch runner.
- `cargo gg gates`.

## Steps

Each leaves everything green, and each is one commit when you ask.

1. gg-ui: `Most`, counted by paint, which reserves `pieces` and `text` from it; the debug assertion;
   the test.
2. gg-renderer: `Room` and `Draws::reserve`, and its test.
3. gg-engine: the canvas reserves from `Most`, capped, and its test. DEFECTS.md: the pieces row
   goes, and a shaping row comes if question 1 goes my way.
4. The windowed runs and the gates. I'll measure the frames test's room against today's and record
   it here.

## Risks and rollback

- Memory: about 124 bytes a glyph and 204 a panel in each of the two `Draws` copies, and 144 a
  piece in `Paint`. Up to twice that while there's room to spare. The frames test's UIs keep
  0.72 MB, against 0.23 MB without the room (Progress).
- A count can change with state that isn't scroll, such as focus moving to a row with more parts.
  Reserving twice the count when short absorbs small swings. A count that more than doubles
  allocates once, as content that grows does.
- A count below what draws costs an allocation, as today, and never a wrong frame.
- Observable changes: `Paint::most`, `gg_ui::Most`, `gg_renderer::Room` and `Draws::reserve` are
  new public items. There's more resident memory for UIs with long scrolls.
- Rollback: revert the commits in reverse order. Each later step uses only the earlier ones' items.

## Progress

All four steps are done, uncommitted. Each test failed without its step and passes with it.

| Step | Test | Without the step |
|---|---|---|
| 1, gg-ui | `scrolling_to_more_than_it_showed_allocates_nothing` | 1 allocation without the pieces' room, 3 without the text's |
| 2, gg-renderer | `drawing_within_the_room_made_grows_nothing` | Every buffer grew in the second frame when `reserve` ignored earlier promises |
| 3, gg-engine | `scrolling_to_more_than_was_drawn_allocates_nothing`, whole frames counted | 18 allocations without the canvas's room, 2 without `Fonts::glyphs`' |

- Breaking the count on purpose (panels not counted) fails the debug assertion in every painting
  test of gg-ui.
- Changes from the interfaces above:
  - `Most` has `pieces` too. A paint ends with a clip, so pieces need one more for each paint, and
    that can't be told from sums.
  - The canvas also keeps room for one anchor a UI, which `Drawn` pushes for a UI's first draw.
  - The count goes from `Most` to `Room` in game_ui/draw.rs, beside its cap `MOST_ROOM`.
    `Canvas::reserve` takes a `Room` and the longest text, so the canvas needn't know gg-ui.
- gg-engine's test shows the label three times in the later rows, one with a shadow and an outline.
  That takes the end past twice the top's draws, and past the glyphs any text drew before.
- The windowed frames check, by the scratch runner with posted mouse moves and clicks: 15 plain
  runs and 3 frozen ones all passed, every window allocating nothing. With step 1 alone, 8 of 18
  had failed.
- The gates, on the 4090: all passed except `what_blends_splits_at_the_rasters_nearest_glass`,
  the glass test known to fail there, and fmt, since fixed.
- Memory, by scratch prints of capacities at the headless frames test's end, in bytes:

  | Held by | With the room | Without |
  |---|---|---|
  | The canvas's `Draws`, both copies | 633,336 | 222,592 |
  | `Paint`, shared by the UIs | 85,496 | 9,800 |
  | `Drawn`'s texts and anchors | 4,768 | 1,600 |
  | Total | 723,600 | 233,992 |

  - The three UIs count 1,051 glyphs, 100 panels, 110 texts and 2 images at most. The settings
    hold 890 glyphs and 59 panels of them.
  - "Without" is this headless run's high-water mark, which a run that scrolls otherwise can pass.
  - `Fonts::glyphs` isn't counted: it holds the longest text, 67 glyphs.

## Assumptions

- A glyph comes from at least a byte. Shapes' doc assumes the same of fonts.
- Coats are as `TextEffects::coats` makes them: the text, a shadow if its color has alpha, and an
  outline if it's wider than 0 with alpha. gg-ui's `TextLook` carries the same fields.
- A clip only makes the next draw start a run.
- Paint skips nodes for their place only at `sees` and at fades of 0. So a count by look doesn't
  depend on scrolls. Opacity and hidden parts do change it.
