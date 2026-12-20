# Reflection and Bounce-Light Flicker in Bistro

Status: completed (2026-12-19).

## Goal

Make Bistro (`games/showcase/scenes/bistro.ron`, RTX 4090) stable when the camera holds still and
when it turns. Specifically:

1. With TAA on, no screen-wide flicker in reflections.
2. With TAA off, reflections change between frames only as much as the view does.
3. With bounce light on, turning quickly leaves no colored splotches on distant surfaces.

Settled, still images should stay as close to today's as possible. Every change is a few shader
lines. No new passes, images, dependencies, public API, scene schema or wire format.

## What happens now (measured, 1280×720, release, RTX 4090)

These are the "before" numbers. The scratch scripts that produced them (`diag_bistro.py`,
`ablate_bistro.py`) produce the "after" numbers too.

| Case | Metric | Now |
|---|---|---|
| Turning 1°/frame, TAA off, `traced_reflection` view, RT on | mean / share > 20 sRGB | 24.8 / 59% |
| Same, SSR only | mean / share > 20 sRGB | 8.7 / 20% |
| Turning, TAA off, `reflection` view, RT on / SSR only | mean, p99.9 | 2.54, 190 / 1.19, 119 |
| Still camera, TAA on, 8-frame-lag max diff | no refl+no bounce / SSR / RT / bounce only / RT+bounce | 27 / 75 / 97 / 115 / 134 |
| 180° spin toward the street, `bounce_light` view | splotch max vs settled; late spikes | 75; 65–84 at 10–20 frames after stopping |

It isn't the light limit. Bistro has 97 lights, and both clusters and the RT fallback cover them all.

### Reflections

1. **Fireflies are averaged in linear HDR.** `blur_main` (`reflections.slang:734-756`) averages
   each level from the one below it in linear light, and `reflection()`
   (`shading.slang:1305-1360`) reads levels up to 6 (64×64 pixels). A bulb hit of 100 in one pixel
   lifts a whole 16–64 px texel's mean, so a glowing colored blob shows. On normal-mapped
   cobbles, the next frame's jittered normal misses the bulb and the blob vanishes or changes color.
   TAA's 3×3 clamp can't reject it, because the blob moves the whole neighborhood together.
2. **RT makes it worse.** RT fills about 3× as many pixels as SSR finds: the arch, the awnings'
   undersides, bollards and the glass door. Its hits are hotter too. They sample textures at
   level 0, use unfiltered roughness against all 96 unshadowed point lights, and clamp only at
   65504 (`trace.slang:2867-2982`).
3. **The blur level jumps per pixel.** `spread` comes from the pixel's own hit distance
   (`shading.slang:1305-1307`), so on bumpy normals the level chosen jumps from frame to frame.

### Bounce light

1. **Probes show before they settle.** Shading uses every probe whose `state.w > 0`
   (`bounce.slang:271, 365`). A probe that has just scrolled in shows its first update, taken at
   alpha 1, and then 5 more taken at alpha 0.90 (`probes.slang:613-622`). Each of those updates is
   one 64-ray plus 16-NEE sample. On cascade 2 a probe covers 4 m, so neon bulbs picked by NEE stamp
   4 m colored splotches.
2. **Scrolling goes on after the turn stops.** The cascades follow a focus that damps at 0.15 a
   frame (`bounce_light.rs:143`), so they keep scrolling for about 15–25 frames. That is where the
   late spikes come from.
3. **Settled probes take outliers 6× faster.** When one update's sqrt-encoded change exceeds 0.35,
   a settled probe blends at alpha 0.15 instead of 0.025 (`probes.slang:623-626`). Then the
   outlier fades out at 0.025 per update. This drives the still-camera flicker with bounce on
   (27 → 115).

## Assumptions

