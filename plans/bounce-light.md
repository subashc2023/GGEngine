# Bounce light: probes that trace the world, in place of the sky's flat light

Status: done (2026-12-18). Core DDGI probes, RTX 4090 ray-query/micromap validation, and
`gg-looker`-verified adoption across 8 showcase scenes (`sponza`, `bistro`, `bistro_grid`, `night`,
`lab`, `diorama`, `cornell_box`, `volumetrics`) complete. Only remaining follow-up is re-running
post-adoption RTX 4090 release timings and `walked_bounce_light_matches_queried` after pushing.

## Goal

Shade takes light bounced off what's near it, and covered surfaces lose the sky they can't see.
The audit ranks "Shade has no bounce light" among its gaps ([showcase-aaa.md](showcase-aaa.md)'s
line 33 and item 5). Interiors and shade look flat today: they take the whole sky's light, times AO
half a unit wide. The end-to-end target: Sponza's galleries darker than its courtyard and lit warm
from its sunlit floor, Night's floor lit by its lamps' bounce, and the Cornell boxes' shade within
a tolerance of paths traced.

## What the engine does now

- **Light from all around** is the sky's alone (`sky_light` in
  [shading.slang](../crates/gg-renderer/shaders/shading.slang)): the irradiance cube toward the
  normal, times the coat's 1 − A(v), times `occlusion`, plus the sky's specular (taps under TAA,
  else the split sum).
  - It runs only where `frame.specular_levels > 0`, a sky. Night, Volumetrics and the Cornell boxes
    have no sky, so their shade is black except where lamps reach.
  - `occlusion` is the less of the material's map and XeGTAO's (`ambient`). AO runs only with a sky,
    under a perspective, where something opaque draws (`effects` in
    [frame.rs](../crates/gg-renderer/src/frame.rs)).
- **The fog's cover** ([cover.rs](../crates/gg-renderer/src/fog/cover.rs)) occludes the sky for
  air only, from a height map that can't see under overhangs. ARCHITECTURE.md's Light keeps
  surfaces on the whole sky "without bounce light", and PLAN.md's AO row defers "the sky's light
  kept off covered surfaces, once there's bounce light".
- **The path tracer** ([trace.rs](../crates/gg-renderer/src/trace.rs),
  [trace.slang](../crates/gg-renderer/shaders/trace.slang)) shares `brdf` with the raster. It finds
  hits by ray queries, or by walking gg-bvh's hierarchies where the GPU has none (every Mac).
  - `IScene::nearest` and `IScene::visibility` find hits and pass glass and blends. `light_reaching`
    picks one light by its share and traces one shadow ray. Misses read the sky's cubes.
  - It runs only in builds with `dev` (`Tracing::Off` in shipped builds, `main_loop.rs`), only while
    a view shows `path_traced`. It gathers every instance again each frame it traces, and builds
    hierarchies on the render thread for up to 50 ms a frame (`BUILD_TIME`).
  - It traces models only: no sprites, skinned meshes or games' shaders.
  - Cost, from DEFECTS.md: by ray queries on the RTX 4090, a Bistro path takes 8 ms at 1920×1080.
    Walked on an M5 Max at 1280×720, 1,024 paths take 21 s in Sponza and 100 s in Bistro.
    Scattered rays take 2.6 times as long as neighbors'.
- **Kept images:** `Carried` ([carried.rs](../crates/gg-renderer/src/frame/carried.rs)) keeps AO's
  history, reflections' colors and the fog's volume across frames. Graph buffers kept by name start
  as zeros.
