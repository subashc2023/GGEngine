# Soft particles: item 5's third part

Status: built on the defaults below (2026-12-15), as Progress and decisions says.

## Goal

Particles fade where they meet what's opaque, instead of cutting a hard line through it. The audit
found Night's fire shows a flat edge where it crosses the floor
([showcase-aaa.md](showcase-aaa.md)'s item 5, [2d-glow.md](2d-glow.md)). PLAN.md's particle row
defers it as "soft".

## What the engine does now

Read in the source at 4a7595b1.

- **Particles** ([particles.rs](../crates/gg-renderer/src/particles.rs),
  [particles.slang](../crates/gg-renderer/shaders/particles.slang)) are unlit quads facing the
  view. They test depth and write neither depth nor motion. They blend by premultiplied alpha or
  add light, fog themselves at their corners by `fog_at`, and mark motion's W by coverage for TAA.
  They carry no light: 57f3ef42's lights ride on bullets (`BulletEmitter2D::light`).
- **What blends draws in the shading pass**, after the culled runs (`Runs::CulledThenRest` in
  `view rest`, `view` or `view second`). Only under fog does it draw apart: the `fog` compute pass
  samples `view depth`, then `view blended` draws `Runs::Rest`
  ([plan.rs](../crates/gg-renderer/src/frame/plan.rs) `plan_draws`,
  [record.rs](../crates/gg-renderer/src/frame/record.rs) `record_draws`).
- **Depth** is `view depth`: a reversed 32-bit float at the drawn size, jittered by TAA as the
  particles are. Perspective is infinite: depth d is `near / ahead`. Orthographic is linear. 0 is
  the clear: nothing opaque there.
- **What writes depth:** every opaque shader's runs, all culled: models, cut sprites, games'
  opaque shaders. Sprites without a cutoff, tile maps, text, circles and particles blend and write
  none. A frame with no opaque runs culls nothing, and its depth stays 0.
- **gg-gpu can't sample depth in the pass that tests it.** A pass uses an image once, in one
  layout, and bindless slots are written as `SHADER_READ_ONLY_OPTIMAL`. `copy_depth` copies only
  into a depth target. Compute passes can sample depth and write a `scalar` (R32F) graph image,
  which render passes sample, as the AO's is.
- **Room:** `DrawPush` is 120 of the 128 push bytes, with `unused_right` and `unused_up`. `GpuLook`
  is 112 bytes with no spare field.
- **Emitters:** night.ron (7, perspective), welcome.ron (2 motes, perspective), climb.ron (1, 2D
  dust), and the fps demo's impact sparks in code. No prefab, Shards or the sandbox has one.
  climber.luau sets `burst_count` through `gg.component`.
- **Hashes:** the world hash reads every reflected field. Only the crossing holds emitters
  (welcome.ron). gg-sim's barrage holds bullet emitters, not particle emitters.

## Open questions (my pick first; the build takes the pick)

1. **Default `softness` 0, hard**, like `stretch`. Unreal's DepthFade, Unity's soft particles and
   Godot's proximity fade (default off, 1.0 once on) are all opt-in. In 2D, z orders draws, so a
   default fade would dim particles a few hundredths over a cut sprite. 0 changes no scene, GPU
   reference or frame cost. The other choice: on by default at a share of each particle's size.
2. **A distance per emitter, in world units**, not scaled by the entity, as `size` isn't. Sparks
   want 5 cm and smoke 50 cm, so no global value fits both. The other choice: a share of size.
3. **Smoothstep over the gap.** Linear (Unreal, Unity) has a kink at both ends that shows as a
   faint line (a Mach band). Lorach's contrast curve is an S-curve with a power to tune; smoothstep
   is one without the parameter. The other choice: linear.
4. **Field name `softness`.** `soft` reads as a flag, and `fade_distance` collides with fading over
   life. The other choice: `soft_distance`.
5. **No player setting.** The budget below is under 0.05 ms. The other choice: "Soft particles"
   under Graphics, off in Performance.
6. **Fading near the camera is out of scope**, a PLAN row. It's one more line on the same `ahead`
   value, but it needs a field of its own (Unity's near and far). The other choice: add it now.
7. **Night adopts it where captures show a hard line:** the fire on the floor and the fountain on
   its plinth, values set by eye (start at 0.25 and 0.05). Welcome's motes, climb's dust and the
   fps sparks stay 0. The other choice: every 3D emitter.

## Options

| Option | How | Trade-offs | Pick |
|---|---|---|---|
| A. Distances, then what blends apart | A compute pass turns `view depth` into distances after what's opaque. What blends draws in `view blended` after it, as under fog. Particles sample the distances | No gg-gpu change. Costs a full-screen pass and, outside fog, a split of the shading pass | Yes |
| B. Depth attached read-only and sampled at once | gg-gpu: a read-only depth use, slots written `READ_ONLY_OPTIMAL` | Saves the pass. But opaque runs past the culling's budget draw in `Runs::Rest` and write depth, which a read-only layout forbids | No; the upgrade path |
| C. `copy_depth` into a graph image | gg-gpu change; particles turn depth into distance | Needs 4 projection constants per draw, and `DrawPush` has 8 bytes free | No |
| D. Soft particles in a pass after all that blends | Their pass leaves depth unattached and tests it in the fade | A sprite in front of smoke would draw under it: order breaks | No |
| E. Fade by the depth pyramid or AO's view depth | Reuse an image | Exist only with culling or AO; the pyramid misses the second pass | No |

## Design

1. **`view distances`**, a compute pass, a pixel a thread, after the opaque passes and before the
   fog's. It writes how far ahead of the viewpoint, along the view, what's opaque is:
   `ahead = (e·d − b) / (c·d − a)`. a and b are the projection's third row's Z and W, c and e
   its fourth's; perspective gives `near / d`. Where d is 0 it writes `f32::MAX`. The image is a
   `scalar` at the drawn size, 4 bytes a pixel.
2. **`view blended`**, the pass that draws what blends, now made under fog or soft particles. It
   samples what the shading pass samples, the AO's and reflections' images included, so lit
   blended draws keep them. Under fog today it declares none of those, yet its frame data names
   their slots, which `ambient` in shading.slang reads. It seems to work because no later image
   takes their memory before the pass.
3. **The fade.** The vertex shader passes the particle's own `ahead`, `dot(world − camera,
   up × right)`, constant over its quad. The fragment shader, for a soft emitter in a pass with
   distances, reads the distance at its pixel and multiplies alpha by
   `smoothstep(0, softness, behind − ahead)`. It reads only where the disc or texture shows.

A frame makes both passes only where all hold: an emitter's softness is finite and more than 0,
particles draw (not a view of a part of shading), and the view culls (something is opaque). So a
feature that's off costs nothing.

It holds in every view: perspective and orthographic (the rows cover both), with or without a
visibility buffer (`view depth` is whole after the culled runs in all three ways), under TAA or
SMAA (jittered alike), at any render scale (drawn size), in the editor's view and tools'
viewports. A kept view draws nothing; a changed softness changes the draws, which draws it again.

- **Fog:** the fade scales alpha before `fogged_premultiplied`, so a soft particle fogs as before.
- **TAA:** a fade lowers the coverage in motion's W, so the resolve trusts history more there. At
  silhouettes the distance flips with the jitter, which the resolve averages.
- **Bloom:** faded additive particles add less, so their bloom fades with them.
- **Order:** unchanged. Culled runs drew before the rest already; the split falls at that boundary.
- **Determinism:** render-only. The world hash moves only by the new field's bytes.
- **Limits:** particles don't fade against what blends (tile maps, sprites without a cutoff), which
  writes no depth. Behind a model's silhouette the fade steps, as in every engine.

### Cost

| Cost | 1600×900 | 3840×2160 |
|---|---|---|
| Distances pass, 8 bytes a pixel read and written | 11.5 MB, ~0.01 ms on the RTX 4090 | 66 MB, ~0.07 ms |
| Distances image, aliased by the graph | 5.8 MB | 33 MB |
| The fade: one 4-byte load per soft fragment | Night's Particles view: ~1.2 M fragments at most (smoke ~0.9 M, fire ~0.15 M), from L2: under 0.01 ms | ~7 M, ~0.02 ms |
| The split, outside fog, desktop | Barriers and a depth decompress, ~0.01 to 0.03 ms (estimate) | Alike |
| The split, outside fog, tile GPUs | 28 bytes a pixel stored and loaded once more: 81 MB, ~0.15 ms at ~550 GB/s | 465 MB, ~0.85 ms; at a Mac's 3024×1890 × 0.75, ~0.33 ms |

Fog frames already pay the split. Budget on the RTX 4090, release, Night's Particles view (AO, no
fog, so it splits) against the same view with every softness 0: **0.05 ms at 1600×900, 0.15 ms at
3840×2160.** The overdraw counts are estimates from night.ron's rates, lifetimes and sizes at
~113 px a unit; step 4 measures.

## Interfaces

gg-sim, `particles.rs`, after `stretch` (so scenes write it after `stretch:`), default 0.0:

```rust
    /// World units over which each particle fades out in front of what's opaque behind it: 0 for
    /// none.
    ///
    /// Smoke and fire that cross a floor or wall then show no hard line there. They fade only
    /// against models and cut sprites, which hide what's behind them, and not where nothing is.
    #[reflect(min = 0.0)]
    pub softness: f32,
```

It's reflected, so it shows in the Inspector and the tool API, and scripts set it through
`gg.component("ParticleEmitter")`. The doc is runtime text.

gg-renderer, `Emission`, after `stretch`:

```rust
    /// World units over which a particle fades out in front of what's opaque behind it, along the
    /// view: 0 or less, or not finite, for none.
    ///
    /// It fades by smoothstep, from none at the surface to whole at `softness` in front of it. A
    /// frame that draws one draws what blends in a pass of its own, after a pass that finds the
    /// view's distances from its depth.
    pub softness: f32,
```

- `GpuLook` and `Look` (particle.slang) gain `softness: f32` (finite and more than 0, else 0) and
  `unused: [u32; 3]` (`uint unused[3]`), to 128 bytes.
- `DrawPush` (Rust and particles.slang): `unused_right` becomes `distances: u32`, "the bindless
  slot of the view's distances, which soft particles fade by: 0 for none".

gg-renderer, `particles.rs`:

```rust
/// Whether any emitter of `draws` fades its particles in front of what's opaque
/// ([`Emission::softness`]).
pub(crate) fn soft(draws: &Draws) -> bool;

impl ParticlePass {
    /// Declares in `graph` the pass that finds the view's distances from `depth`, `size` pixels
    /// at the drawn size, and returns the pass with the distances, which soft particles sample.
    pub(crate) fn plan_distances(graph: &mut Graph, depth: ImageId, size: [u32; 2])
        -> (PassId, ImageId);

    /// Records the distances' pass from `projection`, the view's without antialiasing's offset.
    /// Where depth is 0, nothing opaque is there, and the distance is `f32::MAX`.
    pub(crate) fn record_distances(&self, frame: &mut Frame<'_>, planned: (PassId, ImageId),
        depth: ImageId, projection: Mat4, size: [u32; 2]);
}

impl ParticleDraws<'_> {
    /// These draws, fading soft particles by the view's distances at bindless slot `distances`.
    pub(crate) fn fading(self, distances: u32) -> Self;
}
```

New shader `shaders/view_distances.slang`, entry `distances_main`, 8×8 groups. Its push is
`DistancesPush { uint2 size; uint depth; uint target; float4 rows; }`, `rows` being a, b, c, e.

gg-renderer, `frame.rs`: `FogPasses` goes. `Drawn` holds `fog: Option<fog::Plan>` and
`blended: Option<Blended>`:

```rust
/// The pass that draws what blends apart from what's opaque: after the fog's pass, or after the
/// distances' pass that soft particles read.
///
/// What blends fogs itself, because a pass over the colors would fog it as though it were as far as
/// what's behind it. Soft particles read the view's depth, which no pass samples while it tests it.
struct Blended {
    /// The distances' pass and the distances, where soft particles draw and something is opaque.
    distances: Option<(PassId, ImageId)>,
    pass: PassId,
}
```

`Opaque::Visibility`'s doc changes: `rest` draws what blends only when it doesn't draw apart.

## Tests and the end-to-end check

| Test | What it checks | Fails when |
|---|---|---|
| GPU: `particles_fade_where_they_meet_what_is_opaque`, beside `particles_stretch_along_their_motion` | See below | See below |
| `particles_match_their_reference`, unchanged | Softness 0 draws as before, byte for byte within its tolerance | The hard path changed |
| `every_scene_loads_and_saves_as_it_is` | Scenes write `softness` | A scene lacks the field |
| `the_crossing_replays_to_its_hashes` | The crossing's new hashes | Re-recorded lines other than 9 to 233 |
| gg-engine `frames` | Steady frames with a soft emitter still don't allocate: its fountain gets `softness: 0.5`, beside an opaque mesh | The soft path allocates per frame |

The GPU test, 128×64, a camera on the Z axis looking down −Z, run under an orthographic and a
perspective projection, and without and with a thin fog:

- Black opaque walls (`flat_shader`) fill the lower half: the left at a quarter of the softness
  behind the particles' plane, the right at twice it. Both edges meet at x = 0, which projects to
  the middle column in both projections. The upper half shows the clear color.
- Additive white discs of size 24 and softness 8 sit at (0, ±16), straddling the seam: one over the
  walls, one over nothing.
- Three frames: the walls alone, then with soft particles, then with the same at softness 0. Light
  added is each frame's linear light less the walls' alone.
- The soft-to-hard ratio of light added is 0.156 ± 0.03 over the near wall (smoothstep of 0.25),
  1 ± 0.03 over the far wall and over nothing.
- With `list_images`, the soft frame lists `view distances` and the hard frame doesn't.
- A soft emitter that draws nothing (no births) renders the walls' frame exactly, so the split
  changes no other draw.

It fails if the fade is skipped or reads raw depth (near ratio ≠ 0.156), if the curve is linear
(0.25), if the sentinel is wrong (the upper ratio drops), if the units are wrong (the far ratio
drops), if the passes are made without soft particles, or if the split changes other draws.

**End to end:**

- Before and after captures of every scene with particles, at a fixed tick: Night's Particles and
  Bloom views, Welcome, Climb. A gg-looker judges them against the audit's bar. The fire shows no
  flat edge on the floor, and no dark fringe or outline follows silhouettes. Welcome and Climb
  match before and after.
- Timing as the Cost section says: alternating pairs, the run's mean GPU time.
- The AMD iGPU's compile-only ISA check of the changed shaders. No run there without asking.

## Steps

Each step is one commit and leaves the gates green.

1. **What blends draws apart by a struct of its own** (structural). `FogPasses` becomes `Blended`;
   recording keys on `blended`, not fog. `view blended` samples what the shading pass samples.
   Only fog makes it yet, so no pixel changes. Check: the GPU tests pass unchanged.
2. **Soft particles in the renderer** (behavioral). `Emission::softness`, `GpuLook`, `DrawPush`,
   `view_distances.slang`, the passes and the fade. gg-engine's `emission()` sets `softness: 0.0`.
   Test constructors take the field. The GPU test above.
3. **`ParticleEmitter::softness`** (behavioral). The field, its mapping, frames.rs's fountain,
   `softness: 0.0` in the ten emitters of night.ron, welcome.ron and climb.ron, and
   `GG_UPDATE_REFERENCES=1 cargo test -p showcase`. Check that only lines 9 to 233 of
   crossing.recording changed.
4. **Night** (scene). Softness where captures show a hard line; captures, the gg-looker, timing.
5. **Docs.** ARCHITECTURE.md's passes table: `view distances` and `view blended` in a row of their
   own, which takes `view blended` from the Fog row; a bullet under Drawing on why what blends draws
   apart. PLAN.md's particle row drops "soft" and gains "faded near the camera, soft against what
   blends". showcase-aaa.md's item 5. This plan's status and decisions.

## Files the build touches

| Step | Files |
|---|---|
| 1 | `crates/gg-renderer/src/frame.rs`, `frame/plan.rs`, `frame/record.rs` |
| 2 | `crates/gg-renderer/src/particles.rs`, `shaders/particle.slang`, `shaders/particles.slang`, `shaders/view_distances.slang` (new), `build.rs` (a `COMPUTE` entry, 26 to 27), `frame/plan.rs`, `frame/record.rs`, `draws.rs` and `kept_view.rs` (test constructors), `tests/gpu.rs` (8 constructors, the test, its line in `main`); `crates/gg-engine/src/draw/particles.rs` |
| 3 | `crates/gg-sim/src/particles.rs`, `crates/gg-engine/src/draw/particles.rs`, `crates/gg-engine/tests/frames.rs`, `games/showcase/scenes/{night,welcome,climb}.ron`, `games/showcase/tests/references/crossing.recording` |
| 4 | `games/showcase/scenes/night.ron` |
| 5 | `ARCHITECTURE.md`, `docs/PLAN.md`, `plans/showcase-aaa.md`, `plans/soft-particles.md` |

**Overlap with the fog's sky occlusion,** built at the same time:

- `frame/plan.rs` and `frame/record.rs`: both edit `plan_draws`' fog block and `record_draws`' fog
  recording. Keep the `FogPass::plan` and `fog.record` calls' text as it is, and merge by
  `git apply --3way`, resolving by hand.
- Small hunks in `frame.rs`, `tests/gpu.rs`, `build.rs` (the `COMPUTE` count, if both add a
  shader), ARCHITECTURE.md's passes table (the Fog row), PLAN.md (separate rows) and
  showcase-aaa.md's item 5.
- `crossing.recording`: never merge it by hand. After both land, run
  `GG_UPDATE_REFERENCES=1 cargo test -p showcase` once and check which lines moved.
- Do steps 1 to 3 in a worktree; take step 5 last, after the fog build's docs land.

## Risks, rollback and what changes

- **The split on tile GPUs.** Outside fog, a Mac pays ~0.33 ms at its default size when a soft
  emitter draws. Upgrade path, if a profile asks: where AO or reflections already drew the opaque
  depth early (`opaque depth`), read the distances from it before the shading pass, unsplit. The
  Mac run is yours.
- **Silhouette steps and jitter.** A soft particle crossing a model's edge shows the edge as a step
  in its fade. The gg-looker checks; a smaller softness hides it.
- **Layout.** `GpuLook` and `Look` must stay 128 bytes, field for field. The particles' reference
  test fails on a mismatch.
- **lavapipe rounding.** The ratio tolerance is set on the RTX 4090; run the test in CI's Linux
  image (`gg-ci`) before pushing.
- **Merges** with the fog build, as above.
- **Rollback:** revert in reverse. Step 4 first. Reverting step 3 removes the field and the scenes'
  `softness: 0.0` together. A scene that writes `softness` doesn't load in an engine without it
  (`reflect.no_field`); one without it loads in the new engine (default 0).
- **Observable changes:**
  - A public, reflected `ParticleEmitter::softness` (Inspector, tool API, Luau), and
    `gg_renderer::Emission::softness`, which every `Emission` literal must now name.
  - Scenes with emitters write `softness: 0.0`.
  - The crossing's hashes while welcome.ron runs. Old recordings of worlds with emitters no
    longer replay.
  - A frame with a soft emitter makes `view distances` (in `--view-mode`) and `view blended`.
  - GPU time, as budgeted.
- **Deferred:** fading near the camera, soft against what blends, soft sprites and text, a player
  setting, the unsplit path, read-only depth (option B).

## Not verified while planning

- The gates' baseline at 4a7595b1; the build runs the fast checks first.
- The cost numbers: estimates from bandwidth and night.ron's rates. Step 4 measures.
- That slangc lays out `uint unused[3]` at 4-byte stride after a float, as `Material`'s
  `float3 unused` suggests. The reference test catches it.
- That fog frames' `view blended` reads the AO and reflection slots undeclared without harm. Step 1
  declares them either way.
- How the fog build changes the shared files.

## Progress and decisions (2026-12-15)

Steps 1 to 5 are built on the defaults. Night's fire takes softness 0.6
and its fountain 0.1.

- **Changed from the plan:**
  - The fire takes 0.6, not 0.25. The view sees the fire's foot about 15° down, so the floor behind
    a flame is ~3.7 times as far as the flame is above the floor. 0.25 faded ~7 px and kept the
    flat line. At 0.6 the line is gone; at 1.2 the flames' lower half thinned.
  - The fountain takes 0.1. Its jet's foot at the crate tapers alike little at 0.05, 0.1 and 0.2.
  - The test's discs are half white, so neither the walls nor the clear color clips what they
    add. Its fog has `volume: 0.0`, so frames don't differ by the volume's jitter, and
    `luminance` 0.05, so its light doesn't swamp the discs'.
  - The fog closure now ends in `FogPass::plan(...)`, without `let plan =`: a hand merge beside the
    fog build's `volume` line. The `fog.record` call moved into a `match`, its `&fog.plan` now
    `fog`.
- **Checked:**
  - Slot 0 is never a graph image's: gg-gpu gives every transient, target, storage and depth image
    an unplaced slot, from `PLACED_TEXTURES` (61,440) up. Only a placed texture takes slot 0. The
    AO's and the fog's sums already use 0 for none.
  - The gap was real: under fog, `view blended` declared none of the early images, yet its frame
    data, uploaded through the shading pass, named the AO's and reflections' slots. It now samples
    what shading samples. A soft frame makes it matter: the distances are a scalar image made after
    the AO's last use in the shading pass, so the graph could give them the AO's memory.
  - `#[reflect(min = 0.0)]` exists; `drag` and `stretch` declare it.
  - `uint unused[3]` packs at 4 bytes: the particles' reference passes unchanged, and the softness
    at byte 112 reaches the shader (the new test).
  - The crossing's re-recorded lines are 9 to 233, exactly.
