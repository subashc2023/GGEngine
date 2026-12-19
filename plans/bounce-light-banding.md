# Bounce Light Wall Banding, Probe Relocation, and Settling

Status: completed (2026-12-19).

## Goal

Eliminate the visible grid-aligned stripes and blocky plateaus that DDGI bounce light produces on flat
walls, ceilings, and boxes (most prominently in the emissive-only Cornell box `1 Ceiling light`),
while preserving zero light leaking across thin or double-sided walls, fast settling, and full
agreement with the 8-bounce path-traced reference.

## What happens now

In `games/showcase/scenes/cornell_box.ron` (`1 Ceiling light`, `spacing = 0.0625`, ~8.8 cells across
the 0.55 m box), four mechanisms combine to stamp the probe grid onto surfaces:

1. **Steep `saturate(dot)^2` front-hemisphere weight collapses trilinear interpolation into a
   probe-grid staircase** (`crates/gg-renderer/shaders/bounce.slang:269-273, 366-370`):
   ```slang
   float wrap = saturate(dot(dir_world, ways.vertex_normal));
   float weight = wrap * wrap + 0.0001;
   ```
   For a flat wall at perpendicular distance $h$ (in cells) from its nearest interior probe plane, a
   valid unobstructed interior probe at lateral offset $r$ along the wall receives weight
   $\frac{h^2}{h^2 + r^2}$. Because Cornell box walls sit $h \approx 0.28\text{--}0.50$ cells from
   their nearest probe plane, a valid neighbor 1 cell away along the wall is suppressed by
   **5×–14×** (and up to **26×** diagonally on the ceiling). Multiplying trilinear `(1 - alpha)` /
   `alpha` by this peaked Lorentzian creates flat plateaus opposite each probe and steep Mach-band
   cliffs halfway between probes (measured gradient slope ratio **24.8×–48.6×** across Cornell box
   walls vs **1.65×** for plain bilinear/trilinear). Because `1 Ceiling light` has no analytical
   lights, 100% of direct illumination passes through this grid.

2. **Same-frame probe relocation writes stale-origin rays into the new offset**
   (`crates/gg-renderer/shaders/probes.slang:405-425, 469-477`):
   - `probes_main` traces 64 rays from `prev_offset`.
   - `states_main` then computes `new_offset` (pushing probes within `0.15 * spacing` of a wall or
     pulling them back) and writes `(new_offset, next_state)` to `states_storage` while setting
     `active = true, reset_age = true` and advancing `next_state` monotonically.
   - `irradiance_main` and `distances_main` immediately run in the **same frame**, overwriting the
     probe's irradiance and Chebyshev distance moments with rays traced at **`prev_offset`** even
     though shading now evaluates the probe at **`new_offset`**.
   - Additionally, relocation stays active even on settled probes (`prev_state >= WARM_AGE`), so
     rotated 64-ray Fibonacci directions near grazing walls (especially the rotated `doubleSided: true`
     Cornell blocks where `backs == 0` never culls inside-block probes) can jitter offsets right
     before `StaticTracker` freezes the volume.

3. **Cascade 0 vertical `edge_fade` (`1.5` cells) clips the Cornell box ceiling into Cascade 1**
   (`crates/gg-renderer/src/bounce_light.rs:81`, `crates/gg-renderer/shaders/bounce.slang:239-240, 334-335`):
   - `PROBES = [24, 12, 24]` gives 11 vertical cells. With `edge_fade = smoothstep(0.0, 1.5, ...)`,
     only `11 - 3 = 8` vertical cells (`0.50 m` at `spacing = 0.0625`) have full Cascade 0 weight,
     shorter than the `0.5488 m` Cornell box.
   - At the ceiling (`local.y ≈ 10.14`, `from_edges.y ≈ 0.86`), `edge_fade ≈ 0.59`, blending
     **~41%** from coarser Cascade 1 (`spacing = 0.125`, ~4.4 cells across the box).

