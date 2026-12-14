# Path tracer port

Status: approved as written (2026-12-13), with the open questions' recommendations. Steps 0 to 11,
the final check, lavapipe's GPU tests and the merge with main are done; see Progress.

## Goal

Bring the tracer features of `ad79af2d` (branch `tracer-wip`, local only) onto main. Each feature is
one commit and works on both of main's scenes: ray queries (`Queried`) and walked hierarchies
(`Walked`). Each commit leaves the gates at least as green as main's baseline.

No git merge: the trial merge has 52 conflict hunks in 20 files. Each step re-applies one feature by
hand onto main's structure, from `git show ad79af2d:<path>`. `tracer-wip` stays as it is.

The port keeps every choice `ad79af2d` made and measured: κ = 1, `FAINT` 0.01, 64 texels a sky
face, micromaps at level 5, and the rest. It re-decides only what main's walker changes (D1 to D5).

## Baseline: main at 4cb1a328, RTX 4090

- Four GPU tests fail. Step 0 fixes the walked pair below. Both runs of
  `kept_shadows_are_drawn_afresh_when_all_may_have_changed` are the shadow cache's, outside this
  plan.
- clippy fails on dead code at `crates/gg-engine/src/system.rs:136`, `:172` and
  `system/nvml.rs:46`. The session that started this one reported it; I didn't re-run it.

### Why the walked pair fails (verified here)

- `path_traced_tints_show_as_the_rasters walking hierarchies` and
  `emissive_draws_add_to_their_emission_when_drawn_and_traced walking hierarchies` fail with every
  square black. Their queried and meshlet runs pass.
- Cause: on a GPU with a transfer queue, a mesh's hierarchy is ready a frame after its first trace
  (`Hierarchy::ready`). `Walked::gather` leaves its instances out of that frame, but the frame's
  paths still count.
- These are the only traced tests that ask for 4 paths, Pace's `FIRST`. So their first frame
  finishes the image over an empty scene.
- Check: at 8 paths both pass (a scratch edit, reverted).
- It's a defect, not a test fault: `Renderer::path_traced()` reports every path taken for an image
  missing instances. `BUILD_TIME` spreads a large scene's builds over frames, so Bistro hits it on
  any GPU at few paths.
- CI can't see it: lavapipe has no transfer queue.

## What ad79af2d holds

| Feature | Its parts | Step |
|---|---|---|
| Lights' shadow rays | Out-of-range lights skipped; faint ones traced by chance (`FAINT`) | 3 |
| Glass and blends in paths | `Material.transmission`, `BLENDED`, `passed`, `visibility`, a third lobe, blended instances traced, exact copies once | 4, 5 |
| The sky by MIS | `sky_main`, `sky_direction`, `sky_reaching`, `bounce_density`, `cube_point` | 6 |
| Emitters by a light tree, by MIS | `emitter_tree.slang`, `emitters_main`, `glow_reaching`, `hit_weight`, `glow_chance` | 7 |
| Firefly reweighting | `Fireflies`, `fireflies_main`, the cascades | 8 |
| Opacity micromaps | gg-gpu's builds, `opacity.slang`, `Settings::micromaps`, `gpu.no_micromaps` | 9, 10 |
| Glass in the raster | `model_glass.slang`, through pipelines, glass batched in the GPU scene | 11 (open question 1) |
| A paths-a-frame budget | `per_frame`, `frame.dev`'s `traced_frame` and `capturing` | Dropped (D4) |
| Tests | About 1,000 lines of gg-renderer's GPU tests, 327 of gg-gpu's | With their steps |
| `plans/*.md` | Ten plans, with their measurements | Stay on `tracer-wip` (open question 4) |

## Decisions

### D1. Shadow rays through glass on the walk

| Option | For | Against |
|---|---|---|
| A. `visibility` beside `unoccluded`, a third `IScene` method | `unoccluded` untouched | Two shadow queries to keep in step; no caller wants the `bool` once glass exists |
| **B. `visibility` replaces `unoccluded`** | One shadow query | None found: see below |
| C. Visibility by repeated `nearest` from each crossing | No new walk code | A whole walk per pane, and an offset at each |

Pick B, with the walk generic over its mode.

- Every shadow ray wants color once glass and blends exist. Where nothing is tested, the first
  triangle found ends either query, so they cost the same. Queried's untested instances are opaque;
  the walk returns black at an untested part's first triangle.
- The walk becomes `walk<let MODE : uint>`, `NEAREST` or `THROUGH`, still one loop. Slang
  specializes the mode, so neither mode pays for the other's branches.
- `THROUGH` meets every triangle within reach. An untested one returns black. A tested one
  multiplies `through` by `passed`, and the walk returns once that's black.
- `passed`'s product needs each triangle met once. Ray queries get that from
  `NO_DUPLICATE_ANY_HIT`. The walk gets it because gg-bvh splits objects, not space:
  - A build sorts each triangle into one leaf.
  - A mesh's top and a scene's parts are disjoint subtrees, and a walk visits each leaf once.
  - Its tests `a_mesh_holds_each_triangle_once_within_its_boxes`, `a_tops_parts_hold_each_triangle_once`
    and `a_scenes_parts_hold_each_instances_triangles_once_within_its_boxes` pin it.
- A part keeps two bits: `MASKED` becomes `TESTED`, "rays test what they find of it" (masked, glass,
  blends). `covers` checks the material's cutoff itself, as `ad79af2d`'s does.
- On Queried, `ad79af2d`'s flip comes too, refined: a mesh's BLAS is non-opaque while an instance
  of it is tested, and instances are `TlasInstance::OPAQUE` unless tested. Main's opaque BLASes,
  forced non-opaque, lack `NO_DUPLICATE_ANY_HIT`. A duplicate is harmless to `covers` but would
  multiply `passed` twice. Micromaps need the flip too.
  - Every BLAS non-opaque, as `ad79af2d` had it, cost Bistro's paths 2.5% (step 1's timing).

### D2. Where the light tree reads transforms without a TLAS

`ad79af2d`'s emitters read each emitter's transform and `BOTH_FACES` from the TLAS's instance
buffer (`Placed`).

| Option | For | Against |
|---|---|---|
| **A. `Traced`, the table both scenes share, holds the transform** | One home for it; one `emitters_main` for both scenes; hits read it too | Traced grows from 48 to 104 bytes a row: 300 KB on Bistro's 2,906 instances |
| B. An `IScene` method for an instance's transform and faces | Nothing new stored | `emitters_main` needs an entry point and pipeline per scene |
| C. A table of transforms beside `Traced` | `Traced` stays small | A third table to write and keep in step |

Pick A.

- `Traced` gains `world_from_unorm` (12 floats), then `emitters` and a flags word (`BOTH_FACES`)
  with the light tree.