- **Tests:** the GPU test measured 0.1557 to 0.1564 of the light over the near wall, and exactly 1
  elsewhere, in all four cases. It failed with the fade skipped (1), linear (0.2496), the sentinel 0
  (nothing 0), raw depth for distance (near 0, far 0), and the passes always made. `frames` passed
  with the soft fountain, and failed on an allocation planted in `plan_distances` once per frame
  (110 of 110), so the soft path is under it. `every_scene_loads_and_saves_as_it_is` failed with a
  scene lacking the field.
- **The look:** before (the old engine, built from 4a7595b1) and after, at the same ticks, 1600×900:
  Night's Particles and Bloom views, Welcome and Climb.
  - A gg-looker found the fire's flat edge on the floor gone at 0.6, with no band in the fade, no
    loss of body, and no fringe or halo on the floor, the post or the crate. It called the fountain
    neutral to slightly better.
  - At softness 0, Night's Particles view matches the old engine within two runs' noise (up to 16
    levels on a few droplets). Bloom matches to 4 levels, Climb exactly, and Welcome to 20 levels on
    ~300 pixels, as two runs of one build differ.
  - The debug runs logged no validation message.
- **Timing** (RTX 4090, release, headless and uncapped, Night's Particles view for 20 s after
  Welcome's first second, the run's mean GPU time, 3 alternating pairs, soft against every softness
  0). Within the budget:

  | Size | Soft, ms | Hard, ms | Cost |
  |---|---|---|---|
  | 1600×900 | 0.399, 0.396, 0.393 | 0.382, 0.383, 0.377 | +0.013 to +0.017 ms |
  | 3840×2160 | 1.418, 1.428, 1.421 | 1.389, 1.661, 1.395 | +0.026 to +0.029 ms, less the 1.661 |

  - Another session timed its own runs on the GPU meanwhile. Each pair waited 45 s without its games
    and none ran beside them. Seven earlier runs beside its games read 0.38 to 1.26 ms.
  - The 1.661 run's p95 was 2.56 ms, against 1.5 to 1.8 in the others: the machine's slow regime.
  - Paced at 60 Hz (`--real-time`), the GPU idles between frames, and soft frames read +0.15 ms
    (0.56 to 0.72 against 0.47 to 0.50), in pairs not checked for the other session's runs. Lower
    clocks may stretch the split's extra pass boundaries; not profiled.
- **lavapipe:** the particle and fog GPU tests, the new one included, pass on llvmpipe (LLVM 19.1.7)
  in gg-ci's Debian image: 15 of 15.
- **Not done:** the AMD iGPU's compile-only ISA check of the changed shaders, and a run on a Mac,
  whose split cost the Cost section estimates at ~0.33 ms.
- **Merged** with the fog build, by hand in plan.rs, ARCHITECTURE.md and showcase-aaa.md.
  The crossing's hashes held with both, so they weren't recorded again.