- **Frame data** grows only at its end (ARCHITECTURE.md's Shaders and assets). It now ends with
  `coat`, `radiance` and `radiance_size`.
- **Half floats on KosmicKrisp** round toward zero as they're stored (DEFECTS.md), which biases an
  image that accumulates.
- **Scenes:** Sponza is 29.8 × 12.4 × 18.3 m. Bistro has 2,909 instances of 551 meshes, 1.75 M
  unique triangles (its largest mesh 118,518) and 97 lights; the 16 Bistros 46,544 instances.

### Scenes it reaches

Found by grep: `ModelRoot` with a `Perspective(` camera in `games/*/scenes`, and models in
`games/showcase/prefabs`. 30 files hold an `Environment`, so all 30 write the new field.

| Scene | Lit 3D views | Sky | Lights |
|---|---|---|---|
| sponza | 3: Walk, Height fog, Low fog | image ×2, atmosphere | sun |
| bistro | 1 | image, dusk | 97 from its glTF |
| bistro_grid (Sixteen Bistros) | 1 | image, dusk | 16 × 97 |
| night | 3 perspective (its tonemap swatches are orthographic) | none | sun, 4 points, spot |
| lab | 9 | image | sun |
| diorama | 1, with 13 cut lit sprites | atmosphere | sun, 3 points |
| cornell_box | 4 boxes; the first, lit by its emitter alone, draws unlit in the raster | none | points and sun, or the sun |
| atmosphere | 2, a day in two minutes | atmosphere | sun, 2 lamps |
| fox | 2 | image | sun |
| physics3d | 2 | image | sun |
| cells, navigation, world | 1 each | image | sun |
| interface, welcome | 1 perspective each | studio image | sun, point |
| sound | 1 perspective | image | sun |
| volumetrics | 1 | none | sun, 4 points |
| fps, rts, tps demos | 1 each | atmosphere | sun, points (fps) |

That's 35 showcase views in 17 scenes, and 3 demos. Iso, Building and the 2D scenes light only
sprites, which nothing traces. Shards' crystal is orthographic, with no environment.

## Open questions (my pick first; the build takes the pick)

1. **Opt-in per environment: `bounce_light: None` by default.** It changes a scene's light:
   interiors darken, shade warms. Each scene retunes its exposure as it adopts it. The other
   choice: on by default, as AO is.
2. **Opt-in `Settings::bounce_light` (default `false`) and `App::bounce_light()`.** Development
   builds enable it automatically (`app.bounce_light || cfg!(feature = "dev")`), and 3D apps
   (`showcase`, `fps`, `rts`, `tps`, `player`) opt in while 2D apps (`sandbox`, `shards`, `cards`,
   `platformer`, `topdown`) hold zero tracing memory. Probe atlases allocate lazily on first active
   frame.
3. **Emission bounces, as the paths take it**: radiance over the exposure. So Night's neon lights
   its floor. DEFECTS.md's row on emission's units applies: under adapting exposure, emitters'
   bounce changes with the view's light. The other choice: no emission until it has units.
4. **The sky's specular is kept off covered surfaces too, in this plan.** Covered glossy floors
   would otherwise mirror a sky their diffuse no longer takes. It scales by the probes' share of
   the sky toward the normal. The other choice: defer it.
5. **A fixed budget: 1,024 probe updates a frame by ray queries, 512 walked, 64 rays each.** Frames
   and captures repeat exactly. The other choices: paced by GPU time like the tracer's `Pace`, or a
   player setting with levels.
6. **A player setting, "Global illumination"**: on/off, off in Performance, on from Balanced, as
   Volumetric fog is. Help: "Lets light bounce off surfaces into shade. Off is faster." The other
   choice: none.
7. **Non-path-traced API captures wait for settling (decoupled from `Loading`).** `bounce_light_settling`
   is exposed to non-`PathTraced` tool API captures without inflating `Loading::is_empty()`, so
   gameplay layers, fades and `PathTraced` captures never stall. Probes warm to `WARM_AGE = 10`
   updates before settling clears.
8. **One field, `spacing`.** Three cascades of 24 × 12 × 24 probes, fixed. The other choice: fields
   for cascades and rays.
9. **Adopters: the audit's six (Sponza, Bistro, Sixteen Bistros, Night, Lab, Diorama) and the
   Cornell boxes; the rest where a gg-looker finds a gain.** Starting spacings: Sponza 1, Bistro 1,
   Sixteen Bistros 2, Night 0.5, Lab 0.5, Diorama 0.25, Cornell 0.0625, set by captures.

**The sky's light kept off covered surfaces (PLAN.md's AO row): both in this plan and after it.**
Its diffuse half can't be split from bounce light: a probe's light is what reaches it, the sky's
included. Adding bounce on top of the whole sky would brighten interiors that are already too
bright. Its specular half is step 7, as question 4 says. Left after it: the fog's air, whose cover
can't see under overhangs (DEFECTS.md's row), could take the probes' light. Views without bounce
light keep the whole sky, because nothing replaces it.

## Options