- Walked's hits read it, and Walked's `Instance` drops its own copy and padding: 128 bytes to 64.
- Queried's hits keep the query's transform in `Hit::object_to_world`. Read from `Traced`, Bistro's
  traced frames took 0.4% longer (step 2's timing).

### D3. Which features are Queried-only

- Opacity micromaps only.
  - They're a property of ray queries' BLASes (`VK_EXT_opacity_micromap`), with nothing like them in
    a walk.
  - They change no image, only time: 3.6% off Bistro's pass. `path_traced_micromaps_change_no_pixel`
    and byte-identical Bistro captures showed it.
  - `Settings::micromaps: Option<bool>` stays. Asked for under `Tracing::Walked` or `Off`, it fails
    with `gpu.no_micromaps`, as on a GPU without them.
  - `proceed` stays `[ForceInline]`, and `no_shader_passes_a_ray_query_to_a_function` guards it.
- Everything else runs on both scenes. Both keep one image, and every traced test runs walking too.
- The passes that trace nothing (`emitters_main`, `sky_main`, `fireflies_main`) compile into both
  SPIR-V modules: build.rs's walked job takes them. A device loads only its own module.
- The walk gets dearer: the sky's and emitters' estimates add a shadow walk at a bounce, and `FAINT`
  takes some back. Each step times Sponza and Bistro walked on the 4090. Open question 3 covers a
  feature that slows the walk's convergence.

### D4. Pacing

| Option | For | Against |
|---|---|---|
| **A. Main's `Pace`** | Fits paths to measured GPU time on every run; no engine plumbing | The view holds 30 fps while tracing |
| B. `ad79af2d`'s `per_frame` | Windowed and embedded views hold near 60 fps | `frame.dev` plumbing (`traced_frame`, `capturing`); 4 fixed paths a headless frame |
| C. `Pace` fitted to a budget from `frame.dev` | 60 fps on Pace's fitting | B's plumbing again, for one gain |

Pick A. `Pace` already does what B was made for, on every run. C stays a small follow-up if wanted
(open question 2). `per_frame`, its unit tests and `path_traced_paths_a_frame_follow_their_budget`
drop.

### D5. Order

- Step 0 first: walked tests can't be trusted until it lands.
- Structural steps come before the features that use them.
- Shadow-ray trims come before the features that add shadow rays.
- Glass comes before the sky and emitters: `visibility` is what their shadow rays cast through.
- Micromaps come late, because they change no image.
- Raster glass comes last. It touches no tracer code, and main's culling changed most since.

## Interfaces

`shaders/trace.slang`, at the end of the port:

```slang
interface IScene {
    // As now.
    Hit nearest(Material* materials, float3 origin, float3 direction);
    // What reaches `origin` of the light along `direction` from within `reach`: the product of
    // what each tested triangle lets through (`passed`), 0 behind an untested one.
    float3 visibility(Material* materials, float3 origin, float3 direction, float reach);
};

// `object_to_world`: Queried's from the query, Walked's from `Traced`.
struct Hit { bool found; uint instance; uint primitive; float2 weights; float3x4 object_to_world; };

struct Traced {
    uint2 vertices;
    uint2 indices;
    uint material;
    uint emitters;                // NO_EMITTERS where it gives off no light
    float tint[4];
    float emissive[3];
    float world_from_unorm[12];   // A 3x4's rows, as a TLAS instance's transform
    uint flags;                   // BOTH_FACES
};

// Walked's: NEAREST shortens `reach` at each hit; THROUGH multiplies `through`.
Hit walk<let MODE : uint>(Material* materials, float3 origin, float3 direction, float reach,
                          inout float3 through);

// `S scene` takes the place of ad79af2d's `RaytracingAccelerationStructure tlas` in `path`,
// `glow_reaching` and `sky_reaching`.
float3 path<S : IScene>(Frame frame, S scene, float3 origin, float3 direction, inout Random random);
```

Rust:

- `gg_renderer::Material::transmission: f32`, glTF's `KHR_materials_transmission` factor. The GPU
  material row grows from 108 to 112 bytes. The package format becomes 12.
- `TracedInstance` gains `tested` and `glows`; `masked` means the mask alone, as in `ad79af2d`.
- `trace.rs`: `Instance::TESTED` replaces `Instance::MASKED`; `Instance` drops `world_from_unorm`.
  `Walked::gather` returns whether an instance waits for its hierarchy.
- `ViewMode::PathTraced { samples, fireflies: Fireflies }`, `Fireflies::{Kept, Reweighted}`. No
  `budget`.
- `Settings::micromaps: Option<bool>`; `gg_gpu::codes::GPU_NO_MICROMAPS`.
- gg-gpu: `TlasInstance::OPAQUE` replaces `NOT_OPAQUE`. New: `Opacity`, `Graph::build` and
  `BuildPass`, `Frame::build` and `Build::blas`, `Device::micromaps`, `Device::most_micromap_level`,
  and `Device::new`'s `micromaps`.
- No new dependency.

## Steps

Each step is a commit, made when you say. Each carries its docs: trace.slang's header, trace.rs's
root, ARCHITECTURE.md, its DEFECTS.md rows from `ad79af2d`, and docs/PLAN.md. Every new traced GPU
test joins the walked run, except the micromaps'.

Before committing, each step diffs its functions against `ad79af2d`'s, so a hand port drops nothing.

### 0. Walked frames that wait for a hierarchy count no paths (a fix to main)

- A frame that leaves out an instance whose hierarchy has yet to build or copy traces what's ready.
  The view shows it, but `taken` stays 0, so `path_traced()` reads 0 and the next frame starts over.
- An instance never taken doesn't count as waiting: one whose build failed, or whose transform isn't
  finite.
- Rejected: tracing nothing while waiting (a black view for the frames Bistro's builds take);
  waiting for builds and copies (frames stall past `BUILD_TIME`, and a transfer queue's copy takes a
  frame anyway); settling the tests on traced frames (it leaves the defect).
- Check: the walked pair fails before and passes after, on the 4090.
- It stands alone: it can land even if the rest of this plan waits.

### 1. Instances tested, not forced non-opaque (structural)

- A mesh's BLAS non-opaque while an instance of it is tested, rebuilt as that changes; instances
  `OPAQUE` unless tested; `NOT_OPAQUE` gone. Tested means masked until step 5.
- The walk's `MASKED` bit becomes `TESTED`. `covers` checks the cutoff itself.
- Check: every traced test passes unchanged on both scenes.
- Time: Queried Bistro's `path trace`, before and after, by alternated Tracy runs. This is the
  `NO_DUPLICATE_ANY_HIT` risk.

### 2. Instance transforms in `Traced` (structural, D2)

- `Traced::world_from_unorm`, which Walked's hits read; `Instance` drops its copy. Queried's hits
  keep the query's transform (D2).
- Check: every traced test passes unchanged. Time both scenes' pass on Sponza and Bistro.

### 3. Lights' shadow rays: out of range skipped, faint ones by chance

- `ad79af2d`'s range check before `arriving`, and `FAINT`, on both scenes.
- Check: `path_traced_faint_colored_light_is_judged_by_its_strongest_channel`, both scenes.
- Bistro: means within run-to-run noise in linear light; the pass's time.

### 4. Materials carry transmission (data only)

- glTF reads `KHR_materials_transmission`'s factor and refuses one outside 0 to 1. Its texture is
  reported ignored.
- Cooked models hold it, and the package format is 12. The GPU material row holds it, with the
  `BLENDED` flag. sprite.slang's material sets it to 0.
- The raster and paths still ignore it, so no image changes.
- Check: `ad79af2d`'s gltf and cooked unit tests.

### 5. Paths pass glass and blends

- D1 on both scenes: `visibility` replaces `unoccluded`, `walk<MODE>`, `passed`.
- Paths take glass as a third lobe and pass blends by the chance their alpha leaves.
- The engine's blended model instances are traced (`Added::model`, `GpuShader::model`).
- Exact copies are traced once: shadow rays would pass both.
- Checks, both scenes: `path_traced_glass_passes_its_share_of_whats_behind`,
  `path_traced_sunlight_passes_through_glass`, `path_traced_blends_cover_as_their_alpha`.
- `walked_paths_find_what_ray_queries_find` gains a pane and a blend, so it compares the two scenes'
  `visibility`.
- Bistro: interiors show through windows, queried and walked.

### 6. The sky sampled by MIS

- `sky_main` and its graph buffer, `sky_direction`, `sky_density`, `sky_reaching`, `bounce_density`,
  and equirect.slang's `cube_point`. Paths that escape weigh the sky against its estimate.
- Check: `path_traced_sky_light_is_drawn_toward_a_bright_patch`, both scenes.

### 7. Emitters picked by a light tree, by MIS

- `emitter_tree.slang`, `emitters_main`, the emitters' table, the tree's graph buffer, and its room,
  picks and refits.
- `glow_reaching`, `hit_weight` and `glow_chance`; `Traced::emitters` and `flags`;
  `TracedInstance::glows`.
- Check: `path_traced_emitters_in_rough_reflections_converge`, both scenes.

### 8. Fireflies reweighted

- `Fireflies`, the cascades' graph buffer, `fireflies_main`, and gg-api's docs.
- The engine's view and captures show `Reweighted`. The GPU tests read `Kept`.
- Check: `path_traced_fireflies_are_held_back_until_confirmed`, both scenes.

### 9. gg-gpu builds BLASes over opacity micromaps

- The device extension and its feature, `Micromap`, `Opacity`, the build pass, `BufferUse::BuildRead`,
  and buffers aligned to 256 bytes for builds.
- Check: gg-gpu's `rays_find_what_micromaps_say`, on the 4090 only.

### 10. Paths skip alpha tests by micromaps (Queried only)

- `opacity.slang`, `Micromaps` and their bakes, `MeshPass::changes`, `Settings::micromaps`.
- Checks: `path_traced_micromaps_change_no_pixel`, `no_shader_passes_a_ray_query_to_a_function`.
- Bistro: byte-identical captures with micromaps on and off; the pass's time.

### 11. Glass in the raster (open question 1)

- `model_glass.slang`, `Blend::Multiply`, `Added::through` and its pipelines.
- Glass is batched in the GPU scene: `MeshDraw`'s `opaque` becomes `batched`, the snapshot text's
  third field included. It's culled with opaque runs and drawn with what blends.
- `lit` takes transmission's share off the diffuse; shading.slang gains `passing`.
- Check: `the_rasters_glass_matches_paths_traced`, both scenes.
- Main's culling changed most since `ad79af2d`, so this step may split further when it comes.

## End-to-end check

- Each step: `cargo gg gates` on the 4090, with no failure past the baseline, and both runs of the
  traced tests.
- Each step that changes a shader: gg-renderer's GPU tests on lavapipe in the `gg-ci` Docker image,
  before any push.
- Each behavioral step: `gg capture --show path_traced` of the showcase's `bistro` scene at 1,024
  paths, from fixed views.
  - Queried, and walked by a scratch `Tracing::Walked` in main_loop.rs, never committed.
  - Means compared in linear light, by a scratch HDR dump as `ad79af2d`'s plans did.
  - Times by alternated Tracy runs.
- At the end: the same views against `ad79af2d`'s own captures, built in a worktree of `tracer-wip`.
  Queried must match within run-to-run noise, and walked must match queried.
- Not covered here: macOS under KosmicKrisp, the walker's real target. The walk's added cost and
  `emitters_main`'s limits there are for a run on the M5 Max.

## Risks

- Walked frames grow slower with each estimate (D3). Each step measures it; open question 3 decides.
- `NO_DUPLICATE_ANY_HIT` on every BLAS slowed Queried's traversal 2.5%. Step 1 keeps it to tested
  meshes' BLASes. Step 5 makes glass and blends tested, so it measures again.
- `emitters_main` takes 25 KiB of shared memory. Desktop GPUs and lavapipe allow it; KosmicKrisp
  is unverified. Its keys are two words, not 64-bit integers, as step 7 says.
- Only the 4090 runs the micromap tests: CI's lavapipe has no micromaps.
- Step 0's defect class, tests on a GPU with a transfer queue, runs only here.

## Rollback

Each step reverts on its own, later steps first. Reverting step 4 needs packages cooked again
(format 12 back to 11).

## Observable changes

| Step | Change |
|---|---|
| 0 | `path_traced()` reads 0 while a walked scene's hierarchies build |
| 4 | `Material` gains a public field: literals without `..Material::default()` stop compiling. Package format 12; packages need cooking again. glTF stops reporting `KHR_materials_transmission` as ignored |
| 5 | Traced images change wherever there's glass or blending; blended models are traced |
| 3, 6, 7 | Traced images keep their means and lose noise and specks |
| 8 | `ViewMode::PathTraced` gains `fireflies`. The editor's view and captures reweight: 84 more bytes a pixel, 174 MB at 1080p, while tracing |
| 10 | `Settings` gains `micromaps`; a new code, `gpu.no_micromaps`. Bistro's first traced frames bake for about 59 ms of GPU time |
| 11 | The raster shows what's behind glass |

## Open questions (yours)

1. **Raster glass (step 11) in this task?** I recommend yes, last. Without it, glTF glass shows
   opaque white in the raster while paths pass light through it, kept as a DEFECTS.md row meanwhile.
2. **A 60 fps budget for windowed and embedded traced views (D4's C)?** I recommend not now: main's
   30 fps while tracing is what it ships.
3. **A feature that makes the walk converge slower per second: keep it on the walk?** I recommend
   yes, so both scenes keep one image and every traced test runs walking. Revisit with M5 Max
   numbers.
4. **`ad79af2d`'s plans:** I recommend they stay on `tracer-wip`. Each step's commit message carries
   its numbers, and this plan names the source.
5. **Main's own failures**, clippy's dead code and the `kept_shadows` pair: I recommend separate
   commits before step 0, outside this plan, so each step is measured against green gates.

## Progress

- Open questions, settled by approving the plan as written: raster glass is step 11; no 60 fps
  budget; features stay on the walk; `ad79af2d`'s plans stay on `tracer-wip`; main's own failures
  are fixed first, apart.
- Main's clippy: fixed on main by `c6fca80f` before this work began.
- `kept_shadows_are_drawn_afresh_when_all_may_have_changed`, both runs: a test fault. The renderer
  draws the maps afresh while anything streams (`casters_unsteady` in frame.rs). On a transfer
  queue a new mesh streams for a frame after it comes, so the test now expects afresh frames until
  `streaming()` is empty. Passes on the 4090; lavapipe sees one afresh frame, as before.
- Step 0: done. A walked frame that leaves out an instance waiting for its hierarchy starts over
  and adds nothing to `taken`. The walked pair passes on the 4090.
- Step 1: done, committed. `TracedInstance::tested` and `covers`' own cutoff check wait for step 5:
  while tested equals masked, they'd change nothing.
  - Timed by the wall time of the 2nd and 3rd 1,024-path `gg capture --view-mode path_traced` of
    Bistro's view, release builds, alternated. Tracy wasn't used: the pin is now Tracy 0.15.0 and
    0.14.1 is installed.
  - Runs fall into regimes, fast (about 4.1 s) and slow (4.6 to 8.7 s), in every build. Compared
    in the fast regime only:

    | Build | Fast runs | Warm captures | Mean |
    |---|---|---|---|
    | Before step 1 | 12 | 4.09–4.20 s | 4.14 s |
    | Every BLAS non-opaque, as `ad79af2d` | 6 | 4.20–4.29 s | 4.24 s (+2.5%) |
    | Opaque BLASes with the new instance flags | 3 | 4.10–4.12 s | 4.11 s |
    | Step 1: BLASes non-opaque only while tested | 4 | 4.12–4.18 s | 4.16 s |

  - The GPU tests' `traced` gives walks 100 frames to wait for hierarchies: since step 0 a waiting
    frame counts no paths, and the gates' load stretched a copy past `samples + 1` frames.
  - `path_traced_masks_cover_as_the_raster_draws_them` traces its square opaque first. With the
    rebuild left out, its queried run fails: "the fence covers 1.000 of the view traced, 0.497
    drawn".
- Step 2: done, committed. Every traced test passes unchanged on both scenes.
  - Wall time can't time walked paths. `Pace` gives a frame a whole number of paths, and walked
    frames on the 4090 take 1 to 3. So a small change in a path's cost moves a capture's rate
    between a few levels.
  - So a scratch line printed each frame's GPU time (`Frame::gpu_time`) beside the paths that
    frame took. Runs at 1280×720, alternated in ABBA order, compared frames taking the same paths.
    A run's median frame, in ms:

    | Scene | Paths a frame | Runs | Before | After |
    |---|---|---|---|---|
    | Queried Bistro, hits reading `Traced` | 8 | 8 | 31.83 | 31.98 (+0.5%) |
    | Queried Bistro, the query's transform | 8 | 4 | 31.84 | 31.92 (+0.3%) |
    | Queried Bistro, the query's transform | 9 | 3 | 32.20 | 32.01 (−0.6%) |
    | Walked Bistro | 1 | 4 | 59.72 | 59.71 |
    | Walked Sponza | 1 | 4 | 26.05 | 25.91 (−0.5%), one run 22.16 left out |
    | Walked Sponza | 3 | 4 | 31.91 | 31.92 |

  - Queried Sponza takes 35 to 40 paths a frame, too few frames at each count to compare.
  - `covers` reading only the fields it uses, where SPIR-V loads the whole row, read the same as
    reading the row: the driver drops what's unused.
  - Walked was timed with `found` reading the transform from `Traced`. `nearest` reads it now, from
    the row `found` reads next.
- Step 3: done, committed. The light loop matches `ad79af2d`'s except `visibility` (step 5).
  - `path_traced_faint_colored_light_is_judged_by_its_strongest_channel` passes on both scenes. It
    also passes before step 3, where every shadow ray is traced. Judged by luminance it fails
    (stray 0.641), and without dividing by the chance (mean 0.0025 of 0.005).
  - Timed as step 2 was, with paths a frame pinned by a scratch env var in `Pace::next`, so both
    builds take the same paths. Medians of 4 ABBA runs' frames, 1280×720, in ms:

    | Scene | Paths a frame | Before | After |
    |---|---|---|---|
    | Queried Bistro | 8 | 27.33–27.53 | 14.92–15.15 (−45%) |
    | Walked Bistro | 1 | 59.31–59.39 | 14.33–14.39 (−76%) |
    | Walked Sponza | 2 | 12.86–12.89 | 10.42–10.43 (−19%) |
    | Queried Sponza | 32 | 26.69–27.18 | 25.80–26.23, one run 28.80 |

  - Paced freely, Bistro's 1,024 paths take 2.0 s against 4.5 s at 1280×720, and 4.6–6.3 s against
    8.9 s at 1920×1080. Walked at 1280×720, 15–17 s; before, 377–405 paths in a capture's 25 s.
  - Means in linear light: captures under `Tonemapper::None`, bloom 0, at EV 14.5, 10.5 and 7.5,
    merged per pixel; two seed sets a build (a scratch offset in `seeded`). Queried Bistro's view
    mean is 0.029148 before and after on one set, 0.029142 and 0.029140 on the other. Over 878
    tiles of 32 pixels, after differs from before by +0.00% (s.e. 0.01%), the darkest quarter by
    −0.01% (s.e. 0.04%). Each pixel's noise at 1,024 paths is unchanged: median 5.57% against
    5.56%.
- Step 4: done, committed. The glTF and cooked changes are `ad79af2d`'s, applied as they were.
  - Main's package format was already 11, for fonts, so transmission makes it 12. Format 11's
    header is as long as 12's, so the package test's "whose header is shorter" note goes.
  - The docs of `Material::transmission`, `BLENDED`, mesh.slang's fields and `add_model` say no
    shader reads them yet. Steps 5 and 11 take that back.
  - Beyond `ad79af2d`: gg-art's lint reads `KHR_materials_transmission` too. Its list mirrors the
    engine's, and without it the lint calls a model requiring the extension refused.
  - Beyond `ad79af2d`: `materials_are_written_as_they_are_added_and_replaced` checks the row's
    transmission and `BLENDED`, and `a_material_takes_its_images_textures` the conversion.
  - Each piece reverted fails a test: the glTF read (0.0 for 0.75), the range check (1.5
    accepted), the cooked round trip, the conversion (0.0 for 0.25), `BLENDED` (0 for 8), and an
    unlit material's transmission (0.5 for 0).
  - All 277 gg-renderer GPU tests pass on the 4090, their models' materials read from the 112-byte
    row. `cargo gg gates` passes: 4,324 tests.
  - DEFECTS.md's material rows said 108 bytes; step 5 fixed it.
- Step 5: done, committed. Glass and blends pass on both scenes, as D1 says.
  - Ported as `ad79af2d` has them: `passed`, Queried's `visibility`, `covers`' own cutoff check,
    `corners_of` and `world_from_mesh`, shading.slang's `diffuse_of`, the blend pass, the third
    lobe, `Added::model`, `Entry::lets_light_through`, and exact copies traced once.
  - New for the walk: `walk<NEAREST|THROUGH>`. `passed` takes Walked's transform from `Traced`
    and Queried's from the query, as D2 has hits do.
  - `TracedInstance::masked` becomes `tested`. Nothing reads the mask alone until step 10, which
    brings `masked` back.
  - Left for later steps: `glows`, emitters and the sky (6, 7); `schlick` in shading.slang,
    `passing` and the glass shader slot (11).
  - Beyond `ad79af2d`: its three tests run walked too, and the sunlight test draws its pane twice,
    which pins exact copies traced once. `walked_paths_find_what_ray_queries_find` gains a pane
    and a blended square, lit and casting shadows in view.
  - Each piece reverted fails a test (scratch `mutate5.ps1`), both scenes where it's shared:

    | Reverted | Fails |
    |---|---|
    | The glass lobe | glass passes its share: black through the pane |
    | Queried's or the walk's `passed` | sunlight through glass on that scene; the walked comparison, 534 of 9,216 pixels |
    | The blend pass | blends cover as their alpha: the square's own color |
    | Blended models traced | blends cover as their alpha: the floor |
    | Exact copies once | sunlight through glass: 0.315 off |
    | Glass tested | sunlight through glass: black under the pane |
    | Glass's diffuse taken off | sunlight through glass: 2.45 off |
  - Bistro, 1,024-path captures at 1280×720 of its view, a shop window and the café (scratch
    `run5.ps1`). From inside the café, the sunlit terrace shows through the windows, which were
    black. The shop windows show the dark shop, where they were milky white.
  - Walked captures match queried: 0.77% of the view's pixels differ by more than 4 levels, 0.68%
    before, and linear means agree to 4 places.
  - Isolated specks, counted on the captures, double: 1,033 to 2,284 in the view, 1,100 to 2,427
    at the shop, 28 to 797 in the café. `ad79af2d` saw the same, from lantern candles seen through
    glass in rough reflections. Step 7's light tree is the fix; DEFECTS.md has a row until then.
  - Built without `NO_DUPLICATE_ANY_HIT`, the three captures differ from those with it in 6, 16
    and 1 of their 921,600 pixels.
  - Timed as step 3 was, paths a frame pinned (scratch `build5t.ps1`, `alt5t.ps1`). Medians of 4
    alternated runs' frames, 1280×720, in ms:

    | Scene | Paths a frame | Before | After | After, without `NO_DUPLICATE_ANY_HIT` |
    |---|---|---|---|---|
    | Queried Bistro | 8 | 14.91–15.17 | 16.75–17.29 (+13%) | 17.37–17.80 |
    | Walked Bistro | 1 | 14.35–14.38 | 18.21–18.24 (+27%) | |
    | Queried Sponza | 32 | 26.34–27.58 | 26.98–28.34 | |
    | Walked Sponza | 2 | 10.41–10.43 | 10.56–10.58 (+1.4%) | |

    - Paths and shadow rays now go on through Bistro's windows and lanterns. `ad79af2d` measured
      its glass at +41% for the view's 1,024 paths.
    - `NO_DUPLICATE_ANY_HIT` on tested meshes' BLASes costs nothing: without it, each round's
      frames took 0.2 to 0.6 ms longer.
  - Bistro's 1,024-path captures take about 2.3 s at 1280×720 and 4.7 s at 1920×1080. Walked,
    19 to 23 s at 1280×720; the café's took over 25 s before and after, so its capture fails.
  - `cargo gg gates` on the 4090: 4,331 passed, 1 failed. The failure is main's new
    `a_relay_at_both_families_refuses_a_port_whose_loopback_another_socket_takes`, which got
    error 10013 (access forbidden) in place of "address in use" under the gates' load, and passed
    5 of 5 runs alone. All 283 gg-renderer GPU tests passed.
- Step 6: done, committed. Paths estimate the sky's light at each hit, weighed against bounces by MIS.
  - Ported as `ad79af2d` has them: `sky_main` and its graph buffer, `sky_direction`,
    `sky_density`, `sky_reaching`, `weighed`, `lobe_density`, `bounce_density`, and equirect.slang's
    `cube_point`. Each equals `ad79af2d`'s except the scenes' generics; the emitters' parts wait
    for step 7.
  - `path_traced_sky_light_is_drawn_toward_a_bright_patch` runs walked too, and walked equals
    queried. Beyond `ad79af2d`, it has three runs: an even sky, a patch in its place before
    tracing, and the patch moved while frames trace.
    - The patch's prefilter lands on the frame after it streams. So a raster frame comes before
      tracing, and only tracing starting over makes the distribution anew.
    - Its strays at 64 paths: 0.055 even, 0.072 patched, 0.073 moved.
  - Each piece reverted fails the test on both scenes (scratch `mutate6.ps1`), except one:

    | Reverted | Fails |
    |---|---|
    | The sky's estimate | the even sky's mean, 0.504 off |
    | Escapes weighed | the even sky's mean, 0.505 off |
    | The estimate weighed | the even sky's mean, 0.515 off |
    | `bounce_density`'s cosine, for walks that scatter again | the even sky's stray, 0.092 |
    | The distribution made anew on a prefilter | the moved patch's stray, 0.169 |
    | The distribution made anew as tracing starts | the patch's stray, 0.192 |
    | `cube_point`'s +Y face mirrored | the patch's mean |
    | `cube_point`'s ±X faces swapped | passes: the sky is even across x, and the patch lies toward +Y. ±X and ±Z are checked only by derivation |

    - Bounces alone (the estimate and escapes' weight both reverted): strays 0.023 even, 0.192
      patched. DEFECTS.md keeps the even sky's cost.
  - Bistro, 1,024-path captures at 1280×720:
    - Means in linear light, as step 3's: after differs from before by −0.00% (s.e. 0.02%) over
      878 tiles, the darkest quarter by −0.03% (s.e. 0.05%).
    - Each pixel's noise drops: median 5.7% to 4.0% where lit, p95 32% to 23%. The darkest
      quarter's median goes from 11.5% to 8.6%.
    - Isolated specks hold: 2,284 to 2,165 in the view, 2,427 to 2,468 at the shop, 797 to 790 in
      the café. They're the emitters' (step 7).
    - No walked Bistro capture finishes in 25 s now: they take 701 to 1,006 paths. Walked Sponza
      matches queried as before: 0.08% of pixels differ by more than 4 levels, and means agree to
      4 places.
    - Sponza's noise isn't measured: a run's repeated captures share their seeds.
  - Timed as step 3 was, paths a frame pinned (scratch `build6.ps1`, `alt6.ps1`). Medians of
    alternated runs' frames, 1280×720, in ms:

    | Scene | Paths a frame | Runs | Before | After |
    |---|---|---|---|---|
    | Queried Bistro | 8 | 8 | 17.00–17.47 | 21.91–21.96 in 3 runs (+27%), 25.42–25.70 in 5 (+48%) |
    | Walked Bistro | 1 | 4 | 18.21–18.26 | 22.25–22.31 (+22%) |
    | Queried Sponza | 32 | 4 | 26.22–26.90 | 36.54–36.71 (+37%) |
    | Walked Sponza | 2 | 4 | 10.56–10.60 | 12.54–12.57 (+19%) |

    - Queried Bistro's two regimes trace the same image, and before held one: cause not found.
      Runs of one build have fallen into regimes before (step 1).
    - Each hit adds a shadow ray toward the sky and a search of 15 steps. Still, Bistro's median
      lit pixel takes 26% to 36% less GPU time for the same noise.
  - Bistro's 1,024-path captures take about 3.5 s at 1280×720, against 2.3 s. At 1920×1080 they
    take 13 to 17 s paced, against 4.8 to 6.0 s, but 7.6 s with 8 paths a frame pinned (5.9 s
    before).
    - Paced at 1080p, a capture falls to 2 paths a frame after one long frame (48 to 118 ms), and
      stays there. Those frames read 29 ms on the GPU, though 2 pinned take 12.2 ms. 6 paths read
      33 ms in the same run.
    - The GPU is the limit then: the CPU's waits for it reach 29 ms (p95). The 4090 holds
      2,760 MHz, with a kernel running 90% of the time. So it's no clock-down.
    - Before step 6, frames after a long frame read near 30 ms too, but one short reading (3 paths
      in 13.3 ms) lifts `Pace` back to 8. Dearer paths make such a reading rare.
    - Cause not found: telling the passes apart needs Tracy's GPU zones, and Tracy 0.15 isn't
      installed. DEFECTS.md keeps a row.
  - `cargo gg gates` on the 4090: 4,333 passed, 1 failed. All 285 gg-renderer GPU tests passed.
    The failure is main's `a_project_whose_manifest_doesnt_read_ends_the_run_as_it_starts`, which
    passed alone. It looks for its log by PID with no prefix, and `max()` orders by name. So it
    read an earlier embedded test's log of the same PID.
- Step 7: done, committed. Paths pick emitters by a light tree and estimate their light, weighed against
  hitting them by MIS.
  - Ported as `ad79af2d` has them: emitter_tree.slang, `emitters_main` and its sort,
    `picked_emitter`, `emitter_chance`, `glow_reaching`, `hit_weight`, `emitted`, `Found::area`,
    the emitters' table and the tree's room, builds and refits, `Traced::emitters` and `flags`,
    `TracedInstance::glows` and `Entry::glows`. Each function equals `ad79af2d`'s except the scenes'
    generics, `Traced` in place of the TLAS's instance rows (D2), and the keys below.
  - Beyond `ad79af2d`: the tree's keys are two words, index then Morton code, not a `uint64_t`.
    gg-gpu enables `shaderInt64` only with ray queries, and the walked module holds
    `emitters_main`. So `ad79af2d`'s keys would put Int64 in `trace_walked.spv`, and a device
    without ray queries, the walk's only real target, would refuse it.
    - `the_walked_tracer_needs_nothing_ray_queries_bring` reads both modules' capabilities. With a
      64-bit compare in `key_after`, the walked module declares Int64 and it fails.
    - Building the tree each frame takes Bistro's frames from 29.3–29.7 ms to 37.2–37.4 ms (one run
      43.4): 7.6 to 7.9 ms a build, against `ad79af2d`'s 8.0 with 64-bit keys.
  - `Traced::new` and `emitting` make both scenes' rows, which each gather made apart. `record`
    takes `partial`, the frame's data for the emitters' pass, as `ad79af2d`'s does; step 10's bake
    reads it too.
  - DEFECTS.md: `ad79af2d`'s two light-tree rows replace the emitters' specks row. Their numbers
    are `ad79af2d`'s, not measured again. The timing and `Pace` rows take this step's numbers.
  - `path_traced_emitters_in_rough_reflections_converge` passes on both scenes. Its worst case,
    beside the hidden squares, shows 0.73 to 1.57 times the light; every case's mean is within
    1.0%.
  - Each piece reverted fails it on both scenes (scratch `mutate7.ps1`):

    | Reverted | Fails |
    |---|---|
    | The emitters' estimate | small squares: black |
    | Hits weighed against it | small squares: up to 13 times their light, mean 0.912 off |
    | The estimate weighed | large squares: mean 0.120 off |
    | The lobe's half of each share | beside hidden ones: 0.20 to 2.25 times |
    | `glow_chance`'s floor by the lobe's absolute share | beside hidden ones: 0.30 to 1.76 times |
    | Exact copies traced once | the facing one twice: 1.98 to 2.06 times |
    | Keys sorted by index before code | among far ones: 0.42 to 0.58 times |
    | Every emitter lit from both faces | small squares: 1.45 to 3.23 times |
    | A hit's triangle area | small squares: up to 3.90 times |

    - Not covered: refits, both faces never set, and a tree's room outgrown. Each costs noise
      only, as long as picks and chances read the same tree.
  - Bistro, 1,024-path captures at 1280×720:
    - Means in linear light, as step 3's: after differs from before by +0.03% (s.e. 0.02%) over
      878 tiles, the darkest quarter by +0.03% (s.e. 0.03%).
    - Each pixel's noise drops a little: median 4.03% to 3.96% where lit, p95 22.9% to 21.6%. The
      darkest quarter's median goes from 8.6% to 8.4%.
    - Isolated specks halve or better: 2,165 to 1,081 in the view, 2,468 to 1,140 at the shop, 790
      to 151 in the café. Step 5 found 1,033, 1,100 and 28 before glass.
    - Walked at 640×360, where its captures finish, matches queried: 0.09% to 0.18% of pixels
      differ by more than 4 levels (0.28% to 0.56% before), and means agree to 4 places. Its specks
      fall as queried's do: 690, 760 and 232 to 388, 421 and 66.
  - Timed as step 3 was, paths a frame pinned (scratch `build7.ps1`, `alt7.ps1`). Medians of 4
    alternated runs' frames, 1280×720, in ms:

    | Scene | Paths a frame | Before | After |
    |---|---|---|---|
    | Queried Bistro | 8 | 25.38–25.79 | 29.34–29.74 (+16%) |
    | Walked Bistro | 1 | 22.24–22.32 | 23.18–23.23 (+4%) |
    | Queried Sponza | 32 | 36.51–36.67 | 38.26–38.37 (+5%) |
    | Walked Sponza | 2 | 12.55–12.57 | 12.60–12.62 (+0.4%) |

    - Queried Bistro's before ran in its slower regime in all 4 runs, step 6's 25.4–25.7.
  - Bistro's 1,024-path captures take about 5.0 s at 1280×720, against 3.5 s (5.2 to 6.1 s in the
    slower regime). At 1920×1080 they take 9.0 to 10.5 s paced, against 12.5 to 16.8 s, and 10.1
    to 10.3 s with 8 a frame pinned, against 7.6 to 7.7 s.
    - Paced at 1080p, frames hold at 4 paths and read 31 ms, a fit that holds: 8 pinned take 63 to
      65 ms. Before, they held at 2 and read 29 ms.
    - Frames of 1 to 3 paths still read 26 to 30 ms. DEFECTS.md's row now gives that floor.
  - `cargo gg gates` on the 4090: 4,336 passed, 1 failed. All 287 gg-renderer GPU tests passed.
    The failure is main's runs test again, reading an earlier front-end test's log of the same
    PID. It passed alone.
- Step 8: done, committed. Paths hold back fireflies by Zirr et al.'s reweighting, on both scenes.
  - Ported as `ad79af2d` has them: `Fireflies`, the cascades' graph buffer, `split`,
    `fireflies_main` and its pass. Each function equals `ad79af2d`'s except the scenes' generics.
    The engine's view and captures reweight; the GPU tests read `Kept`.
  - `path_traced_fireflies_are_held_back_until_confirmed` passes on both scenes with `ad79af2d`'s
    numbers. At 64 paths, the brightest floor pixel is 5.65 times the converged mean kept, 2.13
    reweighted. At 1,024, reweighted is 0.008% off kept.
  - Beyond `ad79af2d`: the test's sun comes while reweighting. In `ad79af2d`'s order, reweighted
    runs followed kept ones, which leave no cascades. So the cascades' clearing as tracing starts
    over went untested, and in the view a moved camera would keep the old view's light.
  - Each piece reverted fails it on both scenes (scratch `mutate8.ps1`):

    | Reverted | Fails |
    |---|---|
    | Reweighting | the brightest pixel, 5.65 times |
    | Starting over as the fireflies change | under the sky alone: reweighted reads 0 |
    | The cascades cleared as tracing starts over | at 1,024: mean 5.3% off |
    | The split's upper cascade | the brightest pixel, 5.65 times |
    | The 3×3 neighbors' count | the brightest pixel, 4.93 times |
    | The brightness term | at 1,024: mean 2.85% off |

    - Not covered: the engine choosing `Reweighted` for its view and captures.
  - Bistro, 1,024-path captures at 1280×720:
    - `Kept` equals step 7 byte for byte in all three views, in 4 runs of 5. The first run of
      step 8's shaders, which the driver compiled afresh, differed in the café: 4,406 pixels,
      4,360 by one level, as many up as down. Step 7's build gave one café in 7 runs of 7, and
      reweighted in 3 of 3. Cause not found.
    - False specks, isolated and over twice the 1,024-path kept image plus 0.02, as `ad79af2d`
      counted them: at 40 paths, kept → reweighted, 462 → 30 (−94%) in the view, 479 → 44 (−91%)
      at the shop, 210 → 48 (−77%) in the café. At 1,024, none. `ad79af2d`'s road views: −94% to
      −95%.
    - Light, in linear light at the scene's EV 10.5, the view only, over an 8×8 grid of regions.
      At 40 paths, reweighted is 0.52% under kept's same paths, 7.9% in the worst region. At
      1,024, 0.10% under, 1.32% in the worst. `ad79af2d`: 5.9% at 40, 0.61% at 1,024, against a
      done-when of 1%.
      - The worst region is round a lantern: its candle's light reaches the wall through glass,
        by rare paths. Kept at 40, that region is 6.5% under kept at 1,024.
      - At EV 14.5, 16 times dimmer as exposed, reweighting holds back more: 3.2% at 40 paths
        (26% in the worst region), 0.68% at 1,024 (6.0%).
    - Isolated specks (step 7's count) fall a little: 1,081 to 1,003 in the view, 1,140 to 1,071
      at the shop, 151 to 119 in the café.
    - Walked at 640×360 matches queried, reweighted: 0.09% to 0.16% of pixels differ by more than
      4 levels, and means agree within 0.03%.
  - Timed as step 3 was, paths a frame pinned, kept against reweighted in one build (scratch
    `build8.ps1`, `alt8.ps1`). Medians of 4 alternated runs' frames, 1280×720, in ms:

    | Scene | Paths a frame | Kept | Reweighted |
    |---|---|---|---|
    | Queried Bistro | 8 | 29.46–29.91 | 29.73–29.98 (+0.6%) |
    | Walked Bistro | 1 | 23.46–23.49 | 23.60–23.64 (+0.6%) |

    - Tracy 0.15 isn't installed, so the pass isn't timed apart: `ad79af2d` read 0.12 ms.
  - Bistro's 1,024-path captures take about 5 s at 1280×720, as kept. At 1920×1080 paced, they
    take 11.6 to 12.3 s, against 9.1 to 12.3 kept.
    - Frames of 4 paths read 31.6 to 33.6 ms there, about `Pace`'s 33. So `Pace` holds 3 a frame
      in some runs and 4 in others, kept too. Reweighted held 3 in both runs.
  - Docs: `Fireflies::Reweighted` gives these numbers in place of `ad79af2d`'s. DEFECTS.md's timing
    and `Pace` rows take the 1080p captures'.
  - `cargo gg gates` on the 4090: 4,338 passed, 1 failed. All 289 gg-renderer GPU tests passed.
    The failure is main's `builds_in_one_target_directory_take_turns` in gg: under the gates'
    load, its second build queued 65 ms of the 250 it asks. It passed 5 of 5 runs alone.
- Step 9: done, committed. gg-gpu builds BLASes over opacity micromaps, in build passes.
  - Ported as `ad79af2d` has it, by a 3-way apply of its gg-gpu diff. accel.rs, buffer.rs, vma.rs,
    builds.rs and transients.rs equal `ad79af2d`'s byte for byte, and so do the test and its
    shader. The other files' changed lines equal its, beside main's `CopyDepth`, `CopyRegion` and
    `gpu.missing`. `Blend::Multiply` waits for step 11.
  - The renderer asks for no micromaps (`Some(false)`): no pass builds over them until step 10,
    which passes `Settings::micromaps`. So no image, frame time or memory changes here.
  - `rays_find_what_micromaps_say` passes on the 4090, and so does the candidate's unit test.
  - Each piece reverted, by scratch `mutate9.ps1`:

    | Reverted | Result |
    |---|---|
    | Each triangle's own index (stride 0) | fails: 1,044 of 2,088 rays find otherwise |
    | The `micromap` feature enabled | fails: validation, 13 messages |
    | The micromap destroyed | fails: validation at the device's destroy |
    | A triangle's states, 1 bit each | fails in the test's packing, which uses `Opacity`'s layout |
    | The barrier between the micromap's build and the BLAS's | passes |
    | `BuildRead`'s stages, as compute | passes |
    | Graph buffers' build-input usage | passes |
    | The BLAS keeping its micromap | passes |
    | Buffers that builds read aligned to 256 | passes |

    - Synchronization validation reported neither missing barrier, and core validation not the
      missing usage. The 4090 reads right without the BLAS keeping its micromap, and its buffers
      came out at multiples of 256 bytes without asking: cause not checked. These five stay as
      `ad79af2d` has them, untested.
  - DEFECTS.md: `ad79af2d`'s row on `Opacity`'s indices, which SDK 1.4.335's validation needs.
    This machine's SDK is still 1.4.335.
  - `cargo gg gates` on the 4090: all pass, 4,341 tests, none failed. gg-gpu's 52 GPU tests and
    gg-renderer's 289 passed.
- Step 10: done, committed. Paths skip masked triangles' alpha tests by opacity micromaps, through ray queries
  only.
  - Ported as `ad79af2d` has it. `opacity.slang` equals its byte for byte. `Micromaps`, `Bake`,
    `OpacityPush`, `plan_bakes`, `bake`, spirv.rs's `ray_queries` and both tests equal its,
    except `triangles_of`'s `opaque` (step 1's opaque BLASes) and the test's `Tracing::Queried`.
  - The micromaps live in `Queried`, so a walk has none (D3). `TracedInstance::masked` and
    `MeshPass::changes` come with them.
  - `Settings::micromaps` reaches `Device::new` in place of step 9's `Some(false)`. Under
    `Tracing::Walked` or `Off`, asking for them fails with `gpu.no_micromaps`, by gg-gpu's own
    check.
  - `path_traced_micromaps_change_no_pixel` passes on the 4090, tracing starting over once as the
    BLASes come in. `no_shader_passes_a_ray_query_to_a_function` passes.
  - Each piece reverted, by scratch `mutate10.ps1`:

    | Reverted | Result |
    |---|---|
    | Unknown micro-triangles kept unknown, not opaque | fails: 2,651 pixels differ |
    | The vertices' alpha in the bake | fails: 708 pixels |
    | The curve's bits in order | fails: 3,089 pixels |
    | Each bake at its own offset | fails: 2,215 pixels |
    | The BLAS over micromaps traced | fails: tracing never starts over |
    | Glass left out of `masked` | fails `path_traced_sunlight_passes_through_glass`: 0.003 under the pane, 0.626 open |
    | `proceed` inlined | fails `no_shader_passes_a_ray_query_to_a_function`; the GPU test passes |
    | The gather half a texel off | passes |
    | The box grown by 1/16 texel | passes |
    | `CUTOFF_MARGIN` | passes |
    | Tinted instances left out | passes |
    | Micromaps dropped as uploads change what's drawn | passes |
    | None queued while uploading | passes |

    - The test's two textures and their slant leave the bake's margins unprobed. It tints
      nothing, and nothing uploads while it traces. These six stay as `ad79af2d` has them.
  - Bistro, 1,024-path captures at 1280×720, without micromaps then with, twice each:
    - With equals without, byte for byte, in all three views of both runs.
    - The exception is the first run's café without micromaps, the first run after the builds. It
      differs from its own build's second run too: 9,454 pixels, 9,334 by one level. That is step
      8's first-run café.
  - Timed as step 8 was, 8 paths a frame pinned, without against with in one build (scratch
    `build10.ps1`, `alt10.ps1`). Medians of 4 alternated runs' frames: 29.67–30.02 ms without,
    28.36–28.62 with, 4.3% less. `ad79af2d` read 3.6% off the pass. Paced captures take 4.4 to
    4.7 s, against 4.5 to 5.1.
  - One frame bakes all 42 masked meshes, 55 MB. It takes 99 to 102 ms of GPU time at 8 paths,
    against 26 for the frame before, and 83 to 84 at 4, against 15: 68 to 76 ms more. `ad79af2d`
    read about 59 by Tracy. The next three frames take 36 to 41 ms at 8 paths: cause not checked.
    DEFECTS.md's bake row takes these numbers.
  - The 4090's driver is now 621.47, and it reads micromaps for a query passed to a function. A
    build without `proceed`'s `[ForceInline]` (scratch `build10b.ps1`) took 28.23–28.29 ms in 3
    runs of 4, as inlined does (28.10–28.53), and baked in all 4. The fourth took 33.2 ms
    throughout, slower than no micromaps, so not their loss. `ad79af2d` found 621.24 ignoring
    them. `[ForceInline]` and its test stay, and their comments name both drivers.
  - Docs: trace.slang's header and `proceed`, trace.rs's root, `Settings::micromaps`,
    ARCHITECTURE.md's pass table and tracer section, and `ad79af2d`'s two DEFECTS.md rows.
  - `cargo gg gates` on the 4090: 4,342 passed, 1 failed. All 290 gg-renderer GPU tests and
    gg-gpu's 52 passed. The failure is gg-relay's
    `a_relay_at_both_families_refuses_a_port_whose_loopback_another_socket_takes` (os error 10013).
    It passed 3 of 3 alone.
- Step 11: done, committed. The raster shows what's behind glass, batched in the GPU scene.
  - Ported as `ad79af2d` has it. `model_glass.slang` equals its byte for byte, and model.slang
    whole, since main's equals its base. The rest equals its changed lines, beside main's eleventh
    lazy shader ("sprite kept", now slot 10) and `GraphicsDesc::new` for the through pipeline.
  - Main's kept shadow maps came after `ad79af2d`. Their casters stay the depth-writing shaders
    (`casting_shader` beside `culled_shader`): culled glass has no meshlets, so `moves_whole`
    would take it as moving, redrawing the maps each frame.
  - `the_rasters_glass_matches_paths_traced` joins both runs, with a fifth case `ad79af2d` ran
    only as a scratch: the scene's pane in fog of opacity 0, which draws glass in the fog's pass.
    Through the pane the raster is 0.79%, 0.28% and 0.82% off 256 paths (bound 2%; `ad79af2d`:
    0.75%, 0.23%, 0.69%), beside it 0, walked as queried.
  - Each piece reverted, by scratch `mutate11.ps1`:

    | Reverted | Result |
    |---|---|
    | Glass routed to its shader | fails: 0.868 off; model.rs's unit test fails |
    | The through pass | fails: 0.649 off |
    | Transmission's share off `lit`'s diffuse | fails: 0.741 off |
    | Fresnel in `passing` | fails: 0.036 off |
    | The cull-turn rule (`ad79af2d`'s old one) | fails: 0.318 off (`ad79af2d`: 0.32) |
    | Both passes' kept instances drawn | fails: 0.404 off, the floor alone |
    | The fog's pass reading the culling | fails: the graph panics, a pass reading a buffer it wasn't added reading |
    | `by_indices` leaving glass out | cull.rs's unit test fails |
    | Glass kept out of the casters | passes: it only costs time |
  - Bistro at 1280×720, step 10's build against step 11's, twice each (scratch `build11.ps1`,
    `run11.ps1`, `alt11.ps1`, `cmp11.py`):
    - The raster's windows, shop window and café glass show what's behind them, where they showed
      white panes. 45,000 to 51,000 pixels change by over 8 levels in the scene's view and the
      shop window, and 254,000 in the café, which looks out through its windows.
    - Paths traced don't change. In each view one run equals step 10's byte for byte; the other
      differs in 7,886 to 20,062 pixels, 3 by over 8 levels (at most 23), as step 8's runs did.
  - Frame cost, glass routed off against on in one build, 4 alternated runs each:

    | | Off | On |
    |---|---|---|
    | GPU p50, the scene's view | 557–592 µs | 577–610 µs |
    | GPU p50, the shop window | 527–533 µs | 531–540 µs |
    | Draws | 388, 363 | 412, 393 |
    | Render thread, mean of the run | 0.97–1.09 ms | 1.02–1.12 ms |

    - Update time is 0.017 ms in both. `ad79af2d` read +0.06 ms GPU and +0.1 ms render for 16
      Bistros.
  - Docs: model.slang's and shading.slang's, the shader registry's, culling's and drawing's,
    `Material::transmission`, `add_model`'s, the snapshot text's; ARCHITECTURE.md's GPU-driven
    geometry, Glass and Light; DEFECTS.md's opaque-glass row gives way to `ad79af2d`'s three.
    docs/PLAN.md gains the port's Done line.
  - `cargo gg gates` on the 4090: all pass, 4,345 tests, none failed. All 292 gg-renderer GPU
    tests and gg-gpu's 52 passed.
- Final check: done. The port traces `ad79af2d`'s image, except where main reorders glTF runs'
  triangles.
  - `ad79af2d` built as it is, in a detached worktree with its own target and gg. `tracer-wip` had
    moved 4 launcher commits past it, and is untouched. Bistro's three views at 1,024 paths,
    1280×720, two runs each, alternated with HEAD's (scratch `alt12.ps1`, `run12.ps1`, `cmp12.py`).
  - Walked at 640×360 matches queried, as in each step: 0.09% to 0.16% of pixels differ by more
    than 4 levels, and means agree within 0.017%.
  - Queried against `ad79af2d`: means agree within 0.006% (0.03% in the café), but the paths
    aren't the same ones, unlike reruns (same seeds):

    | Pixels past 4 levels, RMS a pixel | View | Shop | Café |
    |---|---|---|---|
    | `ad79af2d` against HEAD | 0.42%, 10.1% | 0.48%, 10.7% | 0.25%, 41% |
    | HEAD against HEAD with seeds shifted 2^20 | 2.47%, 18.1% | 2.30%, 16.4% | 1.35%, 72% |
    | `ad79af2d` against HEAD keeping glTF order | 0.00%, 0.41% | 0.00%, 0.07% | 0.01%, 3.1% |
    | `ad79af2d`'s own reruns | 0.00%; 26,003 pixels differ | none differ | none differ |

  - Main's `2c8f57fe` (glTF runs packed as packages are) reorders each mesh's triangles by
    meshopt's vertex cache and overdraw passes. An emitter is a triangle, so the light tree breaks
    Morton ties by other indices: another tree, as good. Split by scratch builds of both trees:
    - Pacing isn't it: HEAD's image is the same byte for byte at 4 and 16 paths a frame,
      reweighted or kept. Reweighting isn't it: kept, the gap is the same (0.44% past 4 levels).
    - One bounce, the sun alone or with the sky's estimate: 1 to 304 pixels differ. With the
      emitters' estimate: 52,923 to 147,612.
    - The glowing instances are the same 113 in the same order in both.
    - HEAD with level 0's two reorders taken out matches `ad79af2d` within its reruns' noise.
    - Main alone, `ad79af2d`'s base against main's tip, changes paths traced by 0.00% to 0.06% of
      pixels past 4 levels: its tracer had no light tree.
  - HEAD's pixels are a little less noisy than `ad79af2d`'s: 12.8% against 13.6% RMS in the view,
    11.6% against 12.1% at the shop, 50.9% against 54.1% in the café.
  - The raster differs from `ad79af2d`'s as main's own does: 9.9% against 10.1% of the view's
    pixels past 4 levels, from `2c8f57fe`'s levels of detail. Its glass looks the same.
- Lavapipe: done, at `04be1b99`, in the `gg-ci` container (Debian trixie, llvmpipe, layer 1.4.309).
  - gg-renderer's 292 GPU tests pass, queried and walked, glass included. Only the micromap test
    skips: llvmpipe lacks `VK_EXT_opacity_micromap`.
  - gg-gpu's 52 GPU tests and 74 unit tests pass. Its micromap test and 4 transfer-queue tests skip.
  - The glass shader's only scalar varying, `instance`, is read by both its fragment entry points,
    so 1.4.309's unread-output warning can't fire.
- Merged with main at `57c3c3f4`, 7 commits on: conflicts in 4 files, kept from both sides.
  - Micromaps' functions are found under main's loader lock, `loader::walking`.
  - Glass `scales`: on Apple's GPUs a scaled view draws it, and what passes through, by pipelines
    that scale the derivatives (main's `Scaled`). `through` moved into `Drawing` beside them.
    `a_scaled_view_samples_textures_as_at_its_own_size` draws a glass square too. Only a Mac runs
    that path.
  - `cargo gg gates` on the 4090: 4,349 passed, 1 failed. All 293 gg-renderer GPU tests passed.
    The failure is gg-relay's
    `a_relay_at_both_families_refuses_a_port_whose_loopback_another_socket_takes`, error 10013.
    Windows excludes some ports for UDP or TCP alone, and the OS's pick can land there. Its fix
    waits in main's checkout. It passed alone.
  - Lavapipe in `gg-ci`: gg-renderer's 293 GPU tests and gg-gpu's 53 pass; only micromaps skip.
