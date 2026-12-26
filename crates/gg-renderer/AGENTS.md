# gg-renderer

Rules for work on rendering, beside the workspace's [AGENTS.md](../../AGENTS.md).

## Holding paths traced to Cycles

`paths_traced_through_the_cornell_box_match_cycles` compares paths traced with Cycles' renders of
fourteen boxes, at 1 and 8 bounces:
[tests/references/cornell_box.txt](tests/references/cornell_box.txt), lit by an emitter,
[cornell_box_lights.txt](tests/references/cornell_box_lights.txt), by point lights and the sun,
[cornell_box_sized_lights.txt](tests/references/cornell_box_sized_lights.txt), by lights of a size,
[cornell_box_metal.txt](tests/references/cornell_box_metal.txt), its blocks rough silver and
gold, [cornell_box_plastic.txt](tests/references/cornell_box_plastic.txt), its blocks black
plastic, glossy and rough,
[cornell_box_coat.txt](tests/references/cornell_box_coat.txt), its blocks car paint and lacquer
under clearcoats, with a sphere of IOR 1.8,
[cornell_box_coat_lights.txt](tests/references/cornell_box_coat_lights.txt), that paint and lacquer
under lights of a size,
[cornell_box_cloth.txt](tests/references/cornell_box_cloth.txt), its blocks velvet and cotton under
sheens, with a sphere of car paint under dust, and a curtain and a lantern that let light through,
[cornell_box_textured.txt](tests/references/cornell_box_textured.txt), its surfaces textured and
normal-mapped, [cornell_box_smooth.txt](tests/references/cornell_box_smooth.txt), its blocks
coarse smooth spheres, one normal-mapped,
[cornell_box_glass.txt](tests/references/cornell_box_glass.txt), its blocks solids of smooth
glass, [cornell_box_rough_glass.txt](tests/references/cornell_box_rough_glass.txt), that glass
rough, [cornell_box_thin_glass.txt](tests/references/cornell_box_thin_glass.txt), thin walls
of glass, smooth and frosted, and [cornell_box_fog.txt](tests/references/cornell_box_fog.txt), the first
box in fog. `paths_traced_under_the_sky_match_cycles` holds them alike under an
image sky: [open_sky.txt](tests/references/open_sky.txt), open ground under a sky made in code, its
sun in its image.
After changing a scene file, render each of its references again in Blender 5.3 or later, from the
repository's root. On macOS, `blender` is `/Applications/Blender.app/Contents/MacOS/Blender`.

```sh
blender --background --factory-startup --python-exit-code 1 --python tools/blender/cycles_reference.py -- \
  '{"scene": "crates/gg-renderer/tests/references/cornell_box.txt",
    "out": "crates/gg-renderer/tests/references/cornell_box_8", "bounces": 8}'
```

- It takes 20 to 60 s a reference on an M5 Max's GPU.
- `GG_CORNELL_PATHS=65536` checks to 0.04% of the light, in about 120 s there for the boxes and
  15 s for the open sky. Every box and the sky pass at that count.
- The test writes its light, and each pixel's difference over the errors, in a folder of
  `target/tmp` named for each box.
- The showcase's `cornell_box.ron` shows each box as a view, for the editor's Render to trace.
  After a box's file changes, `GG_UPDATE_REFERENCES=1 cargo test -p showcase cornell` writes its
  model again. A new box needs a prefab of its model and lights, and a view showing it.

## Holding the raster's lights to Cycles

`the_rasters_lights_match_cycles_in_the_cornell_box` compares the raster's light with Cycles' in
two boxes lit only by point lights and the sun:
[cornell_box_gold.txt](tests/references/cornell_box_gold.txt), matte walls and blocks of rough
gold, and [cornell_box_bumps.txt](tests/references/cornell_box_bumps.txt), its surfaces
normal-mapped. Each reference is Cycles' direct light, with no object casting shadows and a sample
at each pixel's middle. After changing a box, render it again:

```sh
blender --background --factory-startup --python-exit-code 1 --python tools/blender/cycles_reference.py -- \
  '{"scene": "crates/gg-renderer/tests/references/cornell_box_gold.txt",
    "out": "crates/gg-renderer/tests/references/cornell_box_gold_direct",
    "bounces": 0, "shadows": false, "filter": "point"}'
```

- It takes about 20 s a box on an M5 Max's GPU.
- The test runs forward and by meshlets. It writes the raster's light and each pixel's difference
  over the errors in a folder of `target/tmp` named for each box, and prints each material's light
  against Cycles'.