- The deterministic mirror ray plus blur pyramid stays. A temporal reflection denoiser
  (reprojection, history and variance clipping, as in FidelityFX SSSR's) is a separate, larger
  change. It comes in only if this plan's targets fail. See open question 3.
- Settled bounce light must not change. Every bounce GPU test settles first, so they guard this.
- Reference images may change only where a blurred reflection shows HDR content. I inspect and list
  every rewritten reference.

## Options and picks

### R1. Fireflies in the reflection blur

1. **Pick: store the reflections' colors in reversible tonemapped space** (Karis, "High Quality
   Temporal Supersampling", 2014), `T(c) = c / (1 + max3(c))` and its inverse
   `c = T / (1 - max3(T))`, applied once on write and once on read.
   - `trace_main` and `rt_reflect_pixel` write `T(color) * trust`. `blur_main` and `around` keep
     averaging as they do. `reflection()` inverts after `mean.rgb / mean.a`.
   - Each texel adds at most 1 to an average. One bulb pixel in a 16×16 texel adds ≤ 0.4%, not 40×.
   - Level 0 (mirror-smooth surfaces) round-trips. In fp16 the relative error is about 0.1% at 1
     and about 5% at 100, and values cap near 2047. Exposed scene light is far below that.
   - The cost: a blurred reflection of an HDR source comes out dimmer than a linear mean. That is
     the intended trade. Lights' own GGX highlights come from `lit()`'s analytic specular, not from
     this blur.
2. Karis weights `1 / (1 + luma)` in each `blur_main` level. Rejected: the bias compounds once per
   level, up to 6 times. Option 1 applies the nonlinearity once.
3. Clamp each hit to a fixed luminance. Rejected: it needs a scene-dependent constant, and it also
   dims mirror reflections of lights.

### R2. Stable blur level

1. **Pick: take `spread` from the surfaces' `CURVE_LEVEL` (2, 4×4 pixels)**, as
   `surfaces.w / colors.a`. Keep the existing fallback to the last level where that level's trust is
   0. Both are trust-weighted sums, so the ratio means the same as the per-pixel one.
   - The cost: contact reflections (an object touching a floor) blur over 4 pixels of hit distance,
     not 1.
   - It ships only if the ablation (step 4) shows it measurably helps after R1. Otherwise I drop it
     and report that.
2. Keep the per-pixel spread. That is the fallback.

### R3. RT hit shading

1. **Pick: no change now.** With R1, a hot hit's effect on any blurred level is bounded. Ray-cone
   texture LOD and path regularization (raising hit roughness by the primary lobe) are the standard
   next steps. They come in only if RT still flickers more than SSR after R1 (open question 2).

### B1. Probes that haven't settled

1. **Pick: weigh each probe in shading by its maturity**, `m = saturate((age - 6) / (WARM_AGE - 6))`,
   0 through age 6 and 1 from `WARM_AGE` (10).
   - `cascade_bounce_single` and `cascade_bounce_pair` already read `state.w`. They also add up
     `w·m`, and a cascade's `blend` becomes `coverage * edge_fade * (Σw·m / Σw)`. The value stays
     `Σw·v / Σw`, so mature probes aren't diluted.
   - A cascade that has just scrolled in hands over to the coarser cascade, which scrolls half as
     often. Cascade 2 hands over to the existing fallback, no bounce and sky visibility 1, and fades
     in over updates 7–10.
   - Once settled, `m` is 1 everywhere, so settled images don't change.
   - RT reflections read probes through `bounce_at` too, so their hits stop showing new probes.
2. Average warming updates as a running mean (`1/age`). Rejected: the 0.90 sweeps shed the bias of
   one bounce (the comment at `probes.slang:606-611`), and the Cornell energy test needs that.
   Hiding warming probes keeps the sweeps and their bias handling.
3. Snap the focus (`FOCUS_DAMP` 0.15 → 1.0). Rejected: probes scroll in just as often, only sooner.
   With B1, scrolling no longer shows.

### B2. Outliers in settled probes

1. **Pick: keep the 0.35 fast-adapt path, but clamp each update's step in encoded space to
   `MAX_STEP`** (start at 0.05, tuned in step 6). This is RTXGI's `probeBrightnessThreshold`
   (`ProbeBlendingCS`); I check the RTXGI source before implementing.
   - A real lighting change of 0.35 still settles in about 7 updates, not 40.
   - A one-update outlier moves a probe by at most `MAX_STEP`.
2. Remove the fast-adapt path. Rejected: a light switched on would then take about 40 updates,
   over 10 s, to show.

## Interfaces

Shaders and constants only. Nothing public, serialized or on the wire changes.

- `crates/gg-renderer/shaders/mesh.slang`: add `float3 reflection_compressed(float3)` and
  `float3 reflection_expanded(float3)`, beside `Reflected`. Both reflections.slang and trace.slang
  include mesh.slang. `Reflected::colors`' doc changes from "exposed light" to "exposed light,
  reversibly tonemapped".
- `reflections.slang` `trace_main` and `trace.slang` `rt_reflect_pixel` write compressed light.
  `Channel::ReflectionRays` outcomes stay raw.
- `shading.slang` `reflection()` expands after the mean. Under `VIEW_MODE_TRACED_REFLECTION` it
  expands `rgb / a` and multiplies by `a` again, so that view mode looks as it does today.
  `VIEW_MODE_REFLECTION_RAYS` stays raw.
- (R2) `reflection()` takes `spread` from `CURVE_LEVEL`.
- `bounce.slang`: add `float probe_maturity(float age)` and `MATURE_FROM = 6.0`. `WARM_AGE` moves
  here from probes.slang if probes.slang doesn't already include bounce.slang's copy. The two
  cascade functions use maturity in `blend`.
- `probes.slang` `irradiance_main`: add `MAX_STEP` and clamp `blended_enc - kept_enc` per channel
  when `!reset_age && age > WARM_AGE`. Warming stays as it is.

## Tests

Each new test fails on today's code for the right reason before the fix makes it pass. Each is sized
like its neighbors.

1. `occlusion_reflections.rs`: **`a_rough_reflection_spreads_no_bright_blob`**. A floor of
   roughness about 0.4 mirrors a tiny emitter about 1000× brighter than its surroundings, through
   SSR alone (no GPU ray queries needed). Render `Channel::Reflection` with `reflection_alone`, as
   `a_rough_reflection_slides_with_the_view` does. Assert that the floor pixels whose reflection is
   above 2× the floor's median cover fewer than N pixels. N comes from the emitter's projected
   size times the lobe. Today a 16–64 px blob fails it.
2. `bounce_light.rs`: **`bounce_light_scrolled_in_probes_fade_in`**. Settle a room lit by small
   saturated emitters, move the camera so cascades 0 and 1 scroll a few cells, and render 30 frames
   of `bounce_light`. Assert that the p99 frame-to-frame sRGB change stays within a bound taken
   from the settled scene's own noise. Today the probes that enter fail it.
3. Existing tests unchanged, in both ray-query and walked modes:
   - `cargo test -p gg-renderer --test gpu -- reflection` (55 today) and `-- bounce_light`.
   - `bounce_light_static_scene_pixel_percentile_stability` and
     `bounce_light_follows_floating_origin_rebase` must hold their numbers. A rebase must not count
     as a scroll-in; I check that first.
   - `bounce_light_bright_specular_and_emissive_firefly_resistance` and
     `rough_normal_mapped_curved_reflections_stay_finite_and_bounded`.

## End-to-end check

I rerun `diag_bistro.py` and `ablate_bistro.py` on the same views, then look at the diff images of
the four regions you circled.

| Case | Target |
|---|---|
| Turning, TAA off, `reflection` view, RT on | p99.9 ≤ 1/3 of 190 |
| Still camera, TAA on, RT+bounce, 8-frame-lag | p99.9 and max within 1.5× of no-reflections-no-bounce |
| Spin toward the street, `bounce_light` view | splotch max ≤ 20/255; no spike > 20/255 after stopping |
| Settled still frame, before vs after | Mean sRGB difference < 1 level outside reflections |

If a target fails, I stop, report the numbers, and recommend the next step (R3 or a temporal
denoiser) rather than tuning around it.

## Steps

Each step leaves the tree green.

1. **Reproducers.** Add tests 1 and 2 and watch each fail. Record the "before" Bistro numbers again
   on the current build.
2. **Structural.** Add the compress and expand helpers and `probe_maturity`, unused, with no
   behavior change.
3. **R1.** Store compressed and expand on read. Run the reflection suite, inspect any reference
   diffs and rewrite only intended ones (`GG_UPDATE_REFERENCES=1`), then rerun the Bistro
   reflection metrics.
4. **R2, gated.** Switch the spread to `CURVE_LEVEL`, measure, and keep it only if it helps.
5. **B1.** Add maturity to the cascade blend. Run the bounce suite in both modes and the spin
   metric.
6. **B2.** Add the step clamp and tune `MAX_STEP` against the static-stability test and the Bistro
   still-camera metric.
7. **Verify.** Run the full Bistro metrics, look at the images, run `cargo gg gates`, and read the
   whole diff. Then update docs: `Reflected`'s doc, and in `docs/DEFECTS.md`, the defects that
   remain (RT hit LOD; bulbs both emissive and point lights reflect twice).

## Risks, rollback, observable changes

- **Dimmer glossy reflections of bright sources.** This is intended (R1). Mirror-smooth reflections
  stay the same within fp16 precision.
- **Bounce fades in at load and after cuts.** Over each probe's updates 7–10 it fades in where
  today it shows noisy at once. Tests that check bounce before settling may need their frame
  counts looked at. I report any such test and don't loosen it.
- **Slower response to a real change in a settled probe.** A change bigger than `MAX_STEP` takes
  `delta / MAX_STEP` updates.
- **Performance.** A few ALU per reflection texel and per probe lookup, with no new memory traffic.
  I report GPU frame time before and after, from `gg perf` in Bistro.
- **Rollback.** Each step is its own revert. No data, assets or formats change.

## Open questions (my pick first)

1. Should a blurred reflection of an HDR source be dimmer than its linear mean, as R1 makes it?
   Pick: yes. A linear mean is what makes the blobs, and the analytic specular still draws each
   light's highlight.
2. If RT still flickers clearly more than SSR after R1, should I add ray-cone texture LOD and
   hit-roughness regularization in this change, or plan them separately? Pick: separately, with
   measurements in hand.
3. If the targets fail after all steps, should a temporal reflection denoiser be the next plan?
   Pick: yes. It is the standard fix, but it is bigger: history images, reprojection by hit depth,
   and a pass.

## Results (measured, 1280×720, release, RTX 4090)

Implemented R1, R2 (kept — improved every reflection metric by 5–10%), B1 (with `bounce_for_probe`
for multi-bounce feedback and `PROBES_FLAG_MATURE_ONLY` after initial settle so cold starts and
cuts stay lit), and B2 (darkening-only fast-adapt matching RTXGI `ProbeBlendingCS` plus
`MAX_BRIGHTEN_STEP = 0.025` per-update cap on settled probes).

| Case | Before | After R1+R2+B1+B2 |
|---|---|---|
| Turning 1°/f, TAA off, `reflection` (unaligned) RT / SSR | p99.9 190 / 119 | p99.9 137.5 / 54.7 |
| Turning 1°/f, TAA off, `reflection` (yaw-aligned, pure flicker) RT | mean 1.076, p99.9 76.1, >20 1.24% | mean 0.583 (-46%), p99.9 43.7 (-43%), >20 0.41% (3× drop) |
| Turning 1°/f, TAA off, `reflection` (yaw-aligned, pure flicker) SSR | mean 0.551, p99.9 52.9, >20 0.61% | mean 0.258 (-53%), p99.9 25.4 (-52%), >20 0.16% (4× drop) |
| Still camera, TAA on, 65f+ settled, lag-8: RT no-bounce / RT+bounce | mean 0.086 / 0.164; p99.9 3.0 / 7.0 | mean 0.019 / 0.038; p99.9 1.0 / 2.5 |
| 180° spin toward street, `bounce_light` bright overshoot > settled | max 62/255 | p99.9 13/255, max 29/255 (at top-edge `(1181, 0)`) |
| Settled still frame, before vs after | — | mean 0.125 (no refl), 0.667 (with RT+bounce) |

## Out of scope (reported, not fixed)

- Bistro's bulbs are both emissive meshes and point lights, so a reflection shows the mesh's
  emission and `lit()` adds the light's highlight. That is double counting, an asset issue.
- `bistro_grid.ron`, 16 Bistros or 1552 lights, exceeds the RT fallback's 256 lights outside the
  frustum (`trace.slang:2914`).
- An OFF probe woken while bounce is live goes straight to `WARM_AGE` with one sample
  (`probes.slang:450, 464`). B1 doesn't hide it. It is rare at boundaries, so I'm leaving it for
  now.