4. **EMA step-down cliff and short quiet window freeze low-sample Monte Carlo variance**
   (`crates/gg-renderer/shaders/probes.slang:591-604`, `crates/gg-renderer/src/bounce_light.rs:113`):
   - `base_alpha` uses `1 / (age - 5)` for `age = 7..=10` (5 independent passes = 320 primary + 80
     NEE rays), then abruptly drops 8× from `0.20` at `age = 10` to `0.025` at `age = 11`.
   - `StaticTracker` runs only `QUIET_FRAMES = 8` frames after `settling()` clears (~1–2 extra
     updates per probe at `0.025`), locking ~2–5% probe-to-probe variance permanently into the atlas.

5. **Unlit fallback skips emission when bounce light is toggled OFF**
   (`crates/gg-renderer/shaders/shading.slang:1692-1696`):
   - With `light_count == 0 && specular_levels == 0 && probes.irradiance == 0`, `lit()` returns raw
     `color` (albedo) before shading and before `+ emission`, turning the emissive ceiling quad
     (`baseColor = [0, 0, 0]`, `emissiveStrength = 17`) solid black while flattening the walls and
     hiding the white blocks against the white back wall.
   - Note: flat unlit albedo in a lightless scene is intentional (`canvas_ui.rs` explicitly tests
     that lit sprites show their base color without lights), so only whether scene-unlit lit
     materials should include `+ emission` is an open question below.

## Assumptions

- `cornell_box*.glb` stays `doubleSided: true` (it is generated from the Cycles reference scene
  `cornell_box.txt`); DDGI must look clean on `doubleSided: true` geometry without requiring assets
  to be single-sided.
- Zero light leak across thin/single-sided/double-sided walls (`bounce_light_single_sided_slab_neither_blots_nor_leaks`)
  and normal-map smoothness (`bounce_light_normal_mapped_wall_no_dark_bias_artifacts`) are hard
  invariants.
- VRAM stays at **30.6 MiB** (`PROBES = [24, 12, 24]`) unless we explicitly opt to grow the grid.
- No new dependencies, wire protocol changes, or public API changes.

## Options

### 1. Front-hemisphere wrap weight (`crates/gg-renderer/shaders/bounce.slang`)

1. **Pick: Flat-top $C^1$ smoothstep `smoothstep(0.0, WRAP_KNEE, dot(dir_world, ways.vertex_normal))`
   with `WRAP_KNEE = 0.20` and `0.0001` floor (shared helper used by both `cascade_bounce` and
   `cascade_bounce_pair`).**
   - `dot <= 0.0` (any probe behind the surface plane, including probes inside `doubleSided: true`
     blocks or behind thin walls): weight is `0.0001` — identical zero-bleed rejection to today.
   - `dot >= 0.20` (all valid coplanar interior probes at $r \le 1.4$ cells when $h \ge 0.28$):
     weight is `1.0`, restoring true bilinear/trilinear interpolation across every flat wall and
     ceiling.
   - Analytic check on Cornell box walls: reduces wall gradient slope ratio from **24.8×–48.6×**
     down to **~1.6×** (matching pure trilinear) while keeping `dot <= 0` rejection untouched.
   - Trade-off: probes at very shallow front-hemisphere angles (`0 < dot < 0.20`, e.g., $h < 0.2$
     cells from a surface) still ramp smoothly to `0`, avoiding grazing leaks around corners.
2. Classic Majercik DDGI wrap `pow(0.5 * (dot + 1.0), 2) + 0.2`.
   - Rejected: gives `0.45` weight at `dot = 0` and `0.20–0.45` behind walls, leaking light across
     thin and `doubleSided: true` walls.
3. Unsquared `saturate(dot) + 0.0001`.
   - Rejected: still suppresses coplanar neighbors by **2.2×–3.7×** (5× diagonally on ceiling),
     leaving visible Mach bands.

### 2. Probe relocation (`crates/gg-renderer/shaders/probes.slang`)