- Its materials are Lambertian, metal and black plastic, which Cycles shades as the raster does. A
  colored dielectric's coat isn't Cycles' layering
  ([ARCHITECTURE.md](../../ARCHITECTURE.md#reference-path-tracer)). The raster shares the paths'
  coat, and `path_traced_sunlight_matches_the_rasters` and the sky-light tests hold it to them.
- Only flat faces are glossy. The raster widens GGX's roughness where the interpolated normal turns
  across a pixel, against flicker, so its highlights on curved meshes aren't Cycles'.

## Judging a change by the render lab

`cargo gg render-lab` says how far the raster's light is from the path tracer's in each view of the
showcase's lab scenes, in numbers and pictures. Run it before and after a change to the raster.

```sh
cargo gg render-lab --check                     # every view, held to the baseline
cargo gg render-lab --scene sponza --view Walk  # one view, while working on it
cargo gg render-lab --view Walk --parts         # which part of its light is off
cargo gg render-lab --update                    # the change is kept: its scores are the baseline
cargo gg render-lab --time --check              # are frames as quick as the build kept?
cargo gg render-lab --time --update             # keep this build to time the next ones against
```

- `mean` is the number to lower: the mean error of the blocks that show a surface. The lab's number is
  its mean over the views. `cargo gg help render-lab` says what each score and part is.
- A mean can't see cloudy walls, flicker or sparks. Hold `patches`, `flicker`, `flash`, `crawl`,
  `grain` and `sparks` down too: on a wall, an eye finds a few percent of any.
- The second table is of what players have and a still view hides: light settling after a cut, the view
  at a render scale of 0.75 as it moves, and light in a world that moves. The showcase's
  `render_lab.played` says which views move and how. Its page shows the last moving frame beside the
  same view held still.
- `shows` alone is no gain: light that shows sooner and then drifts is worse to look at. Read it with
  `drift` and `settles`.
- Time a change to the frame with `--time`, which the scores say nothing of. It takes turns with another
  build, because a time drifts by a tenth as the machine warms. The build kept is this machine's own,
  so keep one before a change, or name another checkout's with `--against`.
- `-` says that a view has no such surface, not that it's right. Sponza and Bistro have no smooth
  walls, so read their `t.` and `e.` scores.
- FLIP hides what's shown black. A view that adapts is scored at the exposure it adapts to, and a dark
  view of a fixed exposure as it is.
- Open the page it writes, `target/render-lab/index.html`. The map shows where the raster is too
  bright, in red, and too dark, in blue. A score can improve as a part gets worse.
- Don't chase a difference below `noise`, which is the reference's own.
- `--check` allows each score the margin that `COLUMNS` in [table.rs](../../tools/lab/src/table.rs)
  gives it, at least ten times what two runs of one build differ by, or twice as a view moves.
- On a Mac, one view draws at a time, because its GPU has gone down under several processes. The lab,
  the GPU tests and `cargo gg gates` wait for each other's turns ([gpu_turn.rs](../gg-core/src/gpu_turn.rs)),
  and the lab ends its game at the GPU's first stall. A game run by hand takes no turn.
- Each view has a run of its own, because a view's bounce light settles within a few percent by
  what its run drew before. So a view scores the same alone as with the rest.
- Commit the showcase's `render_lab.scores` with the change that moves it. `--scene` and `--view`
  with `--update` rewrite only their own lines.
- With its references kept, the lab takes 13 to 25 s a view on an M5 Max, 85 for Bistro, and about 6
  minutes for all of them. A view's reference takes 3 to 10 minutes to trace there, once.
- A reference is traced again when its first 4 paths a pixel come out otherwise, which each run
  checks. So nothing needs `--fresh` but a change that only later paths show. What's kept stays for the
  builds that find it again, and `--references DIR` shares another checkout's.
- `cycles` holds a view's traced light to a still of the view by Cycles, in the showcase's
  `cycles` folder. It's all that sees a fault the raster and the paths share, such as in how models are
  read. After changing a view of `render_lab.ron` or its models, render its still again:

```sh
blender --background --factory-startup --python-exit-code 1 --python tools/blender/cycles_view.py -- \
  '{"game": "games/showcase", "scene": "render_lab", "views": ["Foliage"]}'
```

- `sponza` and `bistro` need `cargo gg --project games/showcase fetch`. Without their models, the
  lab skips them and says so, and `--check` fails unless `--scene` names others. After renaming or
  removing a view, `--update` drops its old scores.

To compare light by other means, `gg capture light.pfm` writes the view's as 32-bit floats, times the
exposure. `--view-mode path_traced --paths 4096 --timeout 600` writes the tracer's in the same
units.

## Tracing frames again

After changing a shader that traces rays (`trace.slang` and what it includes), or merging such
changes, trace the same frames again on a Mac. KosmicKrisp can lose a value a kernel holds across a
walk ([DEFECTS.md](../../docs/DEFECTS.md)), and each change moves how often.

```sh
GG_RETRACE=3000 cargo test -p gg-renderer --test gpu -- frames_traced_again
GG_RETRACE=30000 cargo test -p gg-renderer --test gpu -- "the_same: reflections"
```

- It draws `GG_RETRACE` frames by each of the paths' kernels, by bounce light's probes, by the light
  gathered at close range, and by traced reflections with and without lobes and lamps' shadows. Each
  traces by the GPU's hardware, as players' do, and then walking hierarchies.
- A frame that differs by a bit fails it, and it prints the kernel, the frame and how many pixels. A
  kernel that shows nothing fails it too.
- 3,000 frames take a kernel about 50 seconds on an M5 Max whose GPU other programs share. Without
  `GG_RETRACE`, the test is skipped.
- 3,000 frames find a fault of 1 frame in 1,000 19 times in 20.
- Every kernel has traced 3,000 frames with none wrong, by hardware and walked. Reflections over lobes
  used to fail in about 1 frame of 24,000: where only they fail, and once, trace them again before
  blaming a change.
- Paths in fog used to fail in about 1 frame of 1,000, at a pixel or three. Small edits to them, such as
  an axis for a lamp's inside, took that to 1 in 4.
- Where a kernel fails, have its walks hold less, as [trace.slang](shaders/trace.slang)'s header says.

## Profiling with Tracy

The `tracy` feature sends the engine's zones to Tracy (`cargo run -p sandbox --release --features
tracy`). Run the Tracy viewer of the release the root Cargo.toml names, and connect it to the app.

To capture a headless run instead:

1. Start `tracy-capture -o target/run.tracy`.
2. Run the app with `TRACY_NO_EXIT=1`.
3. `tracy-csvexport target/run.tracy` lists the zones' times. With `-u`, it lists each time a zone
   ran, when, and on which thread.

## Profiling on a Mac

Start with `gg status`, whose `frame_times` gives the last second's GPU time by stage. The renderer
names the stages in [plan.rs](src/frame/plan.rs). For the passes in a stage, don't trust Tracy's
times on a Mac: use Metal System Trace, which times each Metal encoder.

- KosmicKrisp's timestamps are good only at render passes' edges, and a pass's fragment work lands
  after its end. So Tracy's pass times blame the wrong passes.
- Writing the timestamps also idles the GPU about 4 ms a frame. Time builds without the `tracy`
  feature.

```sh
xcrun xctrace record --template 'Metal System Trace' --output target/run.trace \
  --env VULKAN_SDK="$VULKAN_SDK" --env VK_DRIVER_FILES="$VK_DRIVER_FILES" \
  --env VK_ADD_LAYER_PATH="$VK_ADD_LAYER_PATH" --launch -- "$PWD/target/release/gg-showcase" \
  --package <package> --headless --size 3024x1890 --frames 200
xcrun xctrace export --input target/run.trace \
  --xpath '/trace-toc/run[@number="1"]/data/table[@schema="metal-gpu-intervals"]'
```

- Encoders carry no pass names: match them to the graph's passes in order.
- KosmicKrisp runs a stretch of compute passes in one encoder. Split one by dispatching a pass
  twice; skipping a pass leaves later ones reading garbage, which changes their cost.
- The `graphics-compiler-spill-events` table gives each encoder's register spills, in bytes a
  thread. A spill needn't cost time: halving view shading's took none off it. Time a pass with
  its parts taken out instead.
- `MESA_KK_DEBUG=msl` prints the Metal source KosmicKrisp makes of each pipeline. A `scratch`
  array in it is a shader array indexed by a variable, kept in memory.
- An M3 slows by a fifth over a long run: compare builds by turns, over the same frames.
- A compute pass's threads run in step, in groups, so a thread waits out its neighbors' loops.
  A loop inside a loop, each of counts that differ a thread, costs every thread the longest of
  both. The path tracer's walk took 5 times as long for scattered rays as for neighbors' with a
  mesh's loop inside the scene's, and 2.6 times as one loop over leaner hierarchies. A read or
  a box test more in a loop's turn cost a twentieth beside that.
- Time frames after the scene has loaded. Bistro's image sky arrives about 120 frames in, and
  with it ambient occlusion and the sky's light: 7 ms more at 3024×1890.

## Capturing a frame with RenderDoc

```sh
renderdoccmd capture -w -d . -c target/captures/sandbox target/debug/gg-sandbox --headless --frames 60 --capture 60
renderdoccmd convert -f <capture> -c xml -o <capture>.xml
```

- The first captures frame 60 and logs `Frame captured` with the file's path.
- On Windows, give the executable as `target\debug\gg-sandbox.exe`: renderdoccmd launches nothing
  from a path with forward slashes there.
- renderdoccmd exits 0 whatever the run does, so read the run's log.
- The XML holds every object's name (`vkSetDebugUtilsObjectNameEXT`) and every pass's label
  (`vkCmdBeginDebugUtilsLabelEXT`).
