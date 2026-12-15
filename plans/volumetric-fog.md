# Volumetric fog: item 5's second part

Status: approved as written (2026-12-15); built, as Progress and decisions says.

## Goal

Fog that takes the sun's shadows, so shafts of light show through gaps, and that lamps light, so
they glow in it. The audit found that fog has no sun shafts ([showcase-aaa.md](showcase-aaa.md)'s
item 5). PLAN.md defers it as "Volumetric fog, lit and shadowed in froxels".

## What the engine does now

- **Height fog** ([fog.rs](../crates/gg-renderer/src/fog.rs),
  [fog.slang](../crates/gg-renderer/shaders/fog.slang)) has a closed form along each pixel's ray.
  - Every point of the ray gets the same light: the sky's irradiance the way the eye looks, and the
    sun's by Henyey-Greenstein's phase.
  - It takes no shadows and no point or spot lights. So light goes through walls: Sponza's fog view
    sets `sun: 0.4` to stand in for its courtyard's shade.
  - `fogging.slang` fogs what's opaque from depth after shading. Blended draws call `fog_at`: models
    per fragment; sprites, particles, text, circles and panels at their quads' corners.
  - `fog_through` in gpu.rs integrates the same fog on the CPU, and
    `fog_dims_and_lights_as_its_integral_says` holds the shaders to it.
- **Shadows:** one directional light casts them, in four cascades, read by `shadowed` in
  shading.slang. The cache keeps the tiles inside the view's outline (`Cascades::needed`), not only
  where depth lands. So a point in the air reads tiles that the cache keeps.
- **Lights:** binned into 16×9×24 clusters, out to the farthest light's reach. `cluster(frame,
  world)` finds any point's cluster.
- **3D images:** gg-gpu has none. Storage images are 2D or cubes, and textures are at most 8,192
  texels a side. The atmosphere's aerial perspective, 32×32×32 froxels, lies in a 2D image with its
  slices side by side, and `aerial.slang` blends two slices by hand.
- **Scenes with fog:** Sponza (both fog views), Welcome, Interface and World. The sandbox and Shards
  have none.

## Open questions (my pick first)

1. **On by default:** `Fog::volume` is 64 units unless a scene sets it. Fog that lights through
   walls looks wrong, so the default should be the right look. The other choice is off by default,
   as reflections are, which keeps today's look until a scene asks.
2. **Which lights:** the sun, shadowed, and every clustered point and spot light, unshadowed. Point
   and spot lights cast no shadows anywhere in the engine. The other choice is the sun only, which
   leaves lamps without glows.
3. **A player setting**, "Volumetric fog" under Lighting, off in the Performance preset. Off shows
   today's fog. The other choice is none, as for fog itself.
4. **One grid size:** froxels of 16×16 pixels at the drawn size, 64 slices deep, Unreal's defaults
   (`r.VolumetricFog.GridPixelSize`, `GridSizeZ`). No quality levels until a look needs them.
5. **Perspective views only.** Orthographic views keep the closed form, as they do without ambient
   occlusion and reflections. Isometric scenes have no fog today.

## Options

| Option | How | Trade-offs | Pick |
|---|---|---|---|
| A. Froxels in 3D images | A volume that fits the view: light each froxel, sum the slices front to back, and sample the sums | The standard solution: Wronski (2014), Hillaire (2015), Unreal, HDRP and Godot 4. Costs per froxel, not per pixel. Blended draws read the same volume. Needs 3D images in gg-gpu. Shafts blur to a froxel's size | Yes |
| B. Froxels in buffers, or slices side by side in a 2D image | As A | No gg-gpu change, and buffers could run on the compute queue. Every reader filters between 8 froxels by hand. A 2D image of 64 slices outgrows 8,192 texels past 2,048 pixels across, and filtering bleeds between slices | No |
| C. A ray march per pixel | Half-size march through the shadow map, upsampled by depth | Sharper shafts. Costs pixels times steps. Blended draws get nothing. A lamp costs a loop each step | No |
| D. A radial blur | Blur bright pixels away from the sun's place on screen | Cheap. Only with the sun in view; no lamps; not physical | No |

## Design

Three passes on the graphics queue, after the shadows and clusters, then today's fog pass:

1. **`fog volume light`**, a thread a froxel.
   - The froxel's point, jittered within it each frame.
   - The fog's density there, from the height fog's formula: none nearer than `start`.
   - The light it scatters toward the eye: the ambient light as now, the sun's times its phase and
     `shadowed` (with no normal offset), and each of its cluster's lights times its phase.
   - Blended a tenth into last frame's volume, reprojected (Unreal's weight).
2. **`fog volume integrate`**, a thread a column of froxels. From front to back, it sums the light
   scattered toward the eye and the share let through, to each slice's far side. It uses Hillaire's
   energy-conserving step, (S − S·e^(−σd)) / σ.
3. **`fog`**, today's pass.
   - It samples the sums at each pixel's distance. Past the volume, it adds the closed form from the
     volume's far side, dimmed by what the volume lets through. The sky's pixels go endlessly.
   - `fog_at` samples the same way, so blended draws match what's behind them.
   - The opacity's floor applies to the whole ray. The scattered light is scaled by
     (1 − max(T, least)) / (1 − T), which matches the closed form where the light is uniform.

The slices thicken exponentially with distance, as the clusters' do, so near shafts stay sharp.

The volumes are 3D storage images, kept from frame to frame like the AO's history:

| Images | Froxels at 1600×900 | At 3840×2160 |
|---|---|---|
| Scattered light: this frame's and the last's. Sums: one | 100×57×64, 365,000 | 240×135×64, 2.1 million |
| Memory, RGBA16F, all three | 8.8 MB | 50 MB |

## Interfaces

gg-gpu, `storage.rs`:

```rust
impl StorageImage {
    /// A 3D image of `size` texels across, down and deep, with one level.
    ///
    /// Compute passes write it as a `RWTexture3D` through its storage slot. Shaders sample it as a
    /// `Texture3D` through its texture slot, filtered between slices.
    ///
    /// # Panics
    ///
    /// - A side is 0 or more than the device's `maxImageDimension3D`.
    pub fn volume(device: &Arc<Device>, size: [u32; 3], name: &str) -> Result<Self>;
}
```

gg-renderer, `Fog`:

```rust
    /// How far from the eye the fog takes the sun's shadows and the frame's lights, in world units.
    /// 64 by default.
    ///
    /// Past it, and in an orthographic view, every point is lit alike, as if nothing shadowed it.
    /// 0 for nowhere, which costs nothing.
    pub volume: f32,
