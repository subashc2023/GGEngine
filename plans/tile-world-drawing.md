# Tile worlds' sprites off the main thread: item 3 of the showcase's AAA plan

Status: option A approved and done (2026-12-15). Survey's frame is 1.15 ms (p50), from 3.96 ms;
the main thread's share of tile worlds is about 1 ms, at the goal rather than under it.

## Result

Survey, release, headless at 1600x900, three alternating runs of each build:

| Build | Frame p50 | Update |
|---|---|---|
| Before item 3 | 6.18 to 6.23 ms | 6.28 to 6.33 ms |
| Step 2, chunks on threads | 1.61 to 1.66 ms | 1.48 to 1.53 ms |
| Step 3, the hand-off on threads | 1.14 to 1.19 ms | 1.00 to 1.05 ms |

- Building, playing: 0.684 to 0.686 ms before, 0.450 to 0.454 after.
- Terrain, Building, Caves and Fields capture the same byte for byte, stopped, before and after.
- Scratch timers on step 3's main thread, a frame's mean in µs: before the chunks 40, chunks 618
  (4,900 of CPU over 16 threads), ordering 90, the draws' slots 55 to 77, filling them 110.
- What's left is docs/DEFECTS.md's: every sprite is still built each frame. The bridges' empty
  chunks take about 160 µs of the 618.

## Goal

Terrain's Survey view spends its frame on the main thread, building every tile sprite it shows.
Cut the main thread's share of drawing tile worlds from about 3.8 ms to under 1 ms, with the same
image.

## Where the time goes

Survey, release build, headless at 1600x900, after this pass's first fix. The frame is 3.96 ms
(p50), of which the main thread's update is 3.89 ms and the GPU 0.13 ms. Scratch timers in
`WorldsDrawn::draw` split it, a frame's mean over 300 frames; the build with them ran about a tenth
slower.

| Part | Time | What it does |
|---|---|---|
| Chunks' ring | 0.17 ms | Each chunk's tiles and those round it, as characters, levels and floors |
| Corner pieces | 2.54 ms | Ground and cliffs on the dual grid: 24,576 corners, 103 ns each |
| Objects | 0.38 ms | Trees, deposits, ramps and their ground under them |
| Ordering | 0.06 ms | Slot by slot across each row of chunks, walkers among them |
| Hand-off | 0.73 ms | 34,466 sprites into `Draws`, 21 ns each |
| Both bridge worlds | 0.33 ms | 24 chunks each, 7 sprites each |

Every frame rebuilds every sprite of the 24 chunks seen, whether or not anything changed.

## Options

| Option | Main thread | CPU in all | New state | Risk |
|---|---|---|---|---|
| A. Build chunks on the job system's threads | ~0.5 ms | ~4 ms | A buffer per chunk | Low: the same function and order |
| B. Keep each chunk's sprites until what it's built from changes | ~0.5 ms | ~0.5 ms | Kept sprites, and what each was built from | Medium: a missed input draws stale tiles |
| C. Keep chunks' sprites on the GPU, drawn by a chunk's matrix | ~0.05 ms | ~0.05 ms | Buffers the renderer keeps | High: a new renderer interface |
| D. Cheaper corners: levels and grounds read once per tile, one copy fewer | ~2.5 ms | ~2.5 ms | None | Low, and the gain is a guess |

Pick: **A**.

- It gives the same output by construction, and it keeps nothing that can go stale.
- It follows `Made::make` and `fill_sprites`, which halve their work over `jobs::join`.
- DEFECTS' first Rendering row names the same fix for lines' items.

Why not the others now:

- B must invalidate a chunk on its tiles, its edits and floors and its neighbors', the world's
  `TileWorld`, its sheet, tint, doors passed, roofs lifted, rooms' roofs and animated tiles' frames.
  Water's two frames would rebuild every chunk with water once a second: up to today's 3 ms, in
  one frame.
- C is right once a game's CPU in all, not its main thread, runs short. It spans gg-renderer.
- D can follow A, if A's threads turn out busy.

## Interfaces

gg-renderer gains `SpriteSlots::set_shaded`, the slot twin of `Draws::extend_shaded_sprites`: the
hand-off of shaded sprites needs it. In `draw/tile_world.rs`:

- `WorldsDrawn` keeps a buffer per chunk seen, reused frame to frame: its lowest ground, its
  sprites by slot (`over`), and its `Rows`.
- `Looks::chunk` fills one chunk's buffer. `jobs::join` halves the keys until a chunk each.
- `order` reads each chunk's buffer in key order, as it reads `over` now. So the order drawn is the
  same.
- The hand-off fills `Draws::sprite_slots` on the job system's threads, as `fill_sprites` does:
  each chunk's lowest ground straight from its buffer, then what `order` put in order.

## Tests and the end-to-end check

- gg-engine's 53 tile tests. The ordering test builds its chunks' buffers; its expectation is
  unchanged.
- gg-renderer's `shaded_sprite_slots_draw_as_extended_shaded_sprites`, lit sprites and unlit. It
  fails with `set_shaded` writing `set`'s parameters.
- The `frames` GPU test, whose tile world is made where drawn: steady frames still don't allocate
  once each chunk's buffer has grown.
- A scratch test, deleted: a terrain world drawn with the draws' cap inside its lowest ground,
  inside the rest, and past both, draws up to the cap and counts the rest as dropped.
- End to end: Survey captured stopped from the builds before and after, byte for byte the same.
  Frame times in alternating runs, Survey and a playing scene with tile worlds (Building).

## Steps

1. A buffer per chunk, still filled on the main thread: structural, the same output. Done.
2. Chunks built on the job system's threads. Done.
3. The hand-off filled on them. Done.

Steps 1 and 2 passed the tile tests and Survey's capture, not the other gates. So they'd go into
one commit with step 3, which passed everything.

## Risks and rollback

- Ticks that run away from the main thread share the job system's threads, so drawing can wait on
  them. Building's run measures that.
- Reverting option A's commit rolls it back, apart from the first fix's.
- Each chunk index keeps the largest buffer it has held: up to 289 chunks' worth, as large as the
  chunks a view of 17 by 17 draws.