| Option | How | Trade-offs | Pick |
|---|---|---|---|
| A. Probes traced at runtime (DDGI) | Cascades of probes round the eye trace rays through the path tracer's scene a few frames apart; shading reads 8 probes, weighed by their distances | Dynamic sun, lamps and movers. Takes the sky off covered surfaces. Every bounce, by feedback. Works walked on Macs. Costs a traced scene in shipped builds, and leaks at thin walls | Yes |
| B. Screen-space GI | XeGTAO's slices as a visibility bitmask, gathering last frame's colors | Cheap, contained in ao.rs. Only what's on screen bounces; the roof over a floor is off screen, so covered floors keep the sky. Light shifts as sources leave the view | No; a later complement for contact bounce |
| C. Probes baked by the path tracer | At cook time or in the editor, saved beside the scene | Cheapest at runtime. Static: Atmosphere's day, lamps and pushed crates go wrong. Stale after every edit an agent makes. A new asset format, and GPU work in CI's cook on lavapipe | No; saving A's volume is the upgrade path for weak GPUs |
| D. Voxels or distance fields (VXGI, SDFGI, Brixelizer) | Voxelize opaque draws into clipmaps, or build distance fields; cone- or sphere-trace | No ray tracing needed. A voxelizing pass over every pipeline, games' too; 100 MB or more; a second tracing structure beside the tracer's | No |
| E. Relit probe G-buffers | Capture each probe's surroundings once, relight each frame | Static geometry; thousands of 6-view captures after each edit; 30–130 MB | No |
| F. Light propagation volumes | The sun's shadow map's texels as lights, spread through a grid | The sun's first bounce only, no sky occlusion, leaks | No |
| G. Per-pixel ray-traced GI | ReSTIR GI by ray queries | No macOS driver; needs a denoiser | No; PLAN's deferred row stays |

A wins because the engine already holds its hardest half. The tracer finds hits on every GPU and
shades them by the raster's `brdf`. New: the volume, its passes, shading's lookup, and the traced
scene kept in shipped builds. NVIDIA's reference DDGI needs ray tracing; the walked hierarchies
are what make A run on Macs.

## Design

### The volume

- **Three cascades of 24 × 12 × 24 probes** (X, Y up, Z): 20,736. Cascade k is `spacing × 2^k`
  apart. At a spacing of 1, cascade 0 reaches ±12 m across and ±6 m up; cascade 2 ±48 and ±24.
