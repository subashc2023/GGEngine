# Glowing tiles: item 5's last part

Status: done (2026-12-18). Built on `1364080` with `Tile::glow`, `Spot::Glows`, right-edge `TileLight` column clamp, Caves and Fortress dusk glow/lighting, and Fields' rising flames and point lights.

## Goal

Fortress's lava and fire, and Fields' fire, glow and light what's near them, as 2D sprites already
do ([showcase-aaa.md](showcase-aaa.md)'s item 5). The item's diagnosis
holds for Fortress only: Fields' fire isn't a tile (below).

## What the engine does now

- **One color a map.** Each tile draws as a sprite of its sheet's cell, times the map's `color`
  and the entity's `Tint`: `Cells::sprite` in
  [draw/tile_map.rs](../crates/gg-engine/src/draw/tile_map.rs), `Looks::color` in
  [draw/tile_world.rs](../crates/gg-engine/src/draw/tile_world.rs). A plain sheet's sprites are
  unlit; a baked sheet's are lit through its normal and surface maps.
- **Glow works for sprites.** The sprite shader multiplies texel by color unclamped, and a 2D
  Environment's bloom spreads colors past 1. So a map whose `color` is past 1 glows whole.
- **Tile light can't brighten a tile.** `TileLight` floods each character's `TileShine::emission`,
  the sky and `TileLamp`s each frame, drawing's alone. A sprite's corners carry the light clamped to
  0..1, as square roots in 5 or 6 bits (`Sprite::params_in`). So a shine past 1 reaches farther but
  never lifts its tile past its sheet, and a lava tile draws times its own light, tinted by it.
  PLAN's Tile light row defers "light brighter than 1 at corners".
- **Point lights shade lit sprites only**, so they never reach a plain sheet's tiles.
- **Baked glow maps are written, never drawn.** The cooker writes `<sheet>.glow.png` for emissive
  materials; `Described` loads only the normal and surface maps.
- **Fortress** ([fortress.ron](../games/showcase/scenes/fortress.ron)): one `TileMap`, 96 by 54, on
  `materials.png` (80 by 4 pixels, 20 plain cells). Lava `!` (cells 14 and 15, 77 tiles) and fire
  `^` (cells 10 and 11) move by `TileRules` at 12 steps a second; fire spreads through 317 wood
  tiles, over 50 at once (`the_fortress_scenes_rules_burn_and_cool`). No Environment, light or
  backdrop.
- **Fields** ([fields.ron](../games/showcase/scenes/fields.ron)): a `TileWorld` on the baked
  `terrain_baked.png`. Fire is `TileFields`' value per tile: a burning tree stays `T` until it burns
  to `x`. Nothing draws it ("shown by numbers, until fields are drawn", the showcase's main.rs);
  `grove.luau` counts it. No Environment or light. Drawing fields' firelight is the colony
  flagship's deferred first hook (PLAN).
- **Caves**: a `TileWorld` on `materials.png` under `TileLight`, shines for lava `~` (1.3, 0.4,
  0.06) and the miner's torches `*`, bloom 0.08. Its lava lights the rock but doesn't bloom.
- **Scenes with tile maps or worlds** (grep of `TileMap:` and `TileWorld:` in every game's scenes
  and prefabs): artillery, building, caves, climb, colony, fields, fortress, iso, paths, scout,
  swarm, talk, terrain (two views) and village. They hold 85 `Tile`s, cliffs and roofs included.
- **Hashes.** The world hash reads every reflected field. Of the references, only gg-sim's
  `navigation_in_2d_hashes_as_its_reference_says` and `flow_fields_hash_as_their_reference_says`
  hold tile maps. The crossing (welcome, interface, world), the sandbox and Shards hold none.

## Open questions (my pick first; the build takes the pick)

1. **Glow's home: `Tile::glow`**, on the legend entry beside `frames` and `rate`, which already say
   only how it draws. The cost is once: 85 lines of scenes and two gg-sim hash constants. Others:
   - a `TileGlow` component of its own, which changes no scene or hash, but makes a third list by
     character beside the legend and `TileLight`'s shines;
   - `TileShine::glow`, which would need `TileLight` to glow. Its sky comes down columns, which
     darkens top-down maps, and it floods each frame.
2. **A glowing tile takes no light**: tile light, level shade and the frame's lights leave it at
   its colors times its glow, as an emitter shows. Other: glow multiplies after light, so a lava
   tile's own shine tints and dims it.
3. **A scalar**, scaling the sheet's colors, so hues hold until a channel clips: lava's red clips
   first and its core warms to yellow. Other: an RGB glow, if captures show cores the wrong hue.
4. **Fortress lights by tile light at a dusk sky**, so lava and fire are the scene's lights. Others:
   a day sky, where their light shows only underground; or bloom alone, which lights nothing.
5. **Fields' fire as flames a script spawns** from a prefab on each burning tile: particles adding
   light past 1, and a point light on the baked tiles, which are lit, over a base directional
   light. No engine change. Others:
   - wait for drawing fields, the flagship's hook;
   - a `TileLight` that reads the fire field: the side-view sky again, and still no flame drawn.
6. **Caves adopts glow** on its lava and torches. Other: leave Caves as it is.
7. **A PLAN Deferred row**: "A baked sheet's glow map drawn over its sprites | Baked art has
   emissive materials". Other: no row.

## Options

How a tile glows:

| Option | Trade-offs | Pick |
|---|---|---|
| A. `Tile::glow`, a scalar a legend entry | One field. Drawing multiplies it in where it already holds the `Tile`. Changes 85 scene lines and two hash constants | Yes |
| B. An emission sheet beside the color sheet | Per texel. An unlit sprite's free texture slots carry tile light's corners, so it needs a second draw per tile or a wider sprite. A plain sheet needs a second file drawn by hand | No; the path for baked art, whose glow maps exist (question 7) |
| C. A color a legend entry (`Vec4`) | Tints too. Whether a tile glows, and skips light, would be read from a channel past 1: implicit. Four numbers to set | No |
| D. Colors per placed tile | The map is text: a character has no room for a color | No |
| E. A second map of the glowing tiles, its `color` past 1 | No engine change. But `TileRules` and physics read one map, and lava spreads fire into wood | No |

How a glowing tile lights what's near:

| Option | Trade-offs | Pick |
|---|---|---|
| L1. `TileLight` shines | Exists. Follows tiles as rules move them. A flood over the tiles in view each frame (~5,200 in Fortress). Side-view sky | Yes, Fortress and Caves |
| L2. A point light per glowing tile | Plain sheets' tiles are unlit, so lights miss them. Hundreds change each tick in Fortress. 4,096 cap; 500 lights cost 0.18 ms | No for tiles; yes for Fields' ~20 flames on lit tiles |
| L3. A light per chunk region | Fewer lights, still unlit tiles, and a merge to write | No |
| L4. A light map (a texture of emission, spread on the GPU) | New passes; PLAN's Radiance Cascades row | No |

## Design

- **Glow.** Where a chunk or map builds a tile's sprite, a tile with a glow above 0 draws its
  colors times the glow in RGB, alpha kept, unlit, at `Spot::Glows`. Ground pieces, objects,
  `under` tiles, cliffs, ramps and room roofs alike: each has its `Tile` at hand.
- **No light on it.** `TileLights::shade(Spot::Glows)` gives white corners, which pack exactly to
  1. A tile world's glowing tile takes a level shade of 1. A lit sheet's glowing tile draws unlit,
  without its maps.
- **Its light is its shine's.** A scene gives the character a `TileShine`; the flood lights the
  tiles round it and the sprites over them, as today. Glow and reach stay apart: a shine past 1
  reaches farther, a glow past 1 shows brighter.
- **Determinism:** render-only. The hash reads the field as data, so editing a glow changes the
  hash as any field does.
- **Limits:** a glowing tile ignores a lamp passing over it; a shine lights at most full light, so
  only glowing tiles bloom.

### Cost

| Where | Added |
|---|---|
| Survey's chunks: 34,466 sprites, ~4.9 ms of 16 job threads | A compare per sprite on the `Tile` already read: under 35 µs of CPU, ~2 µs a thread. The main thread's hand-off reads the same tuple: `Spot` stays 24 bytes with a unit variant |
| A tile map's sprites (Fortress: 5,184 tiles) | The same compare, and a multiply on each glowing tile |
| Fortress's tile light | Seed and three floods over ~5,200 tiles plus 13 of reach, and 4 corner means a sprite: est. 0.2 to 0.4 ms of the main thread in release. Its sprites build on the CPU already |
| Fortress's bloom | Caves' and Climb's passes; not measured |
| Fields | Bloom, a directional light, up to ~20 point lights (500 took 0.18 ms) and ~20 emitters of ~25 particles |
| Memory | 4 bytes a legend entry |

Budgets in release, headless at 1600x900, three alternating runs a build: Survey's frame p50 within
0.02 ms of 1.15 ms; Fortress's frame at most 0.5 ms more; Fields' GPU at most 0.2 ms more.

## Interfaces

gg-sim, [tile_map.rs](../crates/gg-sim/src/tile_map.rs), in `Tile` after `rate` (so scenes write it
after `rate:`), default 0.0:

```rust
    /// How bright it shows, as times its colors, whatever light reaches it: 0 (default) for a tile
    /// that light shades.
    ///
    /// Past 1 it blooms, as lava and fire do. It takes no tile light, level shade or light of the
    /// frame's. It lights nothing: a [`TileLight`](crate::TileLight)'s shine for its character
    /// lights the tiles round it.
    #[reflect(min = 0.0)]
    pub glow: f32,
```

- Reflection refuses a glow below 0 or not finite from scenes and tools (`reflect.out_of_range`).
  Drawing takes a glow from Rust that isn't finite and above 0 as none, as `Emission::softness`
  does. No new diagnostic.
- The field and both docs below are runtime text in the Inspector and the tool API. Luau can't
  reach legends, which are lists.
- `TileMap`'s doc gains **Glow.**: "A [`Tile`] with a `glow` draws its colors times it, past every
  light, so lava and fire bloom." `TileLight`'s Drawing bullet gains: "A glowing tile
  ([`Tile::glow`]) shows its own colors."

gg-engine, `draw/tile_map.rs`:

```rust
pub(crate) enum Spot {
    Tile([i64; 2]),
    Corner([i64; 2], u8),
    /// A glowing tile's ([`Tile::glow`]): it takes no light but its own.
    Glows,
}

/// `sprite`, at `spot`, as `tile` draws it: a glowing tile's colors times its glow, unlit, at
/// [`Spot::Glows`]; another's as it is.
pub(super) fn glowing(tile: &Tile, sprite: Sprite, spot: Spot) -> (Sprite, Spot);
```

- `draw/tile_light.rs`: `TileLights::shade` gains `Spot::Glows => [Vec3::ONE; 4]`.
- `draw/tile_world.rs`: `Looks::chunk` passes each tile's sprite through `glowing`; a glowing
  tile's shade is `[1.0; 4]`.
- **Scenes:** every `Tile` writes `glow: 0.0`. A scene without it loads (default 0). One with it
  doesn't load in an engine without it (`reflect.no_field`).

No renderer change: gg-renderer, its shaders and its reference images stay as they are.

## Tests and the end-to-end check

| Test | What it checks | Fails when |
|---|---|---|
| `glowing_tiles_draw_their_colors_times_their_glow`, draw/tile_map.rs | `#` and `!` (glow 3), the map's color (0.5, 0.5, 0.5, 0.8) and a tint: `!` is color × tint × 3 in RGB with alpha kept, at `Spot::Glows`; `#` as before; a glowing `under` tile glows beneath its object | Glow ignored, or alpha scaled |
| `a_glowing_tile_in_a_chunk_draws_unlit_and_unshaded`, draw/tile_world.rs, its `chunk` helper on a described sheet with levels and `level_shade` | A glowing object and ground piece: color × glow, `lit: false`, no maps, shade `[1.0; 4]`, `Spot::Glows` | Reverted |
| `glowing_tiles_take_no_tile_light`, sim_tests/tile_light.rs | `ground()`'s lava, glow 2, sky 0.3: `draw_world`'s draws equal a want of the lava times 2 under white corners, the rest as `shade` gives | The `Glows` arm missing: lava draws times its own light |
| `lit_frames_*` and `frames`, a glowing entry added to their legends | Glowing tiles allocate nothing in steady frames | The path allocates |
| `every_scene_loads_and_saves_as_it_is` | The 14 scenes write `glow` | A scene lacks it |
| gg-sim's two navigation hash references | Re-pinned, the agreed change in what the hash reads | Another change moved them |
| Fields' grove test, extended | A flame stands on each burning tile within the script's interval, none outlives its fire by more, none is left once the grove is out | The script is gone, or a flame outlives its fire |

The first three fail with the change reverted. `the_fortress_scenes_rules_burn_and_cool` stays as it
is: glow and light are drawing's.

**End to end:**

- Captures, stopped at a fixed tick, of the 14 scenes and Terrain's two views, from the builds
  before and after step 1: byte for byte the same.
- Before and after steps 2 to 4, at the same ticks: Caves; Fortress while fire burns and once the
  dam's water meets the lava; Fields while the near grove burns. A gg-looker judges them against the
  audit's bar: lava and fire bloom, light reaches the dirt and wood round them, edges stay crisp.
- Timing as the Cost section says, the run's mean GPU time beside the frame's p50.
- Debug runs of Caves, Fortress and Fields log no validation message.

## The scenes

Starting values; captures set them.

- **Caves:** `~` glow 2.5, `*` glow 3. Its tile light and bloom stay.
- **Fortress:**
  - An Environment as 2d-glow's: tonemapper `None`, antialiasing `None`, no ambient occlusion, bloom
    0.06, low because pixel art.
  - A dusk backdrop sprite on the camera, as Caves' Sky.
  - `!` glow 3, `^` glow 3.5.
  - A `TileLight`: sky (0.32, 0.36, 0.55), ambient (0.03, 0.03, 0.05). Shines: `!` (1.0, 0.45,
    0.12), `^` (1.0, 0.62, 0.3); `%`, `o` and `.` opacity 0.15, so the sky stops at the ground and
    lava lights a few tiles into it.
- **Fields:**
  - The same Environment, and a directional light along -Z at 2d-glow's 123,500 lux, so lit tiles
    keep their colors outside the flames' pools.
  - `prefabs/flame.prefab`: a fire emitter, additive, colors from (3, 1.2, 0.3) to (1.2, 0.3, 0.05),
    rising; a point light (1, 0.6, 0.25), its intensity set from Horde's hero's; `DespawnWhenDone`.
  - `scripts/flames.luau`, on a new entity: every 8 ticks it spawns a flame on each burning tile of
    the groves' rectangle (17, 9 to 24, 12) that has none. A flame stops its emitter and light once
    its tile's fire is out, and goes once its particles have.

## Steps

Each step is one commit and leaves the gates green. No structural step: nothing moves, and the new
path sits beside the old.

1. **`Tile::glow`** (engine). The field, `glowing`, `Spot::Glows`, the tests above.
   - The 14 scenes re-saved by a scratch ignored test that loads and saves each, as the merges were,
     never committed. The diff adds only `glow: 0.0,` lines, 85.
   - gg-sim's two navigation constants re-pinned.
   - The byte-for-byte captures, and Survey's timing.
2. **Caves glows** (scene). Captures and the gg-looker.
3. **Fortress glows and lights** (scene). Captures, the gg-looker, Fortress's timing.
4. **Fields' flames** (scene, prefab, script, test). Captures, the gg-looker, Fields' timing.
5. **Docs.**
   - ARCHITECTURE.md's tile light section: a glowing tile shows its colors times its glow, white
     at its corners.
   - The showcase's main.rs: Fortress's, Caves' and Fields' lines.
   - showcase-aaa.md's item 5, PLAN's row if question 7 says so, and this plan's status.

## Files the build touches

| Step | Files |
|---|---|
| 1 | `crates/gg-sim/src/tile_map.rs`, `tile_light.rs` (doc), `navigation/flat_tests.rs`, `navigation/flow_tests.rs`; `crates/gg-engine/src/draw/tile_map.rs`, `draw/tile_world.rs`, `draw/tile_light.rs`, `sim_tests/tile_light.rs`, `tests/frames.rs`; the 14 scenes |
| 2 | `games/showcase/scenes/caves.ron` |
| 3 | `games/showcase/scenes/fortress.ron` |
| 4 | `games/showcase/scenes/fields.ron`, `prefabs/flame.prefab` and its ID file, `scripts/flames.luau`, `src/tests.rs` |
| 5 | `ARCHITECTURE.md`, `games/showcase/src/main.rs`, `docs/PLAN.md`, `plans/showcase-aaa.md`, `plans/tile-glow.md` |

Other plans in flight may touch showcase-aaa.md's item 5, ARCHITECTURE.md and the showcase's
tests.rs: take step 5 last, and merge those by hand.

## Risks, rollback and what changes

- **Fortress at dusk.** Tile light darkens all of the map. If the gg-looker calls it worse, the sky
  rises toward 1 and only the ground and the fire's surroundings change.
- **Tile light's cost on Fortress** is an estimate. Past 0.5 ms, Fortress keeps glow and bloom
  alone, and its light waits for a cheaper flood.
- **Fields under a directional light.** Baked normal maps shade faces turned from the view, so
  Fields will look unlike Terrain and Building, which keep no lights.
- **Bloom softens pixel art** by its share: bloom stays at or under 0.06 there.
- **Rollback:** revert in reverse. Reverting step 1 takes the field and the 85 lines together;
  steps 2 and 3 first, since they set glows.
- **Observable changes:**
  - A public reflected `Tile::glow`, and new runtime text on `Tile`, `TileMap` and `TileLight`.
  - Every scene with tiles writes `glow: 0.0`.
  - gg-sim's two navigation hash constants. Old recordings of worlds with tile maps no longer
    replay; none is kept.
  - Caves, Fortress and Fields look different; Fortress pays tile light, Fields lights and
    particles. Fields gains a prefab, a script and an entity.
  - No reference image, crossing hash, sandbox or Shards reference changes.

## Not verified while planning

- The gates' baseline at 94861f08; the build runs the fast checks first.
- Fortress's frame time now, and tile light's cost on it. `lit_frames_probe` in release calibrates
  the flood per tile. A cost past 0.5 ms changes question 4's pick.
- `materials.png`'s lava and fire texels, so how a scalar glow clips their hue. Cores of the wrong
  hue change question 3's pick to RGB.
- Bloom's GPU time at 1600x900.
- How Fields' baked tiles read under a directional light, and flames rising in its oblique look.
  If they read badly, Fields' flames keep their glow and drop their lights.
- How many trees burn at once in Fields, which sets its lights' count.
- That `Spot` stays 24 bytes with a unit variant.
