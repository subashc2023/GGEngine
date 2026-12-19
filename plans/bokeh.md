# Bokeh: item 5's fourth part

Status: done (2026-12-18). Built on `1364080` alongside Wave 4's temporal CoC resolve (`coc_resolve_main`, with near-over-far sign-cancellation guard), conservative `GatherAlpha` silhouette circles, tapered `gather_radius`, height-scaled gather, bilateral prefilter, and Lab's 9 bokeh bulbs and focus plaque.

## Goal

Bright points out of focus spread into even, round discs with crisp edges, at every circle size
and display size, as shipped games' depth of field shows them. The audit lists bokeh among the
engine look features left ([showcase-aaa.md](showcase-aaa.md)'s item 5).

## What the engine does now

Read in the source at 94861f08.

- **Settings.** `Environment::depth_of_field: Option<DepthOfField>`, reflected through
  [lens.rs](../crates/gg-world/src/lens.rs): `focus_distance`, `f_number` and `tilt_shift`. A thin
  lens on a 24 mm sensor, focal length from the field of view. The player's "Depth of field"
  setting and the tool API's `Pass::DepthOfField` turn it off. No aperture shape.
- **Passes** ([depth_of_field.rs](../crates/gg-renderer/src/depth_of_field.rs),
  [depth_of_field.slang](../crates/gg-renderer/shaders/depth_of_field.slang)), Jimenez 2014's
  layout without its prefilter and postfilter:
  - `downsample`: 2×2 pixels to a half-size texel, their mean and the nearest's circle.
  - `tiles` and `dilate`: each 8×8-texel tile's largest near circle, spread to the tiles it reaches.
  - `gather`: rings of 8k taps, at most 5 rings (121 taps), 1.25 texels apart until the cap. Taps
    are point loads at rounded offsets. Near, far and behind sums; far circles capped at the
    gatherer's own.
  - `composite`, at full size: toward the far field from 1 to 2 px of circle, the near field over
    it by coverage.
- **Order** ([plan.rs](../crates/gg-renderer/src/frame/plan.rs) `plan_post`): after TAA's resolve,
  the reflections' keep and the meter, before motion blur, bloom, the lens and the tonemap. It runs
  at `post_size`, the view's size under TAA. Fog and what blends are already in the colors. What
  blends writes no depth, so it blurs as what's opaque behind it does (PLAN's deferred row).
- **Largest circle:** 2% of the view's height (`LARGEST`): 18 px at 900 rows, 43 px at 2,160.
- **Cost:** not measured alone. Lab's slowest views run 1,665 to 2,092 fps in release at 1600×900
  on the RTX 4090 (the audit), so the whole frame is under 0.6 ms there.
- **Scenes** (grep of `depth_of_field: Some`; fps, rts and tps have none):

  | Scene | Settings | Circles at 900 rows |
  |---|---|---|
  | Lab, Depth of field view | 7 m, f/1.4, 20° | Up to 8.9 px past the focus; the ball at 3.5 m 8.9 px before it |
  | Welcome | 27 m, f/0.9, 33° | 1.3 px at infinity; the ground at 2.7 m 11 px before: nearly all near field |
  | Interface, its one Environment | As Welcome | As Welcome |
  | Diorama | Tilt-shift: center 0.55, band 0.3, blur 0.012 | Up to 8.6 px at the top row |

- **Lab's "In focus at 7 m" words are blurred.** They are world `Text`, which tests depth without
  writing it. Since item 1 took their board away, the depth behind them is the sky's, so they take
  the farthest circle, 8.9 px. Read from the source, not seen in a capture.
- **Tests:** `depth_of_field_blurs_what_is_off_its_focus`, `tilt_shift_blurs_the_rows_past_its_band`
  and `depth_of_field_blurs_alike_under_antialiasing_upscaling` in
  [gpu.rs](../crates/gg-renderer/tests/gpu.rs), all at 360 rows or fewer (circles up to 3.6
  texels). Unit tests of `Circle`. gg-engine's [frames.rs](../crates/gg-engine/tests/frames.rs)
  holds a depth of field in its steady frames.

### What it draws

The near field is right: in the `depth_of_field` reference, the red square's edge ramps over 13 px,
twice its 6.3 px circle, and spreads over the square in focus.

Highlights spread into discs that keep their light, but unevenly. A CPU model of `gather_main`'s far
field (a scratch script, not kept) spread one bright texel over texels of one circle:

| Circle, texels | 2 | 4.5 | 6 | 9 | 10.8 | 21.6 |
|---|---|---|---|---|---|---|
| Now: spread, empty | 0.22, 0% | 0.35, 0% | 0.82, 35% | 1.20, 59% | 1.62, 72% | 3.73, 93% |
| The pick: spread, empty | 0.08, 0% | 0.05, 0% | 0.05, 0% | 0.06, 0% | 0.11, 0% | kept under 12 texels |

Spread is the standard deviation over the mean inside the disc; empty is the share of the inside
under 5% of the mean.

- Up to 5 texels the disc is filled but mottled: rounded offsets hit some texels twice and some not
  at all.
- Past the five rings' reach (6.25 texels) the disc breaks into a maze of rings, then into dots.
  Lab's far field sits at 4.5 texels at 900 rows. At 2,160 rows every circle doubles in texels, and
  the cap reaches 21.6.

### Against shipped games

| Trait | Now | Shipped games |
|---|---|---|
| Shape | Round | Round (Call of Duty: Advanced Warfare); blades in cinematic cameras (Unreal) |
| Highlights | Discs, mottled; rings and dots past 6 texels | Filled discs with crisp edges; Unreal also scatters its brightest pixels as sprites |
| Near field over focus | Spreads by the tiles' dilation | The same |
| Sharp against blurred | Far circles capped by the gatherer's own. Under TAA, in-focus edges shimmer ([DEFECTS.md](../docs/DEFECTS.md)) | The same; Unreal adds a full-size pass for slight blur |
| Largest circle | 2% of the height | Unreal: 2.5% of the width, about 4.4% of the height at 16:9 |
| Cost by size | Gather texels ×4 from 1,080 to 2,160 rows | Half size, fixed taps |

So the gap is the highlights' fill, and the cost at 4K that PLAN defers ("faster gathers for 4K").

## Open questions (my pick first; the build takes the pick)

1. **Round only, no aperture setting.** Wide-open lenses, as Lab's f/1.4 and Welcome's f/0.9, show
   round bokeh; polygons show stopped down. A `blades` field would be reflected runtime text, and
   Welcome's Environment would re-record the crossing's hashes. Nobody asked; PLAN's deferred
   "bokeh shapes" stays. The design keeps the door open: a polygon replaces each tap's distance
   by its distance in the polygon. The other choice: `blades: u32` and a rotation.
2. **The largest circle stays 2% of the height.** No scene reaches it at 900 rows except Welcome's
   nearest ground. 4% would need texels of 3 px at 900 rows, and soften every transition. The other
   choice: 4%, as Unreal's 2.5% of the width.
3. **A texel spans 2 px up to 1,200 rows, 3 up to 1,800, 4 up to 2,400.** The largest circle then
   spans at most 12 texels, which the pick fills, and the gather costs at 4K what it costs at
   1080p. Circles under half a texel stay sharp: under 2 px at 4K, under 1 px at 1080p. AO already
   halves past 1920×1080. The other choice: always half size, from mips (option C).
4. **Lab shows bokeh.** Nine small lamps 25 to 40 m behind the focus, from a new `bulb.gltf` (an
   emissive sphere, strength set by eye from 60). An opaque board goes back behind the focus words,
   so they show in focus. The other choice: leave Lab; bokeh then shows only where a game has small
   bright points.
5. **No highlight boost.** Discs keep each point's light, as a lens does. Emissive light is added
   unexposed, so lamps can be as bright as a look needs. The other choice: weigh bright texels up.
6. **The TAA shimmer stays a DEFECTS row**, and depth of field stays after the resolve (option F
   says why). The other choice: move it before the resolve.

## Options