1. **Pick: Keep relocation to initial placement (`prev_state < RELOCATE_MAX_AGE = 4.0`) and never
   write mismatched-origin rays when `new_offset != offset`.**
   - When `prev_state == 0.0` (entering probe): store `new_offset`, write initial rays with
     `reset_age = true` so the probe isn't black for 1 frame, and keep `next_state = 1.0` so the
     next frame immediately traces from `new_offset` at `age = 2` (`alpha = 0.90`).
   - When `0.0 < prev_state < RELOCATE_MAX_AGE` and `any(new_offset != offset)`: store `new_offset`,
     set `active = false` for `irradiance_main`/`distances_main` this frame (preserving prior valid
     texels instead of overwriting with `prev_offset` rays), and keep `next_state = prev_state + 1.0`
     (monotonic, so settling can never stall) so the next frame traces from `new_offset` with high
     `base_alpha = 0.90`.
   - Once `prev_state >= RELOCATE_MAX_AGE`: freeze near-wall push/pull nudging (while keeping
     backface inside-geometry culling `backs >= 16` active at all ages so moving solids still turn
     probes OFF and re-enter cleanly).
   - Trade-off: if a dynamic wall moves close to a settled probe without engulfing it (`backs < 16`),
     the probe keeps its offset until a full reset/wrap or engulfment. Acceptable because Chebyshev +
     `NORMAL_BIAS` + `smoothstep(0.0, 0.20, dot)` already handle near-wall probes cleanly.
2. Add a second ray-trace dispatch after `states_main` for relocated probes.
   - Rejected: doubles probe trace pass complexity and GPU cost for a rare placement event.

### 3. Cascade 0 vertical coverage (`crates/gg-renderer/shaders/bounce.slang`)

1. **Pick: Narrow `EDGE_FADE_CELLS` from `1.5` to `1.0` cell (`PROBES = [24, 12, 24]` unchanged).**
   - Gives `11 - 2 = 9` full-weight vertical cells (`0.5625 m` at `spacing = 0.0625`), raising
     Cornell box ceiling Cascade 0 weight from **0.59 → 0.95** while preserving a full 1-cell
     $C^1$ `smoothstep` transition into Cascade 1.
   - Zero extra VRAM, zero extra probe budget, zero extra settling frames.
2. Raise `PROBES` from `[24, 12, 24]` to `[24, 16, 24]`.
   - Trade-off: gives `13` full-weight vertical cells at `1.5`-cell fade, but increases probe count,
     atlas VRAM (+10.2 MiB), and settling frames by **+33%** on every scene.

### 4. EMA tail & static refinement (`crates/gg-renderer/shaders/probes.slang`, `crates/gg-renderer/src/bounce_light.rs`)

1. **Rejected after measurement: Continuous `max(1.0 / float(age - 5u), 0.025)` past `WARM_AGE` + `QUIET_FRAMES = 16`.**
   - Measured on the GPU test suite: keeping `base_alpha = 1/6 = 0.167` at `age = 11` (after
     `settling()` clears) regressed `static_stability` consecutive p99 by **12×** (`0.29 → 3.50`
     sRGB levels, max `6.96`) and `floating_origin_rebase` +16f p99 by **5×** (`1.02 → 5.32`), with
     zero improvement in Cornell box wall smoothness (`0.0344 → 0.0353`).
   - Kept the existing `age <= uint(WARM_AGE)` step-down to `0.025` and `QUIET_FRAMES = 8` for
     post-settle temporal stability.
2. Raise `WARM_AGE` from `10` to `16`.
   - Rejected: slows down settling and every GPU test (especially on walked-BVH / lavapipe) by ~50%.

### 5. Scene-unlit fallback emission (`crates/gg-renderer/shaders/shading.slang`)

1. **Pick: Leave `shading.slang:1692-1696` unchanged in this change (or optionally add `+ emission`
   only when `(material.flags & UNLIT) == 0`).**
   - Keeping the unlit fallback untouched avoids surprising any lightless-scene test or
     `KHR_materials_unlit` expectation; adding `+ emission` for scene-unlit lit materials is a
     one-line option if you want emissive panels in lightless scenes to glow white instead of black
     when bounce light is toggled off.

## Open questions (my pick first)

1. **Cascade 0 vertical coverage: narrow `EDGE_FADE_CELLS` to `1.0` (0 VRAM / 0 settle cost) vs
   grow `PROBES.y` from `12` to `16` (+10.2 MiB VRAM, +33% settle time)?**
   - Pick: `EDGE_FADE_CELLS = 1.0` (keeps `PROBES = [24, 12, 24]`).
