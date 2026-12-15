# Glow, light and particles in 2D: item 5's first part

Status: done (2026-12-15), with the picks below. What was done and decided is at the end.

## Goal

The audit found that 2D bullets, lava, fire and sparks don't glow or light what's near, and that
particles look like hard discs ([showcase-aaa.md](showcase-aaa.md)'s item 5). Make the showcase's
2D effects glow and light their surroundings, as AAA 2D games do.

## What the engine does already

Measured in the release build on Bullets at 1600x900, headless, with edits made by
`gg apply --play`:

- **Glow works.** An `Environment` blooms a 2D view as it blooms a 3D one. Sprites, circles and
  particles take colors past 1. With bloom at 0.15 and bullets at 2 to 4 times white, every bullet
  glows.
- **Tonemapping changes 2D art.** No 2D action scene has an Environment, so none is tonemapped.
  - Under PBR Neutral, a color below 0.08 falls to about 6.25x²: the clear color 0.02 shows as
    0.0025. Brighter colors lose 0.04: the walls go from 129 to 116 in sRGB.
  - Under `Tonemapper::None`, authored colors stay exact. Colors past 1 clip to white-hot cores
    with colored halos, so a pink bullet at 4 times white reads white with a pink glow.
- **Light works.** A `lit` backdrop under a directional light along -Z shows its colors at about
  0.81 of themselves, at EV 15 and 100,000 lux. Point lights on the boss and the ship pool their
  colors round them.
- **500 point lights are cheap.** 500 still point lights of range 2 over the lit backdrop took the
  run's mean GPU time from 0.073 ms to 0.191 ms, in two alternating pairs. That's about 0.18 ms
  once all 500 were in. A frame keeps at most 4,096 lights.
- **Particles are soft already.** The disc falls off as (1 − r²)², and additive blending with
  colors past 1 exists. Only Climb's dust is in a 2D view.
  - In Night, sparks show as round specks: they lack streaks.
  - Night's fire shows a flat edge where it crosses the floor: it lacks soft particles.

So most of the 2D part of item 5 is scene work. The engine lacks three things:

1. Bullets can't light: `BulletEmitter2D` spawns a `Circle` or `Sprite` and nothing else.
2. Particles can't streak along their motion.
3. Particles can't fade where they meet an opaque surface. In 2D only cut sprites write depth, so
   this helps 3D views only.

## Open questions (my pick first)

1. **2D scenes' tonemapper:** `None`, which keeps authored colors and clips hot cores to white. PBR
   Neutral darkens dark art. A tonemapper that's the identity below 1 and rolls off above would
   keep both. It's worth adding only if clipped hues look wrong in the scenes.
2. **Per-bullet lights:** an opt-in field. The other choice is glow alone, which can't light the
   floor round a bullet.
3. **Soft particles:** defer, as a DEFECTS.md row.
   - They need depth sampled during the pass that tests against it. gg-gpu's graph has no use for
     a read-only depth attachment that's also sampled, and bindless slots are written for
     `SHADER_READ_ONLY_OPTIMAL`. A copy of the depth before the blended draws would work instead.
   - Only 3D views would gain.

## Options

| Option | What it adds | Cost | Pick |
|---|---|---|---|
| A. Scenes only | Environments, colors past 1, lit backdrops, `Light`s on bosses, ships and lamps; scripts give shells and cannon balls lights | No engine change. Bullets glow but don't light | Yes, as steps 1 and 2 |
| B. Bullet lights | `BulletEmitter2D::light` | A small gg-sim change; about 0.2 ms of GPU per 500 lit bullets | Yes |
| C. Streaks | `ParticleEmitter::stretch` | A change to `particles.slang`'s vertex shader | Yes, after B |
| D. Soft particles | A fade by depth where particles meet surfaces | gg-gpu graph work or a depth copy; 3D only | Defer |

## Interfaces

gg-sim, `physics/dim2/bullet.rs`:

```rust
pub struct BulletEmitter2D {
    // ...existing fields...
    /// The light each of its bullets carries, as a `Light` on the bullet's entity: none (default)
    /// for none. A point light of short range lights the lit sprites round a bullet. A frame keeps
    /// at most 4,096 lights.
    pub light: Option<Light>,
}
```

gg-sim, `particles.rs`, and gg-renderer's `Emission` alike:

```rust
pub struct ParticleEmitter {
    // ...existing fields...
    /// Seconds of motion each particle's length spans, along its velocity as seen: 0 (default) for
    /// none. Sparks and rain streak. A stretched particle faces its motion and doesn't spin.
    #[reflect(min = 0.0)]
    pub stretch: f32,
}
```

- `GpuLook` and `Look` in `shaders/particle.slang` take `stretch` in place of `unused`, so a look
  stays the same size.
- Both fields are reflected, so they show in the Inspector, the tool API and Luau.

## Tests and the end-to-end check

- **Bullet lights:** a test in `bullet/tests.rs` that an emitter's light goes with each bullet it
  fires, and that an emitter without one fires bullets with no `Light`. It fails if `fire` ignores
  the field.
- **Streaks:** a GPU test beside `particles_match_their_reference`. A particle moving along +X with
  a stretch draws wider than it's tall, by the length the stretch gives. One without a stretch draws
  round. It fails with the vertex shader's change reverted.
- **Scenes:** `every_scene_loads_and_saves_as_it_is`, and before and after captures of each scene
  changed.
- **Hashes:** two references change, because the hash reads every reflected field (Decisions,
  below). gg-sim's barrage holds bullet emitters. The crossing's recording starts in the welcome
  scene, whose motes are particle emitters. The sandbox and Shards hold neither.
- **End to end:** Bullets and Horde in the release build at 1600x900. Frame and GPU times before and
  after, alternating runs, should add at most 0.3 ms of GPU time. A gg-looker reads the captures
  against the audit's bar. Night's sparks streak.

## Steps

Each step is one commit and leaves the gates green.

1. **Scenes glow.** 2D scenes get an Environment: tonemapper `None`, antialiasing `None`, no
   ambient occlusion, bloom about 0.1. Bullets, shells, blast flashes, lava, torches and glow
   sprites get colors past 1. The targets are Bullets, Horde, Artillery, Rewind, Caves and Climb,
   and the glow sprites in Sprites, Tweens and Platforms. Fortress's and Fields' fire and lava, once
   their colors are read. Pixel-art scenes keep bloom lower, because bloom's lerp softens every
   edge by its share.
2. **Scenes light.** Lit backdrops and grounds under a directional light along -Z. Point lights on
   Bullets' boss and ship, Horde's hero, and Artillery's blast flashes (`shell.luau`). Caves keeps
   its tile light.
3. **Bullets light** (engine): `BulletEmitter2D::light`, its test, and Bullets and Horde using it.
   Timed as the end-to-end check says.
4. **Particles streak** (engine): `ParticleEmitter::stretch`, its GPU test, and Night's sparks and
   embers using it.
5. **Docs:** a DEFECTS.md row for soft particles, and item 5 of showcase-aaa.md updated.

## Risks, rollback and what changes

- **The light cap.** Past 4,096 lights, a frame keeps those nearest the view. In a 2D view nearly
  all are as near, so which bullets light could change frame to frame. Each emitter's `most` caps
  its bullets; Bullets has about 500.
- **Lit sprites need a base light.** A lit sprite shows its own color only where the frame has no
  lights at all. Once a point light exists, a lit backdrop without a directional light goes black
  outside its pools. Step 2 gives each lit scene a directional light.
- **Units.** 2D lights are in candela and lux. At EV 15, a point light 1.5 units above the backdrop
  needs about 1.5 million candela to double the light at its middle. Awkward, but it works.
- **Rollback:** revert a step's commit. Scenes are data, and both fields default to off.
- **Observable changes:** two new public fields; the 2D scenes look different; Bullets costs about
  0.2 ms more of the GPU.
- **Not checked yet:** other GPUs.

## Done

| Step | What changed |
|---|---|
| 1. Glow | An Environment (no tonemapping, antialiasing or AO) with bloom: Bullets 0.15, Horde and Artillery 0.1, Rewind, Caves and Climb 0.08, Platforms, Sprites and Tweens 0.06. Colors past 1 on bullets, Horde's aura and blades, shells and flashes (`mortar.luau`, `shell.luau`), cannon balls (`cannon.luau`), Climb's goal and afterimages, the glow sprites and Platforms' sun |
| 2. Light | Lit Bullets backdrop, Horde ground and a new Artillery backdrop under a 123,500 lux light along -Z; point lights on the boss, ship and hero; each blast's flash carries a light that fades with it (`flash.luau`) |
| 3. Bullet lights | `BulletEmitter2D::light`; Bullets lights its aimed fans, ring and ship's shots, Horde the hero's shots |
| 4. Streaks | `ParticleEmitter::stretch` and `Emission::stretch`; Night's sparks (0.05 s, 0.06 s) and embers (0.04 s) |
| 5. Docs | showcase-aaa.md's item 5. Soft particles stay in PLAN.md's deferred particle row, their one home, so no DEFECTS row |

Decisions:

- **Colors past 1 raise the dominant channel only**, to 2.5 to 4.5, keeping the rest near their
  values. Clipped cores keep their hue, and the halo carries the color.
- **A lit sprite's color is (c - 0.01) / 0.96**, so it shows its old color c under the base light.
  Head-on, glTF's BRDF at roughness 1 gives 0.96c (diffuse less Fresnel's 0.04) plus 0.01 of
  sheen. Pools stay proportional to c.