| Option | How | Trade-offs | Pick |
|---|---|---|---|
| A. Fill the gather | Bilinear taps at exact offsets; past the rings' reach, Jimenez's bilateral prefilter at half the ring step; a texel's size by the view's height | Same taps; one small pass. Spread under 0.12 up to 12 texels. Above 1,200 rows, transitions coarsen with the texel | Yes |
| B. Jimenez as published | 49 taps, a 9-tap prefilter always, a 3×3 median after | Modelled, 49 taps leave spread 0.35 at 9 texels. The median takes 36% of a 2-texel disc's light and 59% at 21.6. Take the prefilter, not the median | No |
| C. Taps from a pyramid (Unreal's mips) | Half size; each tap reads the mip of its ring step | Even at 21.6 texels (modelled spread 0.08) and keeps half-size transitions at 4K. But 4× the gather texels at 4K, and a pyramid per field, premultiplied, so sharp objects don't halo into the blur | No; the upgrade path for transitions at 4K |
| D. Sprites for highlights (Unreal's scatter) | Find the brightest texels, draw a quad of the aperture each, take them out of the gather | Crisp shapes. Cost grows with content and needs a cap; indirect draws, append buffers, occlusion against near and in-focus; a second path | No; the upgrade path for crisp polygons |
| E. Separable blurs (Frostbite's hexagons, Garcia 2017's circles) | 1D passes along 2 or 3 axes | Cheap at any radius, one shape. A separable pass can't weigh each tap by its own circle, which Jimenez found too; it would replace the near and far fields | No |
| F. Before the resolve, turned each frame | TAA integrates the gather's turns | Fixes the shimmer. But the reflections' keep and the meter would read blurred colors, TAA's clamp can't hold sparse bright dots, and SMAA and no antialiasing need a still pattern anyway | No |

## Design

1. **Bilinear taps.** The gather samples each tap at its exact offset, `LINEAR_CLAMP`, instead of
   loading the texel its offset rounds to. A tap's distance is its offset's length, as now. The
   center is still loaded. Ring counts don't change, so small circles cost as now.
2. **Prefilter, past the rings' reach.** A new pass between the downsample and the tiles. Where a
   texel's own gather radius, `|c| + 1`, passes 5 rings × 1.25 texels, it becomes the mean of 9
   bilinear taps: itself and 8 round it at half its ring step. A tap counts where it's of the same
   field (near or not) and both circles reach it: `saturate(min(|c_tap|, |c|) − ρ + 1)`. Elsewhere
   the pass copies. The circle stays the texel's own. The gather reads the prefiltered image.
3. **A texel by the view's height.** `scale = max(2, ceil(LARGEST × height / 12))` pixels each way.
   The downsample means `scale × scale` pixels and keeps the nearest circle, in texels. The
   composite's thresholds scale: toward the far field from `scale / 2` to `scale` pixels of circle,
   near by `nearness(c / scale)`. At scale 2 both are today's.
4. **Images and passes.** `depth of field halved` becomes `depth of field reduced`. New:
   `depth of field prefiltered` (rgba16f, the reduced size) and the pass `depth of field prefilter`.
   Every image and pipeline is named, every pass labelled, as the others are.

It holds in every view the pass runs in now: lens and tilt-shift (all its circles are far field),
TAA, SMAA or none, any render scale (`post_size`'s height picks the scale), the editor's view and
tools' viewports. A kept view keeps it, because `DepthOfField` doesn't change.

- **TAA:** unchanged order, and a still pattern, so a still input draws the same frames. The
  shimmer row stands.
- **Edges:** a bilinear tap at a silhouette mixes the colors and circles of the texels it spans,
  as the downsample already mixes 2×2 pixels. The prefilter keeps fields apart. The new test's halo
  check and the existing occlusion assertions bound the mixing.
- **Limits:** a bright point before the focus, alone over what's in focus, has no texel of its own
  field to share. So past 5 texels it still breaks into dots. Particles and other blended draws
  take the circle of what's opaque behind them, so they're never alone in their field. A DEFECTS
  row.
- **No allocation:** plans are arrays (`[PassId; 6]`); frames.rs covers the new pass. Recording
  stays under 10 µs, so no zone, as now. No new failure path, so no new diagnostic.

### Cost

Taps at most, where the dilated radius needs all 5 rings (121 a texel):

| Size | Scale | Gather texels, now → after | Taps at most, now → after |
|---|---|---|---|
| 1600×900 | 2 | 360,000 → 360,000 | 43.6 M → 43.6 M, and the prefilter's 3.2 M |
| 2560×1440 | 3 | 921,600 → 409,920 | 111.5 M → 49.6 M |
| 3840×2160 | 4 | 2,073,600 → 518,400 | 250.9 M → 62.7 M |
| A Mac's 3024×1890 | 4 | 1,428,840 → 357,588 | 172.9 M → 43.3 M |

- **RTX 4090:** its 512 texture units filter about 1.3 T texels a second, so 43.6 M taps take at
  least 0.034 ms; 2 to 4 times that in practice. The prefilter adds ~0.01 ms, one rgba16f image
  2.9 MB at 1600×900, aliased by the graph.
- **Bilinear taps** cost what loads cost where 64-bit texels filter at full rate. Where they filter
  at half rate (some AMD and Apple GPUs), the gather doubles at the same scale.
- **Apple M-series:** at its default size, the gather drops to a quarter of its taps, so even at
  half-rate filtering it's about half of now. Not measured.

Budget, RTX 4090, release, Lab's Depth of field view, against 94861f08: **at most +0.03 ms at
1600×900, and less than now at 3840×2160.**

## Interfaces

No public change. `DepthOfField` and `TiltShift` keep their fields, so scenes keep their files.
Their looks change as the design says: smoother discs everywhere, coarser transitions above 1,200
rows.

gg-renderer, `depth_of_field.rs`:

```rust
/// The most texels the largest circle spans. Five rings of bilinear taps, prefiltered past their
/// reach, fill a disc this wide evenly.
const MOST_TEXELS: f32 = 12.0;

/// Pixels a texel of the gather spans each way, for a view `height` pixels high: 2 up to 1,200
/// rows, 3 up to 1,800, 4 up to 2,400.
///
/// So the largest circle, [`LARGEST`] of the height, spans at most [`MOST_TEXELS`], and the gather
/// costs about what it costs at 1,200 rows at any size.
fn scale(height: u32) -> u32;

impl Circle {
    /// Tiles a dilation reaches each way: the largest circle's span in texels of `scale` pixels.
    fn reach(&self, scale: u32) -> u32;
}
```

- `Plan` gains `scale: u32` and `prefiltered: ImageId`; `halved` and `halved_size` become `reduced`
  and `reduced_size`; `passes` becomes `[PassId; 6]`. `DepthOfFieldPass::plan` and `record` keep
  their signatures, so `frame/plan.rs` and `record.rs` don't change.
- `DepthOfFieldPush` and the shader's `Push` gain `scale: u32` and `prefiltered: u32`, to 96 of the
  128 push bytes; `halved` becomes `reduced`.
- `depth_of_field.slang`: `prefilter_main` (8×8 groups, a texel a thread) and a `ring_count(radius)`
  that it and `gather_main` share. build.rs lists `prefilter_main` among its entries.

## Tests and the end-to-end check

| Test | What it checks | Fails when |
|---|---|---|
| GPU: `depth_of_field_spreads_bright_points_into_even_discs`, new | See below | Steps 2 or 3 are reverted |
| Unit: `a_texel_spans_more_pixels_in_taller_views`, new | `scale` of 900, 1,200, 1,201, 1,440, 2,160 and 4,320 rows: 2, 2, 3, 3, 4, 8; `reach` in texels | The rule changes |
| GPU: the three depth of field tests | Their assertions as they stand; `depth_of_field` and `tilt_shift` references rewritten in step 2 and looked at | Focus, near spread or occlusion regress |
| gg-engine `frames` | Steady frames with a depth of field don't allocate | The new pass allocates per frame |
| `every_scene_loads_and_saves_as_it_is` | lab.ron round-trips after step 4 | A hand edit isn't canonical |

The new GPU test renders two views, 320×1080 and 160×2160, so the scale is 2 and 4. Their largest
circles are 21.6 and 43.2 px, 10.8 texels each.

- A 20° perspective focused at 2 m through f/1.4. Past 4.6 m every circle passes the cap, so a black
  plane at 50 m and bright squares at 49.9 m all take the largest circle exactly.
- Three squares about 2×2 px at 1,080 rows (4×4 at 2,160), flat color 40, down the middle column,
  4 circles apart. Discs then average about 0.11, below Tonemapper::None's clip. A 2×2 px square
  and a white square sit at the focus.
- Read in linear light. Each disc:
  - holds the square's light within 6%;
  - inside 0.8 of its circle, spreads under 0.15, no pixel under half the mean;
  - past its circle + 4 px, holds under 3% of its light;
  - has its half-maximum within 2 px of its circle.
- The square at the focus stays within its pixels ±1. Past 3 texels and 2 px outside the white
  square (8 px at 1,080 rows, 14 at 2,160), no channel passes the black by more than 2 levels: no
  halo.
- With `list_images`, `depth of field prefiltered` is 160×540 and 40×540: the scale.
- `compare("bokeh", ...)` holds the 320×1080 frame.

It fails with step 2 reverted: the model gives spread 1.6 and 72% empty at 10.8 texels. With step 3
reverted, the 2,160-row view's circle is 21.6 texels: spread 0.35, and the image size is wrong.

**End to end:**

- Captures before (built from 94861f08) and after, release, headless, at 1600×900 and 3840×2160:
  Lab's Depth of field view, Welcome, both Interface views and Diorama. Started stopped and stepped
  to a fixed tick, because Welcome's camera drifts. A gg-looker judges discs (filled, round, crisp,
  no rings or dots), halos round what's in focus, the near blur's reach and Diorama's band.
- 16 captures of Lab's paused Depth of field view, each pixel's range, before and after: blurred
  regions range no more than before.
- Timing as the Cost section says: 3 alternating pairs of the run's mean GPU time, and Tracy's
  depth of field pass times.
- The AMD iGPU's compile-only ISA dump of the changed shader under both slangcs. No run there
  without asking.
- The GPU tests on llvmpipe in gg-ci's Debian image before pushing.

## Steps

Each step is one commit and leaves the gates green.

1. **The texel's size as a parameter** (structural). `scale` in `Plan`, the push and every pass,
   always 2; `halved` renamed `reduced`. Check: the GPU tests pass with their references unchanged.
2. **Bilinear taps and the prefilter** (behavioral). The new GPU test's 320×1080 view; the
   `depth_of_field` and `tilt_shift` references rewritten with `GG_UPDATE_REFERENCES=1` and looked
   at; `bokeh.png` added.
3. **The scale by height** (behavioral). `scale(height)`, its unit test, the new test's 160×2160
   view. Timing at both sizes.
4. **Lab** (scene). `models/bulb.gltf` and its ID file; nine lamps behind the focus; the board
   behind the focus words; showcase main.rs's line for the view. Captures, the gg-looker.
5. **Docs.** ARCHITECTURE.md's passes table row (the scale, the prefilter pass) and a bullet under
   Antialiasing and post-processing on the fill and the scale. PLAN.md's deferred row drops "faster
   gathers for 4K" and gains "a full-size pass for circles under a texel past 1,200 rows". A DEFECTS
   row for lone near points. showcase-aaa.md's item 5, and this plan's status.

## Files the build touches

| Step | Files |
|---|---|
| 1 | `crates/gg-renderer/src/depth_of_field.rs`, `shaders/depth_of_field.slang` |
| 2 | Those, `crates/gg-renderer/build.rs` (`prefilter_main`), `tests/gpu.rs` (the test, its line in `main`), `tests/references/{depth_of_field,tilt_shift,bokeh}.png` |
| 3 | `depth_of_field.rs`, `tests/gpu.rs` |
| 4 | `games/showcase/models/bulb.gltf` and `.meta`, `games/showcase/scenes/lab.ron`, `games/showcase/src/main.rs` |
| 5 | `ARCHITECTURE.md`, `docs/PLAN.md`, `docs/DEFECTS.md`, `plans/showcase-aaa.md`, `plans/bokeh.md` |

**Overlap with the other plans built beside it:** `build.rs`'s entry lists, `gpu.rs`'s `main`,
ARCHITECTURE.md's passes table, PLAN.md and showcase-aaa.md's item 5. Small hunks; merge by
`git apply --3way`. lab.ron isn't in the crossing's recording, so no hashes move.

## Risks, rollback and what changes

- **Halos from bilinear taps** at silhouettes. The new test's halo check and the existing occlusion
  assertions catch them. Fallback: load the circle at the rounded offset and sample only the color.
- **Coarser transitions above 1,200 rows.** At 4K, circles of 2 to 4 px blur from 4-pixel texels.
  Upgrade path: option C, or a full-size pass for slight blur as Unreal has.
- **Half-rate filtering** of 64-bit texels on some GPUs, as the Cost section says. The Mac run is
  yours.
- **lavapipe rounding:** tolerances set on the RTX 4090, then checked on llvmpipe.
- **Rollback:** revert in reverse. No scene, setting or data format changes; references revert with
  their commits.
- **Observable changes:**
  - Every depth of field draws differently: discs fill; above 1,200 rows, texels are coarser.
  - `depth of field halved` is renamed `depth of field reduced` in `--view-mode`;
    `depth of field prefiltered` and the pass `depth of field prefilter` are new.
  - Two reference images rewritten, one added.
  - GPU time, as budgeted: up at 1600×900, down at 4K.
  - Lab's Depth of field view gains lamps and a board.
- **Deferred:** aperture blades, sprites for highlights, a larger cap, the shimmer under TAA, lone
  near points, a full-size pass for slight blur.

## Not verified while planning

- What the scenes show now: no capture was taken, so the blurred focus words and the disc pattern
  come from the source and the model.
- The model: a CPU copy of the far-field gather and a 9-tap prefilter, without the composite's
  upsample, on one circle. The near field, mixed circles and GLSL's rounding weren't modelled.
- Every cost number: estimates from tap counts and peak texture rates. Steps 2 and 3 measure.
- Whether the RTX 4090, Apple or lavapipe filter rgba16f at full rate.
- How 1,440 rows look at scale 3, and how bright the lamps need to be.
- That Interface's second view takes the scene's one Environment.
- Unreal's defaults (its cap, its full-size pass): from memory and a community wiki of its console
  variables, not its source. Jimenez's passes: from notes on his talk, not the slides.
- The gates' baseline at 94861f08; the build runs the fast checks first.