2. **Scene-unlit fallback when bounce light is OFF: keep as-is, or add `+ emission` for lit
   materials so the Cornell ceiling light glows white instead of black?**
   - Pick: Add `+ emission` when `unlit && (material.flags & UNLIT) == 0` (so explicitly
     `KHR_materials_unlit` materials stay unchanged, lightless sprites/meshes without emission stay
     bit-identical, and emissive panels like the Cornell ceiling light aren't black when bounce
     light is toggled off).
3. **Should we also commit the already-verified `entities` dirty-tracking fix (from Part 1) before
   starting implementation here?**
   - Pick: Wait until you ask to commit, per `AGENTS.md` (keeping it separate from bounce-light
     work).

## Interfaces

No public Rust API, wire protocol, scene schema, or asset format changes. Internal shader and
module changes:

- `crates/gg-renderer/shaders/bounce.slang`:
  - Add constants `WRAP_KNEE = 0.20`, `EDGE_FADE_CELLS = 1.0`.
  - Extract a small pure helper `front_hemisphere_weight(float3 dir_world, float3 vertex_normal)`
    used by both `cascade_bounce` and `cascade_bounce_pair`:
    ```slang
    float front_hemisphere_weight(float3 dir_world, float3 vertex_normal) {
        return smoothstep(0.0, WRAP_KNEE, dot(dir_world, vertex_normal)) + 0.0001;
    }
    ```
  - Use `EDGE_FADE_CELLS` in `smoothstep(0.0, EDGE_FADE_CELLS, ...)` in both `cascade_bounce` and
    `cascade_bounce_pair`.
- `crates/gg-renderer/shaders/probes.slang`:
  - Add `static const float RELOCATE_MAX_AGE = 4.0;`.
  - In `states_main`: guard near-wall push/pull relocation with `prev_state < RELOCATE_MAX_AGE`;
    on first push-out from grid center (`off_len == 0.0`) re-enter once from `new_offset` with
    `active = false, next_state = 0.0` (guaranteed to terminate since `length(new_offset) >= 0.05`);
    when `prev_state > 0.0 && any(new_offset != offset)`, keep `active = false` for this frame's
    `irradiance_main`/`distances_main` while advancing `next_state` monotonically so the next frame
    traces from `new_offset`.
- `crates/gg-renderer/shaders/shading.slang`:
  - In `lit()`: when `unlit && (material.flags & UNLIT) == 0`, return
    `float4(min(color.rgb + emission, BRIGHTEST), color.a)` for `VIEW_MODE_LIGHT`.
- `docs/DEFECTS.md`: update row 138 only if any residual defect changes.

## Tests and end-to-end check

1. **New GPU regression test in `crates/gg-renderer/tests/gpu/bounce_light.rs`** (must fail before
   the shader fix and pass after):
   - Render the emissive-only Cornell box (`cornell_box.txt`, `spacing = 0.0625`, `bounce_light`
     settled + quiet frames) at `256×256` (high enough to resolve ~28 px per probe cell so
     probe-period Mach bands are cleanly measurable, unlike the existing `128×128` 3×3 Laplacian).
   - Measure vertical and horizontal **second-difference / gradient-ratio smoothness** across the
     interior of the red wall (`part 11`), green wall (`part 10`), and back wall (`part 9`),
     comparing both max/min directional slope ratio and multi-scale (probe-cell-period) residual
     against the smooth path-traced reference.
   - Verify the existing emissive Cornell box mean-luminance agreement with 8-bounce path tracing
     still holds within `<= 20%`.
   - If Open Question 2 is approved: assert that with `bounce_light: None` on the emissive Cornell
     box, the ceiling emitter quad is bright (not black) while non-emissive walls stay unlit.