- **Scenes write `tonemapper: r#None`**: RON writes a variant named `None` as a raw identifier.
- **The barrage's hash reference changed** (`0x6131…702b` to `0x3400…54d7`): the hash reads every
  reflected field, and the emitter has one more. With its emitters despawned after 256 ticks, the
  barrage hashes `0x4b3c25507b0401d4` with 230 bullets before and after the change.
- **The crossing's recording changed only while the welcome scene runs**: lines 9 to 233, the
  content half of each hash. The layout halves, and all 2,203 hash lines from `interface.ron` on,
  are as before.
- **Scripts can't set `Light.range`** (`reflect.wrong_kind`: an `Option<f32>`), so a flash's light
  has no range.
- **Fortress and Fields stay as they were**: their lava and fire are sheet cells under the map's one
  color.
- **The ship's dimming in captures is its hit blink** (`tally.luau`: alpha 0.3 for 2 of every 4
  ticks for 16 ticks a hit), not rendering.

Rejected:

- Bullets at about 4 times white on every channel: cores clip to white, and the patterns lose the
  colors that tell them apart.
- A light on every bullet in Bullets: 500 lights wash the backdrop out and blow the boss's area to
  white. The spiral and petals glow without lights.
- Horde's hero light at 20 million candela: a pale disc over the aura. It's 8 million.

Measured in release on Bullets and Horde at 1600x900, two alternating pairs each: GPU time from
0.024 to 0.162 ms (Bullets) and 0.073 to 0.200 ms (Horde).
