# Fog flicker: a still view's shafts hold still

Status: done (2026-12-18). Built on `1364080` with 8 px froxels (`MOST_FROXELS = 240`), middle-froxel reprojection, antithetic pairs, and 8-frame jitter cycle; both Sponza Height fog and Volumetrics hold within 1 level with and without TAA.

## Goal

The fog's volume holds still in a still view, with no new lag when the view or the lights move.
[DEFECTS.md](../docs/DEFECTS.md)'s row says it flickers by 2 to 5 levels where a shaft's edge, or
the edge of the fog's cover, runs along the view. `volumetric_fog_settles_in_a_still_view` bounds
its sky case at 5 levels: after the fix both its cases hold within 3 or less, over a whole cycle.

## What the engine does now

- **Each frame's light** (`light_main` in
  [fog_volume.slang](../crates/gg-renderer/shaders/fog_volume.slang)):
  - A froxel's point is at `place` in it. That is Halton's bases 2, 3 and 5 at the frame's index,
    `lit % 16 + 1` ([fog.rs](../crates/gg-renderer/src/fog.rs)'s `JITTERS`), turned by the
    froxel's own hash (Cranley and Patterson's rotation). The sky's ways turn by base 7 and the
    hash.
  - At that point: the density, the sun's light times `shadowed`, the sky's light times
    `sky_seen`, and the lamps'.
  - It keeps a tenth of that (`BLEND`), blended into the history read trilinearly where that same
    jittered point was the frame before.
  - A frame without history samples the froxels' middles and looks 16 fixed ways.
- **The edge's terms are nearly all or nothing.** `shadowed` filters the nearest cascade by
  Castaño's kernel, about 5 shadow texels wide: far narrower than a froxel. `sky_seen` reads the
  cover texel by texel, and a point under it takes no sky.