- **On whole cells of the world.** Each cascade's corner snaps to its cells in f64, from
  `RenderData::origin` plus the eye, as the fog's cover does. So probes stay put as the eye and the
  origin move, and cells count in i32 (a million cells at 1 m covers World's 1,000 km).
- **Storage wraps round.** A cell's slot is its cell index modulo 24, 12 and 24. As the eye moves a
  cell, one plane of slots takes new cells, and only those start over. A probe that starts over
  takes the next cascade's light at its place, or the sky's past the last, so it doesn't flash.
- **Images, kept in `Carried`:**
  - `bounce light irradiance`: 6 × 6 texels a probe, octahedral, plus a border (8 × 8), RGBA16F, a
    2D array of one layer a cascade. RGB is irradiance over π in cd/m² before the exposure, times
    2^-6 to hold a sunny day within half floats. A is the sky's share: the cosine-weighted share of
    rays that left the world.
  - `bounce light distances`: 14 × 14 plus a border (16 × 16), RG16F: the mean distance to what
    rays hit and its square, weighed by the cosine to the 50th power, as DDGI has it.
  - `bounce light states`: a texel a probe, RGBA16F: its offset from its cell in XYZ, and in W its
    updates so far, negative while it's off. An image, not a buffer, so shading reads no address
    through the frame's address, which AMD's driver miscompiles.
- **Names:** passes are labeled as below; the window's list and the rays are graph buffers,
  `bounce light window` and `bounce light rays`. A zone, `bounce light`, covers the CPU's part, and
  `traced scene` the gather.

### Updating probes

Each frame, before the view's first pass, on the graphics queue (the hits sample textures):

1. **`bounce light window`** picks this frame's probes: those on with fewer than 8 updates first,
   then the rest round-robin from where the last frame stopped, up to the budget. A prefix sum
   compacts them, not atomics, so every run updates the same probes in the same frames.
2. **`bounce light rays`** traces 64 rays a probe from its offset place: a spherical Fibonacci
   set turned by the frame's rotation, from a hash of the frame's number. It's a new entry point of
   trace.slang, compiled queried and walked as the paths are. At each hit it adds:
   - emission over the exposure;
   - the light `light_reaching` picks, by one shadow ray, reflected toward the probe by `brdf`;
   - the hit's diffuse times last frame's probes at the hit, which brings every later bounce.
   - Rays pass glass and blends as shadow rays do. A miss reads `Frame::radiance` at the level
     whose texels span a ray's 4π/64 steradians, times the sky's luminance; 0 without a sky.
3. **`bounce light irradiance`** and **`bounce light distances`** blend each probe's rays into its
   texels, then copy its borders. A probe takes 1/n of its nth update, down to a tenth. The blend
   rounds to the nearest half float itself, so KosmicKrisp's store rounds exactly.
4. **`bounce light states`** classifies and relocates, as Majercik et al. (2021) do:
   - Off when more than a quarter of its rays hit back faces (it's inside something), or when none
     hit within its cell's diagonal (nothing it lights is near).
   - Moved, up to 0.45 of a cell, away from the nearest front face nearer than 0.3 of a cell.
   - An off probe traces again at its next turn, so a door that opens turns it on.

A still scene settles in about 30 updates a probe. At an estimated 6,000 probes on in Sponza, a
first look takes about 47 frames and settling about 180 (3 s at 60 Hz), twice that walked. A light
that changes shows in its probes within about 1 s: Atmosphere's sun, at 3° a second, lags ~3°.

### Shading by the probes

`bounce_light` (new `bounce.slang`, included by shading.slang) reads the light reaching a point:

- The finest cascade that holds the point, offset 0.2 of a cell along the normal and 0.1 toward
  the eye against self-shadowing. It fades into the next over its last cell, and the last fades into
  the sky's light (share 1) over its own.
- The 8 probes round it, trilinear, each weighed by facing, `(dot + 1) / 2` squared plus 0.2, and
  by Chebyshev's bound from its distances. Off probes weigh 0. The weights sum to 1 again.

`sky_light` takes it in place of the irradiance cube where bounce light is on. Its diffuse is the
probes' light times the diffuse color, `occlusion` and 1 − A(v), as now. XeGTAO stays for what's
nearer than a cell. The specular takes the probes' sky share (step 7). `lit` takes the diffuse
where there's no sky too, so lamps' bounce lights Night. A frame with neither a sky nor lights
still draws unlit.

Every pass that shades lit draws samples the images: `view shading`, `view rest`, `view` and
`view blended`. So lit sprites and glass take it too.

### The traced scene in every build

- **Shared.** The instances, hierarchies, BLASes, TLAS, traced table and emitters leave `TracePass`
  for a module of their own, which the paths and bounce light both read.
- **Gathered on change.** It gathers again only in a frame whose scene records or model draws
  changed (the mesh pass writes a record only when it changes), and reuses its vectors, so a still
  frame allocates nothing. Ceiling: a scene where anything moves gathers every instance each frame.
  The upgrade is the shadows' split of still and moving instances.
- **Builds paced for play.** Bounce light builds hierarchies for up to 4 ms a frame, at least one
  mesh. Bistro's largest builds in ~18 ms on an M5 Max's CPU (from 0.3 s for 2.0 M triangles).

### What it holds in every view

- **Projections:** perspective only, as AO and the fog's volume. An orthographic frame takes none.
- **Cuts:** probes are the world's, so a cut keeps them if the eye stays in the volume. A cut far
  away starts every probe over, and captures wait (question 7).
- **Render scale, TAA, SMAA:** the lookup is per point in the world, so neither changes it.
- **The kept view:** a blurred view isn't kept while bounce light settles.
- **A view of a part of shading:** `Channel::BounceLight` shows the probes' diffuse alone.
  `--view-mode "bounce light irradiance"` shows the atlas.
- **The path-traced view:** unchanged. Paths don't read probes.
- **Determinism:** render-only. The world hash moves only by the new field's bytes. On one device,
  the same frames give the same pixels.
- **Limits:** sprites, skinned meshes and games' shaders neither bounce nor cover. Games' lit
  shaders take no probes until a follow-up exposes `bounce_light`. Thin, single-sided walls leak.

### Cost

| Part | Work a frame | RTX 4090, ray queries, 1600×900 | M5 Max, walked, 2268×1418 |
|---|---|---|---|
| Rays | 65,536 rays and ≤ 65,536 shadow rays; walked, half | ~0.1 ms Sponza, ~0.2 ms Bistro (~1 ns a ray) | ~0.4 ms Sponza (5.8 ns), ~1.8 ms Bistro (27 ns) |
| Lights weighed at hits | One pass over the frame's lights a hit: 97 in Bistro | ~0.03 ms | ~0.2 ms |
| Blends, borders | (36 + 196) texels × 64 rays a probe | ~0.02 ms | ~0.05 ms |
| Window, states | 20,736 probes | ~0.01 ms | ~0.03 ms |
| Shading's lookup | 8 probes × 2 bilinear reads + 8 states, a lit pixel | 1.44 M px: ~0.1 ms | 3.2 M px: ~0.5 ms |
| Images, buffers | 20,736 × 1.5 KiB; states 0.2 MiB; rays 1 MiB | 32 MiB | 32 MiB |
| Traced scene, new in shipped builds | Bistro's 1.75 M unique triangles | BLASes ~60–110 MB | Hierarchies ~45 MB (~26 B a triangle) |

- Ray costs are from the tracer's path timings in DEFECTS.md, at ~10 rays a path, scattered rays
  2.6 times dearer. The Mac's view is 3024×1890 at its default 0.75 scale. All unmeasured.
- **Budget:** on the RTX 4090, release, against `bounce_light: None` in the same view: 0.5 ms at
  1600×900 in Sponza and Bistro, 0.7 ms in Sixteen Bistros. A still frame adds at most 0.1 ms to
  the render thread.
- **Over budget**, cut in this order: 48 rays, then 768 probes a frame, then distances of 10 × 10.
  Still over, stop and report.
- Light weighing grows with the frame's lights, up to 4,096 (DEFECTS.md's row on paths' lights).

## Interfaces

gg-renderer, new `src/bounce_light.rs`, public:

```rust
/// Light that bounces off the view's models into shade: probes round the eye that trace the world.
///
/// Each probe holds the light reaching it from every way, from rays traced a few frames apart.
/// Lit shading takes it in place of the sky's diffuse light, so what's covered loses the sky it
/// can't see and gains the light round it. Only models bounce light or cover: not sprites,
/// skinned meshes or games' shaders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BounceLight {
    /// World units between neighboring probes nearest the eye; each farther cascade doubles it.
    ///
    /// 1 by default, for rooms a few meters across. Light varies no faster than this. If it isn't
    /// positive and finite, nothing bounces and none of the passes run.
    pub spacing: f32,
}
```

- `RenderData::bounce_light: Option<BounceLight>`: "Light bounced off the view's models into
  shade, and the sky's light kept off what they cover. Only a perspective frame with a sky or
  lights takes it, where something opaque draws and the renderer keeps what it traces
  ([`Settings::bounce_light`]). Probes settle over a few seconds, and follow lights and what moves
  as far behind."
- `Settings::bounce_light: bool`: "Whether frames may take bounce light. The renderer then keeps
  what rays trace through the models: the device opens with ray queries where the GPU has them,
  and without them each model mesh keeps its positions and level 0's indices on the CPU until its
  hierarchy is built. Off, a frame that asks takes none and warns `renderer.no_bounce_light` once."
- `Channel::BounceLight`, after `SpecularLight`: "The probes' light from all around, diffused and
  darkened by occlusion. Black without bounce light." It's 14 in mesh.slang, and the two
  reflection channels move to 15 and 16, because `lit` and `reflection` read every number past
  `VIEW_MODE_SPECULAR_LIGHT` as a reflection's. The tool API names channels, not numbers: gg-api's
  `ViewMode::BounceLight` maps to it, and the debug overlay's list shows "Bounce light".
- `Renderer::bounce_light_settling(&self) -> bool`: "Whether the frame two before had a probe in
  its volume with fewer than 8 updates, read back as the exposure's meter is."
- `codes.rs`: `RENDERER_NO_BOUNCE_LIGHT`.

Crate-private, in `bounce_light.rs`:

```rust
/// Probes across, up and deep in a cascade, and cascades: `PROBES` and `CASCADES` in
/// `shaders/bounce.slang`.
const PROBES: [u32; 3] = [24, 12, 24];
const CASCADES: usize = 3;

/// Where bounce light's probes are this frame: cascades round the eye, on whole cells of the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Volume {
    /// Each cascade's first cell, in its spacings from the world's origin, and its spacing.
    corners: [IVec3; CASCADES],
    spacing: f32,
}

impl Volume {
    /// The volume of `light`, whose spacing is positive and finite, round `eye` in the world.
    pub(crate) fn fit(light: BounceLight, eye: DVec3) -> Self;

    /// Its GPU form in the space of a frame whose origin is `origin`, its images at texture
    /// slots `irradiance`, `distances` and `states`.
    pub(crate) fn data(&self, origin: DVec3, irradiance: u32, distances: u32, states: u32)
        -> ProbesData;
}
```

- `ProbesData` matches `Probes` in bounce.slang field for field: each cascade's corner in the
  frame's space and spacing (`float4 corners[3]`), its slot at the corner (`uint4 wraps[3]`), the
  three images' slots, and the stored light's scale. All zeros, the default, is no bounce light.
- `FrameData` gains `probes: ProbesData` at its end, after `radiance_size`; `Frame` in mesh.slang
  likewise. Zeros outside the passes that shade lit draws and trace probes.
- bounce.slang: `float4 bounce_light(Frame* frame, float3 world, float3 normal, float3 view,
  float4 sky)`: "The light from all around reaching `world`, over π, before the exposure, in RGB,
  and the sky's share of it in A; `sky` where no cascade holds it."
- trace.slang: entry `probes_main`, in both builds of it. New `shaders/probes.slang`: `window_main`,
  `irradiance_main`, `distances_main`, `states_main`. build.rs: one `COMPUTE` entry more.
- `traced.rs` (new) takes `Queried`, `Walked`, `Hierarchy` and the gather from trace.rs.

gg-world: `Environment::bounce_light: Option<BounceLight>`, default `None`, after
`ambient_occlusion`: "Light bounced off models into shade, and the sky's light kept off what they
cover ([`BounceLight`]). `None` (default) for none. Only perspective views use it, with a sky or
lights." Reflected as `AmbientOcclusion` is, with `#[reflect(min = 0.0)]` on `spacing`. Both docs
are runtime text in the Inspector and the tool API.

gg-engine: `Extracted::bounce_light`; `PlayerSettings::global_illumination` and
`Graphics::global_illumination`, default on; the row "Global illumination"; `Settings::bounce_light`
true in main_loop.rs, false in bake.rs, whose sheets take none. gg-api: `Pass::BounceLight`,
"Bounce light: the sky lights every point whole, as without it", so a viewport can leave it out
for before and after captures.

## Tests and the end-to-end check

The Cornell boxes are the strongest check. The raster's bounce light is compared with paths traced
in the same test, not with Cycles' files. The raster's point lights cast no shadow and Cycles'
do, so their totals differ where the blocks shadow a lamp. Paths at 8 bounces less paths at 0 is
light after a bounce, which is what bounce light adds. The Cornell test already holds those paths
to Cycles at 1 and 8 bounces; at 0 they're next-event estimation alone. So no Blender run is
needed.

| Test | What it checks | Fails when |
|---|---|---|
| unit, bounce_light.rs: `a_volume_holds_its_cascades_on_the_worlds_cells` | For several eyes and origins: corners on whole cells; one world eye from two origins gives one corner; a move of a cell changes one plane of slots; `data` and the slots agree | It snaps in the frame's space, or slots move with the eye |
| GPU: `bounce_light_matches_paths_traced_in_the_cornell_box` | cornell_box_lights.txt, spacing 1/16, settled. In linear light, `Channel::BounceLight`'s mean over each of 9 regions (ceiling, back, left and right walls, floor lit and shadowed, the blocks' sides) against paths at 8 less paths at 0, 256 a pixel. Within 15% to start, tightened by what's measured | Bounce light is off (0), off by π, or one bounce only: later bounces are an estimated third or more of the box's indirect light |
| GPU: `a_covered_floor_takes_the_sky_paths_find` | A box open on one side under the graded sky, no lights. Raster against paths at 8 over the floor inside and outside | The covered floor takes the whole sky, as without bounce light |
| GPU: `bounce_light_settles_and_repeats` | Two renderers, same frames: equal pixels. After settling, frames 8 apart differ by at most 2 levels | Atomics or wall time order updates; probes flicker |
| GPU: `bounce_light_follows_the_view_without_popping` | A pan across cells of cascade 0: a fixed world region's light changes by at most 3 levels a frame, and ends within 2 of a still view's | Entering planes start dark, or slots move with the eye |
| GPU: `walked_bounce_light_matches_queried` | Beside `walked_paths_find_what_ray_queries_find`, on a GPU with both: the box's regions within 1% | Walked hits differ |
| GPU: `a_slab_through_the_probes_neither_blots_nor_leaks` | A thick slab through cascade 0, lit on one side: the dark side's light against paths | Probes in the slab aren't turned off or moved |
| GPU: the covered glossy floor | A glossy floor in the covered box: its sky reflection against paths | The specular keeps the whole sky (step 7) |
| Every existing GPU test, unchanged | `bounce_light: None` changes no pixel | The off path changed |
| gg-engine `frames` | Its environment takes bounce light; steady frames don't allocate | The traced scene or probes allocate per frame |
| `effects_that_are_off_leave_the_frame` | "Global illumination" off leaves it out | The setting is ignored |
| `every_scene_loads_and_saves_as_it_is` | Scenes write `bounce_light` | A scene lacks the field |
| `the_crossing_replays_to_its_hashes` | The crossing's new hashes | Lines other than hashes changed |

Each new test is watched failing with its step's change reverted. The 15% bound may tighten, never
loosen without asking.

**End to end:**

- Before (step 0) and after (step 10), release, RTX 4090, 1600×900: each of the 35 views and 3
  demos above, at a fixed tick, after `bounce_light_settling` reads false. A gg-looker judges them
  against the audit's bar: interiors darker than the open, shade lit warm, no blotches, leaks,
  flicker or bands at cascades' seams. Views that don't adopt match before and after.
- Timing: alternating pairs, the run's mean GPU time and the render thread's p50, in Sponza's Walk,
  Bistro, Sixteen Bistros and the Cornell box, against the budget.
- The AMD iGPU's compile-only ISA check of the changed shaders. No run there without asking.

## Steps

Each step is one commit and leaves the gates green.

0. **Baseline** (no commit): `cargo gg gates` on 94861f08; the before captures; release timings.
1. **The traced scene stands apart from the path tracer** (structural). `traced.rs` takes the
   gather, hierarchies, BLASes and tables; trace.rs reads it. Check: the path-tracing GPU tests
   pass unchanged.
2. **The traced scene gathers only what changed** (behavioral, CPU only). Gathers on change; `write`
   reuses its vector. Check: images unchanged; a unit test counts no gather in still frames.
3. **`Settings::bounce_light`** (behavioral). The device opens with ray queries where it has them;
   walked devices keep sources. gg-engine turns it on. Check: a headless run without `dev` starts
   with ray queries on the RTX 4090; the gates.
4. **Probes in one cascade** (behavioral). `BounceLight`, `RenderData::bounce_light`, the volume at
   cascade 0, `Carried`'s images, the window, rays and blends, the lookup in shading, AO where
   bounce light lights, `Channel::BounceLight`, the warning. Tests: the unit test, the Cornell box,
   the covered floor, settling, walked against queried.
5. **Probes out of walls and off in empty air** (behavioral). States, relocation, the window's
   order. Test: the slab; the Cornell bound tightened.
6. **Cascades that follow the eye** (behavioral). Three cascades, wrapped slots, entering probes
   seeded from the next cascade, fades between cascades and into the sky. Test: the pan.
7. **The sky's specular kept off covered surfaces** (behavioral). The sky's share in A scales
   `sky_light`'s specular, taps and split sum alike. Test: the covered glossy floor.
8. **The environment's field and the player's setting** (behavioral). gg-world's field; gg-engine's
   mapping, setting, presets and row; `Pass::BounceLight`; `bounce_light: None` in the 30 scenes;
   frames.rs; `GG_UPDATE_REFERENCES=1 cargo test -p showcase`, checking that only hash lines of
   crossing.recording moved.
9. **Captures wait for settling** (behavioral). `bounce_light_settling` counts as loading. Check: a
   capture right after `gg scene open` of Sponza matches one taken 10 s later within 2 levels.
10. **Scenes** (scene). The adopters' spacing and exposure by captures and a gg-looker; timing.
11. **Docs.** ARCHITECTURE.md: a Bounce light row in the passes table; Light's bullets, its fog line
    on surfaces keeping the whole sky, and the tracer's "Only builds with `dev` trace". PLAN.md: a
    Done line; the AO row loses its covered surfaces; the fog row gains its ambient from probes; the
    ray-traced GI row says per pixel. DEFECTS.md: leaks, lag, the Mac's cost, the gather's ceiling.
    showcase-aaa.md's item 5. This plan's progress.

## Files the build touches

| Step | Files |
|---|---|
| 1 | `crates/gg-renderer/src/trace.rs`, `src/traced.rs` (new), `src/lib.rs`, `src/frame.rs`, `src/frame/record.rs`, `src/passes.rs` |
| 2 | `src/traced.rs`, `src/mesh.rs` |
| 3 | `src/data.rs`, `src/lib.rs`, `src/passes.rs`, `src/vulkan.rs`; `crates/gg-engine/src/main_loop.rs`, `bake.rs`; `tests/gpu.rs` (its `Settings` literals) |
| 4 | `src/bounce_light.rs` (new), `src/data.rs`, `src/lib.rs`, `src/codes.rs`, `src/frame.rs`, `frame/carried.rs`, `frame/plan.rs`, `frame/record.rs`, `frame/decide.rs` (test literal), `src/kept_view.rs`, `src/view_mode.rs`, `src/mesh/draw.rs`, `shaders/mesh.slang`, `shaders/shading.slang`, `shaders/visibility.slang`, `shaders/model.slang`, `shaders/sprite.slang`, `shaders/trace.slang`, `shaders/bounce.slang` (new), `shaders/probes.slang` (new), `build.rs`, `tests/gpu.rs`; `crates/gg-engine/src/render_thread.rs`, `bake.rs` (`bounce_light: None`), `api/mod.rs`, `debug_overlays/state.rs`; `crates/gg-api/src/lib.rs` (`ViewMode::BounceLight`) |
| 5–7 | `src/bounce_light.rs`, `shaders/probes.slang`, `shaders/bounce.slang`, `shaders/trace.slang`, `shaders/shading.slang` (7), `tests/gpu.rs` |
| 8 | `crates/gg-world/src/environment.rs`, `renderer_components.rs`; `crates/gg-engine/src/layer/frame.rs`, `render_thread.rs`, `player_settings.rs`, `front_end/rows.rs`, `api/mod.rs`, `tests/frames.rs`; `crates/gg-api/src/lib.rs`; 27 `games/showcase/scenes/*.ron`, `games/{fps,rts,tps}/scenes/main.ron`; `games/showcase/tests/references/crossing.recording` |
| 9 | `crates/gg-engine` (the loading count, beside glyphs'), `crates/gg-renderer/src/lib.rs` |
| 10 | the adopters' scenes |
| 11 | `ARCHITECTURE.md`, `docs/PLAN.md`, `docs/DEFECTS.md`, `plans/showcase-aaa.md`, `plans/bounce-light.md` |

Other planners share this checkout. Their builds may touch shading.slang, `frame/plan.rs`,
`frame/record.rs` and crossing.recording: merge by `git apply --3way`, and never merge the
recording by hand.

## Risks, rollback and what changes

- **The Mac's cost.** Walked at 512 probes, estimated at ~1 ms more a frame in Sponza and ~2.6 ms in
  Bistro, whose frame takes 5.2 ms now. Upgrades, if a profile asks: 4-wide nodes (DEFECTS.md's
  row on walks), pacing by time. The Mac run is yours.
- **Memory in shipped 3D games:** BLASes or hierarchies of every model mesh, ~45–110 MB in Bistro,
  plus 32 MiB of probes. A frame without bounce light builds none, but sources and ray queries are
  held from start (question 2).
- **Hitches** as a large mesh first builds: one mesh a frame at least, Bistro's largest ~18 ms on a
  Mac. Upgrade: hierarchies built on the job system's threads, or cooked into packages.
- **DDGI's artifacts:** leaks through thin single-sided walls, blotches where probes sit in
  geometry, lag behind moving lights. The slab and pan tests bound them; the gg-looker checks the
  scenes; DEFECTS.md takes what's left.
- **Exposure:** adopting scenes darken indoors and need their exposure retuned. Players with the
  setting off see the sky's flat light under that exposure, brighter indoors.
- **Emission and adapting exposure** (question 3): emitters' bounce follows the exposure.
- **AMD's iGPU** miscompiles an address read through an address. `bounce_light` reads only the
  frame's fields and bindless images, none through an address; the compile-only ISA check of the
  new shaders isn't done.
- **lavapipe:** bounds are set on the RTX 4090; run the new tests in gg-ci's image before pushing.
- **Rollback:** revert in reverse. Reverting step 8 removes the field and the scenes'
  `bounce_light: None` together. A scene that writes `bounce_light` doesn't load in an engine
  without it (`reflect.no_field`); one without it loads (default `None`).
- **Observable changes:**
  - Public: `BounceLight`, `RenderData::bounce_light`, `Settings::bounce_light`,
    `Channel::BounceLight`, `Renderer::bounce_light_settling`, a reflected `Environment` field,
    `PlayerSettings::global_illumination`, gg-api's `Pass::BounceLight`. Every literal of those
    structs must name the new fields.
  - The frame's data grows at its end; games' shaders that read a prefix keep working.
  - Shipped builds open with ray queries and keep mesh sources on walked devices.
  - All 30 scenes with an environment write `bounce_light: None`; the crossing's hashes move.
  - AO runs in sky-less scenes that adopt bounce light, such as Night.
  - Frames with bounce light make its passes and images, shown by `--view-mode`.
  - The adopters' look, and GPU time as budgeted.
- **Deferred:** the fog's ambient from the probes, orthographic views, games' shaders reading
  probes, probes drawn as an overlay, screen-space bounce for contact, pacing by time, the volume
  saved for weak GPUs, gathering only moving instances, hierarchies off the render thread.

## Not verified while planning

- The gates' baseline at 94861f08; step 0 runs them.
- Every cost: estimated from the tracer's path timings, not from incoherent probe rays. Step 4
  measures the rays on the RTX 4090. If they cost more than 3 times the estimate, the budget and
  maybe the pick (option B as a cheaper first step) need your decision.
- The number of probes on in each scene (estimated 6,000 in Sponza), which sets settling time.
- BLAS and hierarchy memory per triangle, and whether lavapipe has ray queries.
- Whether 15% holds in the Cornell box at a spacing of 1/16: DDGI's corners darken and leak there.
- That the 10 MiB of a ray-query device is the only cost of opening with them in shipped builds.
- How the other planners' builds change shading.slang and the frame files.