```

- `sun`'s doc changes: less stands in for the shadows the fog doesn't take past `volume`.
- `FogData` and `Fog` in `mesh.slang` gain the sums' texture, the volume's reach and where a point
  falls among the froxels.
- Passes that draw what blends sample the sums, as they sample the sky's light.

gg-engine: `PlayerSettings::volumetric_fog` and `Graphics::volumetric_fog`, both `bool`. `limit`
sets the fog's `volume` to 0 when the setting is off. The settings row reads "Volumetric fog", with
the help text "Lets light shafts and lamps show in fog. Off is faster."

## Tests and the end-to-end check

| Test | What it checks | Fails when |
|---|---|---|
| gg-gpu: `a_volume_samples_between_its_slices` | A compute pass writes each slice's index; a sample halfway between slices 2 and 3 reads 2.5 | The image or its view isn't 3D |
| `fog_dims_and_lights_as_its_integral_says`, run with a volume too | The unshadowed volume matches `fog_through`'s integral, opaque and sky, within a tolerance set in step 2 | The integration, the slices or the hand-off to the closed form is wrong |
| `fog_takes_the_suns_shadows` | A sun behind a wall with a slot, fog, a dark backdrop. The air in the slot's shaft is brighter than the air in the wall's shade. With `volume` 0 they're alike | The light pass skips `shadowed` |
| `lamps_light_the_fog_round_them` | A point light in fog in the dark: the air near it is brighter than the air far away | The light pass skips the cluster's lights |
| `a_sprite_fogs_as_what_is_behind_it` | A sprite at a wall's depth fogs within a few levels of the wall | `fog_at` doesn't read the volume |
| `volumetric_fog_settles_in_a_still_view` | After 32 frames of a still view, frames differ by at most a level | The history doesn't converge |

- Unit tests: `fog_reflects_whole` and the non-finite test take `volume`. The settings' tests check
  that Performance turns it off and that `limit` sets `volume` to 0.
- `every_scene_loads_and_saves_as_it_is`, and the `frames` test: steady frames still don't allocate.
- **Hashes:** the crossing's recording changes while welcome.ron and interface.ron run, because the
  hash reads every reflected field. The sandbox, Shards and gg-sim references have no fog.
- **End to end:**
  - Sponza's fog view with `sun` at 1 and a volume: shafts through the arcades and the courtyard in
    shade. Captures before and after, judged by a gg-looker against the audit's bar.
  - Night: fog round its lamps, if it reads well.
  - Release build, RTX 4090: GPU time with and without the volume, alternating pairs, on Sponza's
    fog view. Budget: 0.3 ms more at 1600×900, 1 ms more at 3840×2160.

## Steps

Each step is one commit and leaves the gates green.

1. **3D images** (gg-gpu, structural): `StorageImage::volume` and its test.
2. **The volume** (behavioral): the light and integrate passes with the sun and sky only, no jitter
   or history; the fog pass and `fog_at` read it; `Fog::volume`. Every scene with fog writes
   `volume: 0.0`, so none changes look yet. Tests: the integral, the shadows, the sprite.
3. **Lamps:** the cluster's lights light the fog. Test: the lamps.
4. **Jitter and history**, so slices don't band and shafts don't step. Test: settling. Check that a
   kept view keeps it.
5. **The player setting** and the presets.
6. **Scenes:** Sponza's fog view, Night, and the other fog scenes where captures show a gain.
   Timing as above.
7. **Docs:** ARCHITECTURE.md's Light and its passes table; PLAN.md's deferred fog row keeps local
   fog volumes and drifting fog; showcase-aaa.md's item 5.

## Risks, rollback and what changes

- **3D images on every platform.** Vulkan guarantees 3D images of 256 texels a side, which 16-pixel
  froxels fill at 4,096 pixels across. Past a device's limit, froxels widen. lavapipe in CI and
  KosmicKrisp on a Mac haven't run 3D storage images here yet: step 1's test runs on CI, and the Mac
  run is yours.
- **Bindless aliasing.** Only the fog's shaders see the texture binding as `Texture3D` and the
  storage binding as `RWTexture3D`, as cubes already share the texture binding. The storage binding
  shared so is new.
- **Ghosting.** A moving caster's shaft trails for about 10 frames, at a tenth a frame. History
  outside the last frame's volume is dropped.
- **Soft shafts and leaks.** A gap narrower than a froxel shows a dim shaft or none.
- **AMD's iGPU.** slangc reads a struct through an address one field at a time, which its driver
  miscompiles. The new shaders read the frame as the old ones do, and get the compile-only check.
  No run on the iGPU without asking.
- **Rollback:** revert the steps in reverse order. A scene that writes `volume` won't load once
  step 2 is reverted, so scene steps revert first.
- **Observable changes:**
  - A public field, on by default, so a game's fog takes shadows and lamps once it updates.
  - A player setting, saved in settings.ron; files without it read it as on.
  - 9 to 50 MB of GPU memory while fog shows in a perspective view.
  - The crossing's hashes.
- **Deferred:** local fog volumes, fog that drifts (noise), a scattering scale per light, quality
  levels, orthographic views, and the compute queue.

## Progress and decisions (2026-12-15)

Steps 1 to 7 are done. In step 6, Sponza's fog view takes the volume, and the showcase's
`volumetrics.ron` shows it.

- **Changed from the plan:**
  - The settling test holds still frames within 3 levels, not 1. Where a shaft's edge runs along
    the view, frames still differ by 2 to 3 levels after 32 frames at Unreal's blend. Without
    history they differ by 20.
  - Each froxel turns the frame's jitter by its own hash (Cranley-Patterson rotation). With one
    jitter for all froxels, frames differed by 9 levels there.
  - A frame with no history samples froxels' middles, so a single frame is deterministic.
  - Lamps need the fog's color times the exposure, so `Fog` in `mesh.slang` gained `scattered`.
  - The view's first pass uploads the frame's data before the volume exists. So the fog pass
    uploads a copy with the sums' slot, which the fog pass and what blends read.
  - The fps demo has fog too: it writes `volume: 0.0`.
  - The shader contract lets a game's shader sample `Texture3D volumes[]`, because `fog.slang`,
    which blending shaders may fog by, reads the sums there.
- **Scenes, judged by a gg-looker from before and after captures:**
  - Sponza's fog view: the volume with `sun` 1. Against the closed form with `sun` 1, the volume
    darkens the air by ~10 levels on average, up to 49, nearly everywhere alike. No shafts show:
    the view doesn't look toward the sun, so the sun's lobe is weak, and the sky's light, which
    the volume doesn't shadow, lights shaded air as much as lit. Thinner, taller fogs (densities
    0.12 and 0.06, falloffs 0.25 and 0.1) showed none.
  - Night: a lamp-lit fog gave the 2,500 cd lamp a convincing halo, but hid the materials the view
    is about, and its 40 cd lamps barely tinted it. Night stays clear.
  - Welcome and Interface lose a little of their sun's glow (their `sun` 30 doesn't scale the sun
    inside the volume), and World, the fps demo and Sponza's low fog show no change. They keep
    `volume: 0.0`.
- **`volumetrics.ron`**, asked for in place of a Sponza view: Sponza at night, a moon 63° up
  down the courtyard, four fire bowls of 45 cd, fog of density 0.14 and `luminance` 0.1.
  - Its sky is the clear color. Sponza's image sky has a sun 48° up that takes the
    directional light's place, and any sky lights shaded fog as much as lit.
  - Seen side-on, a beam scatters about a sixth of what its lit floor does at density 0.25. So
    beams through the galleries' arches stay faint, and the view looks toward the moon.
  - A gg-looker found no banding, froxel blocks or fog flicker. It found the shaft a flat wedge,
    without the arches' shadows in it.
  - The volume costs it ~0.06 ms a frame at 1600×900: ~1,900 fps against ~2,160 without.
- **Timing** (RTX 4090, release, headless, 3 alternating pairs, the run's mean GPU time, 4 s of
  Welcome first): 0.692 to 0.752 ms at 1600×900; 2.452 to 2.628 ms at 3840×2160, about 0.23 ms
  on Sponza's frames alone. Within the budget.
- **Verified:** the GPU tests on the RTX 4090 and on lavapipe in CI's Linux image.
- **Not done:** the AMD iGPU's compile-only ISA check, and a run on a Mac.
- **Follow-ups:** the sky's light occluded in the fog, without which indoor shafts stay faint.