2. **Existing bounce-light GPU suite (`cargo test -p gg-renderer --test gpu -- bounce_light`)**:
   - All 11 existing tests (both ray-query and walked-BVH variants = 22 tests), specifically
     verifying:
     - `bounce_light_single_sided_slab_neither_blots_nor_leaks` (no light leak into dark room, no
       dark blotches on lit side)
     - `bounce_light_normal_mapped_wall_no_dark_bias_artifacts`
     - `bounce_light_cornell_box_color_bleed_and_energy`
     - `bounce_light_emissive_only_cornell_box_lights_without_direct_lights`
     - `bounce_light_static_scene_pixel_percentile_stability` (determinism + temporal stability)
     - `bounce_light_covered_glossy_floor_and_open_mirror_specular`
3. **Visual end-to-end check**:
   - Capture the Cornell box (`1 Ceiling light`) in `games/showcase` before and after (via a GPU
     capture or `cargo gg run showcase` + `gg capture`) and visually inspect the walls, ceiling, and
     both blocks for banding and leaks.
4. **Full workspace gates**:
   - `cargo gg gates` (all 7 gates: `fmt`, clippy variants, rustdoc `-D warnings`, full workspace
     and GPU tests).

## Steps

1. **Reproducer (red first)**: Add the emissive Cornell box wall-banding GPU regression test in
   `crates/gg-renderer/tests/gpu/bounce_light.rs` and watch it fail on current code, recording the
   baseline wall gradient-ratio / banding metric and diagnostic capture.
2. **Structural (green)**: Extract `front_hemisphere_weight` and `EDGE_FADE_CELLS` in
   `crates/gg-renderer/shaders/bounce.slang` with behavior unchanged (`saturate(dot)^2`, `1.5`),
   verifying shaders compile and existing bounce-light tests pass.
3. **Behavioral — probe weighting & cascade fade (green)**: Switch `front_hemisphere_weight` to
   `smoothstep(0.0, 0.20, dot) + 0.0001` and `EDGE_FADE_CELLS` to `1.0`. Run the full bounce-light
   GPU suite (including `single_sided_slab` and `normal_mapped_wall`) and check the new banding test.
4. **Behavioral — relocation & EMA tail (green)**: Fix same-frame relocation stale-ray writes and
   freeze settled relocation in `probes.slang`, smooth the EMA tail (`max(1 / (age - 5), 0.025)`),
   and bump `QUIET_FRAMES` to `16` in `bounce_light.rs`. Re-run unit + GPU tests (including both
   ray-query and walked-BVH paths).
5. **Behavioral — unlit emission (if approved)**: Update `shading.slang:1694-1696` and run
   `canvas_ui` + `bounce_light` GPU tests.
6. **Verification**: Visually inspect before/after Cornell box captures and run `cargo gg gates`.

## Risks and rollback

- **Thin-wall leak risk**: Loosening the front-hemisphere weight from `saturate(dot)^2` to
  `smoothstep(0.0, 0.20, dot)` keeps `dot <= 0` strictly rejected, so flat walls cannot leak;
  however, corners or very thin curved shells where a probe lies slightly in front of a tangent
  plane (`0 < dot < 0.20`) receive higher weight than before. Mitigated by Chebyshev visibility
  (`chebyshev^3`) and directly verified by `bounce_light_single_sided_slab_neither_blots_nor_leaks`,
  `bounce_light_covered_glossy_floor_and_open_mirror_specular`, and Cornell box color-bleed tests.
- **Reference image / determinism shifts**: Any GPU test that compares bounce-light images against
  committed PNG references (none currently; bounce-light tests use analytic/path-traced assertions)
  and static-stability tests will be re-verified on both ray-query and walked-BVH paths.
- **Static scene settle-to-freeze time**: Raising `QUIET_FRAMES` from `8` to `16` adds 8 frames
  (~50–130 ms) of probe updates after a camera stops before freezing, with no change to
  `bounce_settling()` or GPU test settle counts.
- **Rollback**: Revert the commits; no scene files, assets, or serialized formats change.

## Observable changes

- Flat walls, ceilings, and boxes lit by DDGI bounce light interpolate smoothly without probe-grid
  Mach bands or checkerboard tiles.
- Relocated probes no longer carry mismatched-origin distance moments or jitter offsets once
  settled.
- Emissive lit meshes in scenes with no lights/sky/bounce light render their emission on top of base
  color instead of solid black.
- No new dependencies, public API changes, wire protocol changes, or VRAM increases.