- **TAA** ([taa.slang](../crates/gg-renderer/shaders/taa.slang)) doesn't clip a still pixel whose
  8 offsets each draw it as a cycle before, within 2 half-float steps (`SAME`). Its luminance
  settles on their mean. AO cycles its noise through 8 frames for this
  ([ao.rs](../crates/gg-renderer/src/ao.rs)'s `PHASES`). The fog cycles through 16, so fogged
  pixels never match. TAA clips them to their 3×3 pixels, which move with the fog's smooth ripple,
  and so passes the ripple on.
- **The settle test** draws 96×64 pixels without antialiasing, so 6×4×64 froxels, each 0.25
  radians across. It compares frames 32 and 33 only. The sun's case reads 3 levels there and 5 over
  frames 20 to 33. The sky's reads 4 and 5 (20 without history).
- **Scenes:** two take the volume. Sponza's Height fog view reaches 64 (density 0.3, falloff 0.9),
  volumetrics.ron 48 (0.14, 0.05). Fog through the closed form only: Sponza's other fog view,
  Welcome, Interface, World, the fps demo.

### Why it flickers

Three causes, found in the code. Their sizes come from the CPU model below, not the GPU.

1. **The history is read at the jittered point, not at the froxel's middle.** In a still view the
   read lands at `(froxel + place) / size`, up to half a froxel off the froxel's own texel each
   way. Each frame mixes in up to 8 neighbors' histories, by weights that change every frame.
   - At an edge, neighbors differ by the shaft's whole light, so the read moves a froxel's light.
   - The mixing compounds into a blur. A sample is 9 frames old on average, and each read adds a
     variance of E[|δ|(1 − |δ|)] = 1/6 froxel² a way. So a still volume is blurred by σ ≈ 1.2
     froxels each way, about 20 pixels. That fits volumetric-fog.md's shaft, "a flat wedge, without
     the arches' shadows in it".
   - Flax's volumetric fog, a port of Unreal's, lights the jittered point and reprojects the cell's
     middle (`GetCellPositionWS(gridCoordinate, 0.5f)`).
2. **At an edge each frame's sample is nearly 0 or 1, and the history keeps 0.9.** So a froxel's
   light ripples by 0.1 × (sample − mean) a frame, in a cycle of 16 frames. The density ripples
   too where it thins steeply, as at Sponza's falloff of 0.9.
3. **The cycle of 16 keeps TAA from taking fogged pixels as still**, as above.

### The model

A scratch Python model of the settle test's sun case in two dimensions, not kept. It has the slot
along the view, the test's froxels, slices, density and wall, and Halton's jitter with each
froxel's rotation. It reads today's code at 1.8 levels over frames 32 and 33, where the GPU reads
3, so only its ratios count. The most over 6 rotation seeds, scaled so no history reads 20 levels:

| Variant | Frames 32–33 | Frames 120–199 | Settled image off the froxels' exact means |
|---|---|---|---|
| Today | 1.8 | 2.7 | 26 |
| History at the middles | 1.1 | 1.4 | 1.2 |
| Middles, and pairs | 0.7 | 0.9 | 0.3 |
| Middles, pairs, a cycle of 8 | 0.6 | 0.8 | 0.7 |
| Middles, a sixteenth kept | 0.7 | 0.9 | – |
| Middles, a thirty-second kept | 0.4 | 0.4 | – |

A pair reads the edge's terms at the point and at its mirror through the froxel's middle. The last
column measures the blur: 26 levels today.

## Open questions (my pick first; the build takes the pick)

1. **TAA's cycle:** the volume cycles through 8 places, as TAA's offsets, so TAA's still pixels take
   fogged pixels and average what flicker is left. It costs still error at edges: 0.3 to 0.7
   levels in the model, and 48 ways a cycle for the sky, not 96. The other choice keeps 16, and
   TAA keeps passing the ripple on. **Pick: 8**, kept only if step 4's live check shows TAA
   settling fogged pixels.
2. **The settle test's bounds:** check a whole cycle, frames 32 to 40, not one pair. Each case's
   bound is the most measured there plus a level, at most 3; the model predicts 2. The other choice
   keeps one pair and sets 3. **Pick: a whole cycle.**
3. **Sharper shafts:** the middles take away a blur of about 1.2 froxels, so a still view's shafts
   narrow, and arches' shadows may show in them. **Pick: take the look**, judged by a gg-looker. If
   it finds froxel steps on slanted edges, a tent across froxels in the sums pass (option H) comes
   back to you. The other choice adds that tent now.
4. **A weight that falls while still** (option A): not built. **Pick: revisit only if** views
   without TAA still flicker by more than a level after step 4. The other choice builds it now.

## Options

| Option | How | The flicker | Lag added | Cost | Pick |
|---|---|---|---|---|---|
| A. A weight that falls while still | Keep 1/n of each frame, down to 1/32, while the view, fog, lights, sky and casters hold still; a tenth on any change | 0.3 of B's in the model | None where it sees the change; a change it misses trails 32 frames, not 10 | CPU compares | No |
| B. History at the middles | Reproject the froxel's middle, not its point | 0.55 of today's; the blur goes | None | None | Yes |
| C. Pairs | The shadow, the sky's share and the density also at the point mirrored through the middle | 0.6 of B's | None | A shadow lookup and a cover load a froxel | Yes |
| D. TAA's cycle | 8 places, as TAA's 8 offsets | TAA's still pixels average what's left | None | Still error 0.3 → 0.7 levels | Yes |
| E. Blue-noise jitter | Spatiotemporal blue noise in place of Halton | Little | None | A noise texture | No |
| F. Filtering at the froxel's size | A prefiltered shadow map for fog (Frostbite's), a filtered cover | Most, at the source | None | New maps and passes | No |
| G. Clamping the history | To the 3×3×3 froxels' samples, so less can be kept | Allows a lower weight | Edge froxels lag | A pass and an image | No |
| H. A spatial filter | A tent across neighbors in the sums pass (HDRP's Gaussian) | Averages neighbors' ripples | None | 9 loads a slice | Fallback |
| I. More samples at edges | Find edge froxels, sample them more | As C, there | None | A neighborhood pass | No |

- **A** needs every input that lights a froxel to hold still. Casters' changes are known only in
  frames whose light casts shadows (`casters_moved` in
  [casters.rs](../crates/gg-renderer/src/mesh/casters.rs)). So the settle test's sky case, which no
  light shadows, can't use it, and an idle animation in the cover's square keeps it off. What it
  misses trails 3 times as long as now.
- **E:** the ripple is 0.1 × |sample − mean| in any order. Halton with each froxel's rotation
  already spreads the samples: the model's cycles of 8 and 16 differ by a tenth.
- **F:** `shadowed` already filters 5 texels. A froxel spans many more, so filtering at its size
  needs a prefiltered map, a new system. C is its cheap form.
- **G:** frames whose samples all miss a shaft thinner than the neighborhood clamp its light away.
  TAA's clip does the same to what's thinner than a pixel (taa.slang's still-view note).
- **H** blurs shafts the audit already finds too soft. It stays the fallback for froxel steps.
- **I:** finding edges costs the neighborhood pass that G needs. C pairs every froxel for less.

## Design

### The history at the middles

- In a frame with history, `light_main` reprojects the froxel's middle, `place` 0.5, into the
  frame before. It reads the history there. The point it lights stays jittered.
- In a still view the read lands on the froxel's own texel, so no neighbor mixes in.
- In a moving view the read finds where the froxel's mean was, as Flax and Unreal do.

### Pairs

- A frame with history lights two points: p at `place` and q at `1 − place`.
- Three terms take both points' mean: the sun's `shadowed`, `sky_seen` and the density.
  - `sky_seen` looks 3 ways from each point. q's ways are turned half a way further, and its
    distances move by `1 − along`. Together they look today's 6 ways, so the march costs as now.
- The phase, the sky's irradiance and the lamps stay at p. They change little across a froxel, and
  the lamps' cluster walk is the costly part.
- A straight edge through a froxel's middle reads a half every frame. For a lit share e ≤ 1/2, a
  pair's variance is e(1/2 − e), against e(1 − e) for one point: none at a half, a third at a
  quarter. Density's linear change across a froxel cancels likewise.
- In the model, pairs cut the flicker as much as keeping a sixteenth would, without its lag.
- A frame without history lights the middle alone with 16 fixed ways, as now.

### TAA's cycle

- `JITTERS` becomes 8. A settled still view's fog then repeats every 8 frames, so TAA's still
  pixels take fogged pixels. Their luminance settles on the offsets' mean at 0.04 a frame, their
  color at 0.01.
- The fog settles to within TAA's `SAME` in about 60 frames (0.9^60 ≈ 0.2%). TAA's match then takes
  two cycles, and its luminance about 25 frames more. So a still view's shafts calm within about
  100 frames.
- Rounding in half floats can leave the repeat a step or two off, which `SAME` allows.

### What stays

- The weight stays a tenth: a moving caster's shaft trails about 10 frames, as now.
- No image, pass, push field, frame data, failure path or diagnostic is added. Steady frames
  allocate nothing new, and the passes keep their names, labels and zones.

### Cost

| | 1600×900 | 3840×2160 |
|---|---|---|
| Froxels | 365,000 | 2.1 million |
| Comparison samples more a frame: a `shadowed` a froxel, 9 each | 3.3 million | 19 million |
| Cover loads more: q's own texel | 0.4 million | 2.1 million |
| The march's taps | as now: 6 ways of 8 | as now |
| Memory | none more | none more |

- Each froxel also builds two points more (a 4×4 product, a normalize, an `exp2`) and an `exp`.
- **Estimate:** 0.01 ms more at 1600×900 and 0.05 ms at 3840×2160 on the RTX 4090, from the shadow's
  share of the light pass. Unmeasured.
- **Budget:** 0.02 ms and 0.1 ms more than step 2's build, on Sponza's Height fog view. Over it,
  stop and report.
- B and D cost nothing.

## Interfaces

No public type, field, setting, scene field, reflected doc or shader-contract change.
`VolumeFrame`, `VolumePush` and `FogData` stay as they are.

fog_volume.slang, beside `light_main`:

```slang
// The point at `place`, 0 to 1 each way, in `froxel`, and in `way` the unit way to it from the
// eye.
float3 froxel_point(VolumeFrame volume, Fog fog, float3 eye, uint3 froxel, float3 place,
                    out float3 way);

// The fog's density at `point`, as fog.slang's height fog has it, before its start.
float fog_density(Fog fog, float3 point);
```

`light_main`, in a frame with history:

- p at `place`, q at `1 − place`. The density, `shadowed` and `sky_seen` are the means of p's and
  q's. `sky_seen` takes `WAYS / 2` ways at each: p's turned by `looks.x`, q's by `looks.x + 0.5`,
  with `looks.y` and `1 − looks.y` along.
- The light's phase, irradiance and lamps at p.
- The history at the reprojection of `froxel_point` at `place` 0.5.

fog.rs: `JITTERS` 16 → 8. Its doc: as many as TAA's offsets, so a still view's fog repeats as TAA's
still pixels need, as `PHASES` in ao.rs says.

## Tests and the end-to-end check

Flicker is the most any 8-bit channel of a pixel changes between consecutive frames, in levels.

| Test | What it checks | Fails when |
|---|---|---|
| GPU, new: `volumetric_fog_holds_a_shadows_edge_in_a_still_view` | Two cases, below | Below |
| GPU: `volumetric_fog_settles_in_a_still_view` | Both cases over frames 32 to 40, bounds by open question 2 | 94861f08's shader: the sky reads 4 to 5 |
| Unit, fog.rs, new: `a_volumes_places_repeat_with_antialiasings_offsets` | `Volume::volumed`'s jitter and turn repeat after 8 lit frames and differ within them | `JITTERS` isn't 8 |

The new test, 96×64, no antialiasing, beside the settle test:

- **The scene:** a half roof at y = 100 over x < 0, from behind the eye past a black wall at 30.
  A sun along (0, −1, 0.02), bright enough that lit air shows at least 150 levels. Fog lit by the
  sun alone: density 0.1, falloff 0, start 3, anisotropy 0. The eye at (0, 4, 0).
  - The shadow's edge lies in the plane x = 0, which holds the eye, so it projects to one column.
  - The roof is high, so its plane never enters the volume's view.
- **On the froxels' sides:** looking down −Z, the edge falls between froxel columns 2 and 3. Frame
  33 shows every pixel within 2 levels of the first frame, which lights the middles.
  - Read at jittered points, the blur moves about a third of the lit column's light into the
    shaded one: tens of levels (model: 30% of the lit-to-shaded difference).
- **Through the froxels' middles:** turned about Y so x = 0 projects to pixel column 56, the middle
  of froxel column 3. Frames 32 to 40 differ by at most a level.
  - One point a frame: each froxel of column 3 reads lit or shaded by turns (model: 1.2% of the
    difference, about 2 levels at 150). If the revert doesn't exceed 2 levels, the wall comes
    nearer, which averages fewer slices.
- Watch each case fail with its step's shader change reverted.

Existing tests:

- One-frame tests read a fresh volume, which lights the middles: unchanged. These are
  `fog_takes_the_suns_shadows`, `fog_under_a_roof_takes_none_of_the_skys_light`,
  `lamps_light_the_fog_round_them`, `a_sprite_fogs_as_what_is_behind_it`, and
  `fog_dims_and_lights_as_its_integral_says`'s volume case.
- `a_slot_lets_in_less_of_the_sky_than_the_open` runs 32 frames, so its share moves with the blur
  gone. It must stay within half to twice 0.105. If it leaves, stop and report.
- `a_far_scene_draws_as_at_the_origin_through_its_origins_move` changes alike at both origins.
- gg-engine's `frames`: steady frames still don't allocate.
- No hash reference changes: the simulation reads no rendering.

**End to end** (RTX 4090, release, `cargo gg run showcase --release -- --headless --size
1600x900`, before at step 0 and after at step 5):

1. **Still views with a volume:** Sponza's Height fog view and volumetrics.ron's camera. Paused,
   held still 240 frames, then `gg frames 48`. Report each frame pair's most and the share of
   pixels over 1 and 2 levels. Run each four ways:
   - as the game draws, and with `gg viewport '{"skip":["antialiasing"]}'`;
   - each also with `"auto_exposure"` skipped, so exposure's drift doesn't count;
   - twice before, for the runs' spread.
2. **The fog's share:** the same views with `"fog"` skipped, under TAA. After the fix, the fogged
   view flickers no more than that.
3. **Fog without a volume:** Sponza's other fog view, Welcome, Interface, World and the fps demo.
   `gg frames 16` each, before and after: the same, since none reads the volume.
4. **Looks:** settled captures of both volume views, before and after. A gg-looker judges them
   against the audit's bar: sharper shafts, arches' shadows, froxel steps on slanted edges, grain,
   banding.
5. **Timing:** alternating pairs of step 2's and step 3's builds, the run's mean GPU time, on
   Sponza's Height fog view at 1600×900 and 3840×2160, as fog-sky-occlusion.md timed.
6. **Done** when the gates pass, the settle bounds are 3 or less on the RTX 4090 and lavapipe, and
   without TAA the most a frame changes at least halves on both volume views.

## Steps

Each step is one commit and leaves the gates green.

0. **Baseline** (no commit): `cargo gg gates` at 94861f08, so later failures are known to be new. A
   scratch print of each settle case's maximum per frame pair over frames 32 to 40. The end-to-end
   measures and captures before, and a release build for timing.
1. **Functions** (structural): `froxel_point` and `fog_density` out of `light_main`. The scratch
   print reads the same, and the GPU tests pass unchanged.
2. **History at the middles** (behavioral). The new test's first case, watched failing with the old
   read. The scratch print's numbers go in this plan; the bounds only ease, so they stay.
3. **Pairs** (behavioral). The new test's second case, watched failing with one point. The settle
   test checks frames 32 to 40 with bounds by open question 2, watched failing on 94861f08's
   shader. Timing against the budget.
4. **TAA's cycle** (behavioral). `JITTERS` and the unit test; the settle bounds again, by the same
   rule. The live check under TAA (end to end, items 1 and 2). If TAA doesn't take fogged pixels as
   still, drop the step and record why.
5. **End to end and docs.** The measures and captures after. ARCHITECTURE.md's Height fog bullet:
   the middles, the pairs and TAA's cycle, a sentence each. DEFECTS.md's row: removed if both
   volume views hold within a level without TAA, or rewritten with what's left and option A as its
   fix. This plan's progress.

## Files the build touches

| File | Step | What |
|---|---|---|
| `crates/gg-renderer/shaders/fog_volume.slang` | 1–3 | The two functions; the history's read; the pairs; its header |
| `crates/gg-renderer/src/fog.rs` | 4 | `JITTERS` and its doc; the unit test |
| `crates/gg-renderer/tests/gpu.rs` | 2–4 | The new test and its line in the list (near line 189); the settle test's frames, bounds and doc |
| `ARCHITECTURE.md` | 5 | The Height fog bullet on the volume (line 3114) |
| `docs/DEFECTS.md` | 5 | The fog's flicker row (line 81) |
| `plans/fog-flicker.md` | each | Progress and decisions |

No scene, setting, reflected doc, hash reference, build script or shader contract changes.

## Risks, rollback and what changes

- **Froxel steps.** The blur also hid the froxels' 16-pixel grid on slanted shaft edges. The
  gg-looker checks; option H is the fallback, for your approval.
- **TAA may not take fogged pixels as still.** It needs the fog to repeat within 2 half-float steps.
  Exposure that keeps drifting (DEFECTS.md's unlit-view row) breaks the repeat. Step 4 measures, and
  drops itself if TAA doesn't take them.
- **Still error.** 8 pairs a froxel leave a fixed grain at edges, under a level in the model.
- **The slot test's share** moves with the blur gone, as above.
- **lavapipe.** The new tests compare frames of one run, so they need no reference image. Its
  rounding differs: run the GPU tests in CI's Linux image (`gg-ci`) before pushing.
- **AMD's iGPU.** `light_main` reads the frame as now. The compile-only ISA check of
  fog_volume.slang isn't done; no run on the iGPU without asking.
- **Merges.** Other builds planned beside this one may edit gpu.rs's test list or ARCHITECTURE.md's
  fog bullets. Resolve by hand on whichever lands second.
- **Rollback:** revert the steps in reverse order. Nothing is stored, migrated or written to a
  scene.
- **Observable changes:**
  - Fog in a still view is steadier and its shafts sharper, in every game whose fog has a volume.
  - GPU time, within the budget. No memory or lag changes.
  - The settle test's frames and bounds.
  - DEFECTS.md's row.
- **Follow-ups**, not built:
  - Option A, if views without TAA still flicker.
  - The fog's history isn't rescaled by the exposure's change, as TAA's and reflections' are
    (`exposure::rescale`). Its light is exposed, so the fog lags an exposure change by about 10
    frames. Found while planning, and present before this fix.

## Not verified while planning

- **The GPU numbers.** The model is two-dimensional and sun-only, without the cover, lamps or sRGB.
  It reads today's code at about half the GPU's numbers. If step 3 cuts the settle test's numbers
  by less than a quarter (the model: 40%), or step 4's TAA check fails, option A becomes the next
  candidate: open question 4.
- That the cascades shadow the fog from a roof 96 units above the eye. The other tests' roof is at
  10.
- That a still volume is blurred by about 1.2 froxels, and how much sharper Sponza's shaft looks
  without it.
- That TAA takes a settled fogged view's pixels as still.
- Unreal's own reprojection: its source wasn't reachable, only Flax's port.
- The cost, and the gates' baseline at 94861f08.
- How builds planned beside this one change gpu.rs and ARCHITECTURE.md.
