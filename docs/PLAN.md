# Plan

The roadmap. [AGENTS.md](../AGENTS.md) says how to keep it, under Workflow; the design is in
[ARCHITECTURE.md](../ARCHITECTURE.md).

## Done

Each phase's milestones, and what each deferred, are in git history.

- **Phases 0 to 2**: workspace, logging, Vulkan bring-up, events, layers, UI overlay (2026-10-20)
- **Docking, drawn title bars and 2D rendering**, between Phases 2 and 3 (2026-10-22)
- **Phase 3, runtime core**: ECS, scenes, undo, snapshots, determinism, replays, input (2026-10-24)
- **Phase 4, first mesh**: render thread, depth, uploads, glTF, shaders, RenderDoc (2026-10-26)
- **Phase 5, tool API and hot reload: v0.1**: the editor, `gg`, patches, Shards (2026-10-30)
- **Phase 6, projects and the editor on the tool API** (2026-10-31)
- **Phase 7, assets**: IDs beside files, renames, reloads, models in scenes (2026-11-01)
- **Phase 8, text and sound**: fonts, a game's UI, sounds, music (2026-11-01)
- **Phase 9, scripting**: Luau scripts, their debugger, mods, the hub, the showcase (2026-11-03)
- **Phase 10, cooking and the player**: its milestones (2026-11-03); its Linux check is under Open
- **Phase 11, networking beyond lockstep**: desyncs named, SyncTest, rollback, a server (2026-11-04)
- **Phase 12, render graph and PBR**: HDR, lights, IBL, cascaded shadows, Sponza (2026-11-04)
- **Phase 13, GPU-driven rendering**: culling, meshlets, a visibility buffer, TAA (2026-11-06)
- **Phase 14, 3D gameplay**: physics, characters, skeletal animation, Foxball (2026-11-08)
- **Phase 15, particles and linked prefabs** (2026-11-08)
- **Phase 16, gameplay systems**: state machines, joints, a game's UI, navigation (2026-11-08)
- **Phase 17, rendering looks**: bloom, grading, AO, height fog, a sky from its sun (2026-11-09)
- **Phase 18, the frame's finish and a game's widgets**: SSR, exposure, SMAA, DoF (2026-11-09)
- **Debug views** (2026-11-10) and **Ready for games** (2026-11-12), between Phases 18 and 19
- **Phase 19, world streaming**: cells round streaming sources, f64 positions, a world to cross
  (2026-11-13)
- **Phase 20, play across the internet**: codes, a relay, states by change, slow links (2026-11-13)
- **Phase 21, a game shipped to players**: cross-platform sessions, menus, invitations, stream fallback,
  relay checks, regional selection, local relays on demand, notices, symbols and optional macOS notarization (2027-01-02).
- **Phase 22, games of their own, and a sweep**: the engine reads no game's folder, `gg new`
  outside the workspace, Foxball deleted, the docs checked against the code (2026-11-15)
- **A polish sweep**: a README, leaner docs and comments, crates untangled, a prelude, faster
  frames and tests, cheaper CI (2026-11-17)
- **A reference path tracer**: ray queries over the models, shown and captured as `path_traced`
  (2026-11-18)
- **Debug overlays** in place of games' panels: stats, panels, lines in the world, shading
  channels and passes, `gg overlays` (2026-11-25)
- **Games played by their controls**: `gg actions` and `gg input`; four games played to their goals
  by agents (2026-11-26)
- **Change by asking, tried**: six games grown by five requests each under `gg run`; play on a copy
  of the world as edited (`gg set --play`); `gg wait` (2026-11-27)
- **Restarts in place**: edits to a game's types, fields, components or modules restart it inside
  its process from a snapshot (`App::hot`) (2026-11-27)
- **Saves answered in about 1 s**: gg builds patches itself on macOS (2026-11-27)
- **A 3D game grown by asking**: five requests in one process, each code save restarting in place
  (2026-11-28)
- **A networked game grown by asking**: Shards grown by five requests as two lockstep peers, which
  restart in place together, keeping their session (2026-11-28)
- **A game grown through scripts and UI files**: a tower defense grown by five requests, script and
  UI saves reloading live (2026-11-29)
- **Scripts read a game's UIs**: presses and changes are the engine's own input, recorded and sent
  like commands (2026-11-30)
- **Scripts added without Rust**: games load a folder of scripts, and a script added there loads as
  it's saved (2026-11-30)
- **Scripts read the player's actions**: a layer shares its actions' changes as the engine's own
  input, and `gg.action` reads them (2026-11-30)
- **Scripts hear their components come and go**: `added` and `removed` hooks; every demo shares its
  actions (2026-11-30)
- **Scripts receive events**: Rust code and scripts send an entity a named event, and its scripts'
  `received` hook gets it in the next tick (2026-11-30)
- **A game grown without Rust**: a game `gg new` made loads its `ui/` and `sounds/`, binds its
  actions from `actions.ron` and steps animation; files added to those folders load as saved
  (2026-11-30)
- **A game grown from files alone**: a survival game grown by five requests under `gg run` with no
  Rust edit (2026-12-01)
- **Script modules**: scripts share code through `require`, and a module's save reloads the
  scripts that require it (2026-12-01)
- **Scripts typed in editors**: luau-lsp types the engine's calls and a game's components; `gg run`
  and `gg new` set it up (2026-12-01)
- **Audit, first wave**: crashes and hangs reach `gg wait`; shipped games show fatal errors, pace
  themselves and refuse peers' edits; tool answers sized for agents (2026-12-01)
- **Audit, second wave**: scripts carry a game alone, with strings, enums, timers, music and saves;
  deferred edits, a time scale, camera rigs, 2D characters (2026-12-01)
- **Delve, a dungeon crawler in Luau**: tile maps as text whose solid tiles collide, foes, keys,
  doors and stairs, art and sounds generated by code (2026-12-02)
- **Tile painting in the editor**: a Paint tool draws, fills and erases the picked tile map's rows
  (2026-12-02)
- **Sounds seen**: `gg spectrogram` and its MCP tool, and the Assets panel's spectrogram
  (2026-12-02)
- **Delve together**: two players online from its menu; cameras owned by a player, `gg.ui.of` and
  presses by player (2026-12-02)
- **2D games through time**, a showcase scene each: paths, dialogue, platforms, bullets, parallax,
  hitboxes, flow fields, fog of war, a minimap, rewinding, carving, tile rules, isometric and lit
  sprites, dug worlds, tile light, schedules, a platformer motor, hordes, HD-2D, sand (2026-12-03)
- **The play area framed in the editor**: through the game's camera the view shows the game's
  window fitted and centered (2026-12-03)
- **Asset thumbnails**: the Assets panel shows textures, models and sounds' spectrograms, kept on
  disk until a file changes (2026-12-03)
- **Sound from outcomes**: `.sound` files of tones, noise and recordings rendered at load;
  `gg spectrogram --against`, `gg fit-sound` and `gg refine-sound`; the editor's spectrogram window
  (2026-12-03)
- **Phase 23 so far, for the colony flagship**: items and machines ticking at scale, drawn, hashed,
  saved and joined, in worlds made as explored, with colonists and mods (2026-12-03); terrain,
  `gg art`, roofs and caves (2026-12-04); floors and footprints (2026-12-05); building by walls,
  floors and turning, with the pointer as each player's input in Luau (2026-12-08); construction and
  hauls between stocks (`Haul`, `Stock`, `gg.post_haul`) (2026-12-08); rooms, roofs and doors, read
  by `gg.room_at` (2026-12-09); fields on tiles, in the showcase's `fields.ron` (2026-12-09)
- **A game's UI as files, and the front end**: gg-ui's language of nodes, styles, states, motion and
  themes; a title, menus, settings, rebinding, a pause and credits from launch to exit; HDR output;
  sound output, window surfaces and gamepads of the engine's own (2026-12-07)
- **The front end finished, and shipped games slimmed**: a cheap pause, levels opened behind the
  fade, button pictures in prompts, glyph fields, KTX2, HDR and message boxes of the engine's own,
  egui out of shipped games, packages compressed (2026-12-08)
- **What a player comes back to**: the main menu's Continue, levels locked until reached, and
  unreadable files moved aside with backups (2026-12-08)
- **A game's first launch**: shipped games open fullscreen, Reset returns to the graphics picked for
  the machine, files are written by a thread, and one identifier names a game's saves and bundle
  (2026-12-08)
- **A fuller mix**: sounds that loop from their entities, seamless loops, a limiter, volume sliders
  that follow the ear, a folder's sounds decoded at once (2026-12-08)
- **Better low settings**: textures as sharp below full resolution, and a shadow quality that trades
  fineness for speed and memory (2026-12-08)
- **HDR set by pictures**: a first run on an HDR display, and Settings' Calibrate display; UI files
  draw in nits (`light`) (2026-12-09); the peak and the paper white start from what Windows says of
  the display, which the peak's picture tells its own peak (2026-12-13)
- **A launcher**: a run of the game's executable in a small window of its own, which starts the
  game with `--launched` and waits for it, with Settings' new rows: Custom picked back, sound off,
  the output device, the GPU, and the button prompts (2026-12-13)
- **gg-engine split in three**: gg-world and gg-sim under gg-engine, internal lifecycle calls
  sealed, gg-sim's drawing halves in gg-engine's `draw`, every code declared in a `codes.rs`, and
  `Context` in parts by concern (2026-12-11)
- **Faster macOS rebuilds, columnar loading and script ergonomics**: gg builds patchable
  executables itself on macOS without dx, direct columnar scene and snapshot loading without
  `Value` trees, incremental dirty-scene checks, order-free script folders, `gg.tile_seen`, and
  `gg.entity` field clears (2026-12-11)
- **Ticks on their own thread**: layers split into frames and tickers, ticks and scripts on
  `gg-tick` while windowed frames draw a copy of the world copied by what changed (2026-12-12)
- **Shadow maps kept between frames, and TAA that upscales**: a frame draws only the tiles of each
  cascade's map that the view comes to read or where what holds still changed, and what moves over
  a copy of them. Under TAA a view drawn below its size resolves at its size (2026-12-12)
- **Paths traced without ray queries**: gg-bvh's hierarchies, built on the CPU and walked in the
  tracer's shader, so Macs show and capture `path_traced` (2026-12-12)
- **Text past Latin**: glyphs baked as text first draws them, fallback fonts with Noto Sans Arabic
  and Hebrew, and text that runs both ways by gg-bidi's UAX #9 (2026-12-13)
- **The tracer's light through glass**: glass and blends traced, the sky and emitters by MIS,
  micromaps; the raster's glass shows what's behind it (2026-12-14)
- **The showcase in fewer scenes**: a camera's own Environment, and scenes of views picked by a
  bar or keys; 69 gallery scenes to 40, each feature shown once (2026-12-14)
- **Paths traced as Cycles renders them**: textbook paths, emitters lighting what they face and
  nothing clamped, held pixel by pixel to Cycles' renders of the Cornell box;
  KHR_materials_specular's factor (2026-12-14)
- **Bounce light (DDGI probes)**: shared `TracedScene` over 4-wide walked BVH or ray queries,
  three toroidal 24×12×24 probe cascades with geometry-only irradiance, sky visibility and specular
  occlusion, `Environment::bounce_light`, opt-in `App::bounce_light()`, `"Global illumination"`
  setting, `bounce_light` view mode and pass, and GPU regression tests (2026-12-18)
- **Bounce light held to paths**: probes that converge, bounce light on in few updates, stand at
  walls, weigh the sky they see and find changed lights and meshes, with a fourth, finer cascade
  (2026-12-24)
- **Paths ended and lit by chance, exactly**: pbrt's Russian roulette and one light a point, held to
  Cycles in the box lit by point lights and the sun (2026-12-15)
- **Rough metals as Cycles renders them**: a metal's light scattered more than once, as Cycles'
  Multiscatter GGX adds it from its own tables, held to Cycles in a box of rough silver and gold
  (2026-12-15)
- **The Cornell boxes in the showcase**: one scene with a view of each box the paths are held to,
  for the editor's Render; a view swaps its box in as a prefab, its model written from the test's
  file (2026-12-15)
- **The render lab**: `render_lab.ron`, 14 views of hard cases of photoreal rendering, from a
  courtyard to skin and glass, two of them up close, their models made in code by the showcase's
  tests (2026-12-23)
- **Dielectrics as a coat over their base**: the Principled BSDF's specular, held to Cycles in a box
  of black plastic, over a Lambertian base, the light between them summed in closed form and held
  to Heitz et al.'s walk on the coat's microsurface, simulated in f64 (2026-12-15)
- **The raster's metals as Cycles renders them**: a metal's light scattered more than once, as the
  paths take it from Cycles' tables, in place of fits to a random walk; the raster's lights held to
  Cycles pixel by pixel in a box of rough gold (2026-12-15)
- **The raster's dielectrics as the paths' coat**: one BRDF for the raster and paths traced, from
  one buffer of the coat's tables; the sky's light by the coat's albedo (2026-12-15)
- **The sky's irradiance summed exactly**: each texel of a level by its solid angle, where
  sampling blurred the horizon; a Lambertian surface's sky light held to the paths' (2026-12-15)
- **The sky's reflections along each view's own lobe under TAA**: taps turned each frame, from the
  cube the sky is prefiltered from, held to the paths at glancing views and in a bright window's
  stretched reflection (2026-12-15)
- **Textures and normal maps as Cycles renders them**: paths held pixel by pixel to Cycles in a
  textured box: tiles, normal maps on Lambertian and metal faces, metallic and roughness from
  maps, and a patterned emitter; GGX reflects nothing where a normal map turns the normal from
  the view (2026-12-16)
- **Smooth meshes as Cycles renders them**: paths held to Cycles on coarse smooth spheres, their
  shadow rays lifted off facets near the terminator as Cycles' Geometry Offset lifts them, and
  normal maps in MikkTSpace's frame as interpolated, in the raster too (2026-12-16)
- **The raster's normal maps as Cycles renders them**: held pixel by pixel in a box of maps seen
  near grazing, lit from behind and on a smooth sphere; GGX reflects nothing where a map turns the
  normal from the view, and a model takes no light from behind its surface, of the sky too: its
  diffuse by a closed form of the hidden sky's light, its reflections by TAA's taps, or without
  TAA by GGX's lobes as linearly transformed cosines (2026-12-16)
- **The split sum weighed by each view's own lobe**: without TAA, the sky's reflection looked up
  along GGX's lobe and scaled by its shares of the sky and the ground, held to the paths on
  ceilings, walls and floors seen at a glance and under a hazy horizon (2026-12-16)
- **Glass as Cycles renders it**: glass in a volume (KHR_materials_volume) refracting by its IOR
  (KHR_materials_ior) as the Principled BSDF's glass, smooth or rough, darkened inside by Beer and
  Lambert's law; thin walls as its Thin Wall, OpenPBR's slab; each held pixel by pixel to Cycles in
  a box, and rough glass keeping light whole in a uniform sky, where Cycles' gains up to 18%
  (2026-12-16)
- **The raster's glass held to the paths**: solids bending by Snell's law and darkening by Beer and
  Lambert's law through a copy of the view, rough glass blurring by GGX's own lobe, glass casting
  its colored light into the sun's shadows and reflecting what the view shows, and what blends
  split at the nearest glass, a fragment at a time (2026-12-16)
- **Image skies as Cycles renders them**: paths take an image sky's light from the image, its sun
  included, and draw ways toward it by exact chances over its texels; held pixel by pixel to
  Cycles on open ground under a sky made in code (2026-12-17)
- **Hybrid ray-traced reflections, grazing normals, TAAU and temporal DoF**: smooth
  meshes' grazing normals adapted in the raster, tangent-plane SSR with early mover motion and
  indirect ray-traced miss fallback over the shared traced scene (ray queries and walked BVH),
  TAAU disocclusion and mip-bias polish, skinned previous-frame limb motion, and temporal CoC
  resolve under TAA (2026-12-18)
- **Volumetric fog stability, bokeh depth of field and glowing 2D tiles**: 8 px froxels (capped at
  240), middle-froxel reprojection, antithetic pairs and an 8-frame cycle; height-scaled DoF gather
  with bilinear taps, conservative silhouette alpha and bilateral prefilter, plus Lab's bokeh bulbs
  and plaque; `Tile::glow` for blooming 2D tiles with Caves, Fortress and Fields' flames (2026-12-18)
- **Rendering polish sweep**: exact per-bin log2 luminance auto-exposure histogram (64-bit carry in
  32-bit atomics, no bin-boundary cycling); ray-traced `verified_sky` specular occlusion removing
  mirror-floor AO contact halos under `ray_traced: true`; single-fog and single-haze radiative
  transfer across SSR, RT reflections and glass; and TAA swing-driven blend floor, same-surface
  neighbor wake priming and gamut-clamped symmetric chroma stabilization (2026-12-19)
- **Showcase art pass**: `looks/ortho.ron`, 14 `gg art` recipes
  (baked 2D sheets and 5 sculpted 3D desert-canyon GLBs), 2D PBR lighting rigs and physical
  `Sky::Atmosphere` horizon haze upgrading all seven D-grade scenes (`climb`, `caves`, `colony`,
  `factory`, `village`, `talk`, `world`) to B+/A- with freshly recorded `crossing.recording`
  (2026-12-19)
- **Shadows of point and spot lights**: tiles of one atlas, sized by what the light covers on
  screen and kept while it and its casters hold still, in models, sprites, glass, fog and ray-traced
  reflections; nothing inside a light's `radius` shades it (2026-12-23)
- **2D art pipeline**: looks with light, ink and palette, a platformer's `side` view, rigs' clips
  baked to frames that `World::baked` plays by name, backdrops that repeat, and `gg art view`
  (2026-12-22)
- **The engine's own modeler**: `.model` files of shapes that blend, cut and repeat, with paint,
  patterns, bones, reaching limbs and clips, meshed with sharp edges and read wherever glTF is, by
  games, hot reload, packages and sprite bakes. `gg art model` shows one from all round and names
  what hides, floats or is too thin (2026-12-22)
- **Ground that joins, without Blender**: `gg.ledge`, `gg.ground`, `gg.cliff` and `gg.sides` make a tile
  map's 16 pieces from one function, cut so that they meet, their seams checked by line. The
  showcase's terrain is made of them, and Blender's modeling kit is gone (2026-12-22)
- **Ready bodies**: bipeds, quadrupeds, flyers, crawlers, blobs and serpents at any proportions, rigged,
  with 78 clips between them. An artist dresses one, and capes and tails swing by themselves (2026-12-22)
- **All the showcase's art from text**: its 15 last Blender recipes are `.model` files, skies and the
  desert's landmarks included, built in under a minute. `gg.floor` and `gg.wall` make tiles that repeat,
  and a recipe's `still` bakes a body standing. The engine's Blender workers, library and recipe stage
  are gone; Blender renders only the tracer's references (2026-12-22)
- **2D characters that walk**: a `Gait` on whatever moves plays its character's clips, by name, as fast as
  it goes and facing that way. The showcase's villagers, colonists, hero,
  climber and miner walk by it. Clothes no longer tear between limbs (2026-12-22)
- **Colonists that work**: a job's `JobClip` names what its worker plays there, and a load is carried and
  held. Bipeds dig, build, tend, carry, hold, eat and sleep, and tools show only as they're used. The
  showcase's colony, building and fields scenes play them all (2026-12-22)
- **Pixel art as text**: `.px` files of palettes, parts, frames, clips and joining ground, drawn by
  `gg art draw` and a recipe's `draw` stage, checked against pixel art's rules, and posed by 3D
  models when wanted (2026-12-22)
- **Styles, held to professionals' art** (2026-12-23). Seven styles are part of the engine, each a look, a
  kit and rules: 1-bit, tiny pixels, flat 2D, toys, toy people and beasts, realistic ground and HD-2D.
  `gg art compare`, `style` and `lineup` hold new art to a reference. Agents who read only the rules drew
  51 pieces that four blind judges, agents too, set beside a professional's: two couldn't tell them apart.
- **Models and clips to match** (2026-12-23). Flat-sided parts mesh as their own faces, so a toy truck draws
  1,268 triangles. Ground bakes a pixel at a time, without a mesh. Bodies coil, hold and strike as an
  animator's do. `.px` files share kits, and a pixel font is text.
- **Words as part of the art** (2026-12-23). Five fonts of the engine's own, drawn as text in `.font`
  files; outlines and shadows on a `Text` in the world; rules for names and signs; and keys in prompts
  as caps that lie as on a keyboard, in every demo.
- **Raised walls that join themselves** (2026-12-23). A map says where a wall stands, as `Joins::Walls`,
  and its top, face and joins follow. `gg art draw` makes the 16 pieces from a top and a course of bricks.
- **The showcase in those styles** (2026-12-23). 30 scenes have new art, and "Art through the eras" shows one
  square in five styles.
- **Art that rebuilds in seconds and says what's wrong** (2026-12-23). Sheets are trimmed to their poses, half
  the showcase's pixels. A bake draws again only the models that changed. Kits take a game's own colors, heads
  and faces, and `.px` files repeat areas and patterns. Faults that passed unsaid are told, thin parts among them.
- **Rounded edges that stay smooth as the view circles them** (2026-12-23). TAA follows a turning surface's rim
  rather than the surface inside it, and a view that stops settles in one cycle of its offsets, not about five.
- **GPU and CPU performance sweep**: indexed meshlet culling on non-mesh-shader GPUs via transient
  `BufferUse::Index` buffer and core `vkCmdDrawIndexedIndirect` with first-vertex provoking,
  parallel workgroup `offsets_main` and packed multi-instance `meshlets_main`; color grading
  folded into tonemapping via 8-byte BDA (dropping bloom's last pass and TAA's extra resolve write
  on graded views); pooled chunk-local tile-world sprite cache; 2-pass parallel `draw_items` on
  `jobs::join`; and `TileLegend` `OnceLock<Arc<LookupTable>>` caching across `TileMap` and
  `TileWorld` (2026-12-19)
- **Startup, simulation and hygiene sweep**: lazy per-pass and 25-variant per-shader pipeline
  creation unified in `prepare_pipelines` (cutting eager startup from 103 pipelines to 1 and cold
  M5 Max startup 2.35–2.79×); revision-keyed `Arc<Template>` prefab cache; lockstep multi-source
  BFS network removal and in-index `most` reach guard; macOS `jobs::start` Mach sleep settle;
  unregistered-`Sprite` straight-down view skip; and pruned completed `plans/` proposals
  (2026-12-19)
- **Resource reuse, sky, streaming and quadratic sim sweep**: deferred GPU free lists for bindless
  texture slots (set 0 binding 3 handle-to-slot table), material rows (row 0 fallback) and meshlet
  bounds; O(1) tombstone-free particle `RingTable` and `FreeBlocks`; unturned image sky
  prefiltering with shader `sky_way` lookup rotation, 2-pass multi-workgroup sun search, 128 px
  minimum specular cube and sky-less frame release; chunked spatial `CellIndex`, kept-listing case
  checks, evicted cell text drop and cell asset refcount unloading; bulk `TileEditsBatch`,
  chunk-indexed `FootprintIndex`, room-scoped roof and `TileFields` outdoors invalidation, and CSR
  `HurtGrid` hitbox resolution (2026-12-19)
- **Hot-frame rendering, light indexing, sprite sorting and ECS/colony scale sweep**: forward
  `CompareOp::EQUAL` depth reuse across `DepthFirst` and `Visibility` passes with SPIR-V discard
  detection and sharp-bilinear `sprite_cut` parity, large-triangle forward routing, rough-glass-only
  behind-glass mip pyramid, and mirrored opaque draw coalescing; incremental multi-scale 3D light
  spatial index, single-pass `LightSummary`, sticky >4,096 hysteresis, and per-cluster top-128
  bitonic light cap; `Table::is_id_sorted`, zero-alloc LSD radix sprite sorting, `all_placed` GPU
  sprite fast path, `World::spawn_batch`, and bulk columnar scene commits; shared slot-indexed
  `ModelNodes` cache across animation and skinning, per-level colony open-job counts, and shared
  tile-search `BlockPool` (2026-12-20)
- **ECS, simulation, UI, scripting and tooling hardening sweep**: bitset-indexed table scans,
  `MAX_HIERARCHY_DEPTH`, byte-bounded undo logs and snapshot hygiene; reservation-tracked colony
  hauls, ambient-independent tile fields and band-scoped physics/corridor navigation; whole-paragraph
  BiDi wrapping/selection and multi-state UI styles; cached Luau metatables, wakeup-counted mod
  deadlines, interned `ActionSymbol`s, recovery close and `PROTOCOL = 9` child caps (2026-12-20)
- **Luau VM, physics, networking, editor and OS security hardening sweep**: calibrated hash rehash,
  `table.move`, `SETLIST`, `^`/`math.pow`, `TerrainGen`/`TileGen` refill and rerun charging with
  runaway per-pass caps; dirty-body physics stepping, exact mesh/tile-map/physics memory accounting,
  and roof-hidden showcase piles; `gg-server 11` incremental names, zero-alloc peer ticks, RFC 7675
  consent probes, refusal half-close/bucketing, catch-up presentation, vacant-slot parity and
  confirmed client asks; in-place `Option`/enum/Euler reflection, live `ModelNode` handle undo,
  lazy visible-tree and draw-ahead remote Inspector, local play-only edits, background editor
  scanners, monotonic API holds, owner-only DACLs, sealed Linux `memfd` views and `cfg`-ignored CI
  skip tests (2026-12-21)
- **Protect authored work** (2026-12-21). Recipes stage their outputs and roll back failed builds.
  The editor keeps separate recoveries. Agents can identify edits at risk after a crash.
- **Hot reload** (2026-12-21). Local restarts keep matching game draws across asset reordering.
  `gg run` tracks embedded files across builds and checks macros for callbacks and retained state.
- **Platform coverage** (2026-12-21). CI checks native patches on every desktop platform.
  `gg gates --hardware` checks GPU paths and frame allocations offscreen or in a window.
- **Long editing sessions** (2026-12-21). `gg run` bounds loaded patches and detects changes to
  small game sources and embedded inputs even when saves preserve timestamps.
- **Collaborative restarts** (2026-12-21). Rebuilds wait for every peer's final snapshot.
  Local restarts keep undo and redo, deletions too, and protect other authors' edits.
- **Coding agents** (2026-12-21). Claude Code, Pi, Codex and Antigravity share the engine's
  skills, subagents and MCP tools in the workspace and in games made by `gg new`.
- **Live editing and checks** (2026-12-21). Edits keep entity IDs across worlds and refused batches
  leave the world intact. Checks verify the binary and its log. Pixels and presses verify their view.
- **Testing a change in play** (2026-12-21). Agents can locate a field, measure peaks and edges
  through a jump in one call and guard the edit against changes in either world.
- **Shared observations and edits** (2026-12-21). The editor and tools track the same scene,
  reload and drawn frame. Local edits can preview a batch and reject a stale revision.
- **Repeatable checks** (2026-12-21). Games keep UI, recipe and peer scenarios. Agents can wait
  for one rendered revision, recipe publication, texture load or range of settled ticks.
- **Faster drawing and checks** (2026-12-21). Frames reuse unchanged world data and track image
  lifetimes. Pixel probes read one texel, native builds refresh one binary and gates keep separate logs.
- **Car paint in the paths** (2026-12-23). A dielectric's coat reflects by its own IOR and specular
  color, and paths trace a clearcoat over any material, losing none of a white sky; held pixel by
  pixel to Cycles in a coated box.
- **Car paint and cloth in the raster** (2026-12-24). The realtime view draws clearcoats, sheens and
  specular colors as paths trace them, by shaders that only such materials take. A clearcoat and what's
  below it each have traced reflections.
- **Cloth in the paths** (2026-12-24). Paths trace KHR_materials_sheen over any material, as Cycles'
  sheen, held pixel by pixel to Cycles in a box of velvet and cotton.
- **Leaves that pass light** (2026-12-25). Materials let diffuse light through as
  KHR_materials_diffuse_transmission has it, in paths held to Cycles and in the raster, so the lab's
  leaves glow with the sun behind them.
- **Rays by a Mac's own hardware** (2026-12-25). From the M3 on, every kernel that traces does so by
  the GPU's ray tracing units, inside Vulkan's shaders, so Bistro's frames take 26% less of an M5
  Max.
- **The render lab** (2026-12-23). `gg render-lab` scores the raster's light against the path
  tracer's in the views of real scenes, shows where it's off, and holds a change to a baseline. It
  scores views as they move and settle too, and times frames against another build (2026-12-25).
- **Lights with a size in the raster** (2026-12-24). Lamps' spheres and the sun's disk cast penumbrae
  that widen with distance and make highlights as wide as they are, held to paths traced. An image
  sky's sun takes its angle from the image.
- **Dynamic resolution** (2026-12-25). A view under TAA draws smaller, down to two thirds of its scale,
  to hold 60 frames a second, and a player can turn it off.
- **Light in the air** (2026-12-25). Bounced light reaches fog, particles can be lit, and paths trace fog,
  held to Cycles. A photographic tonemapper suits worlds lit like real places.
- **Bounced light that keeps up** (2026-12-26). It settles within seconds of a cut to another scene, and
  follows doors, screens and swapped materials within about one.

## Open

- **Bistro at 60 frames a second at a render scale of 0.75**: a settled view at 3024×1890 on an M5 Max
  takes 24 ms there, a Retina screen's default. So dynamic resolution draws it at 0.5, in 16.4 ms.
  Without reflections it takes 16.6 ms at 0.75, and 23 at 1.
  - The 24 ms are shading 6.6, reflections 5.9, fog and glass 3.9, antialiasing 2.2, probes' updates 2,
    occlusion 1.5, and culling, visibility, shadow maps and what comes after 1.7.
  - About 10 ms doesn't shrink with the render scale. Antialiasing takes more at a lower scale, the
    probes' rays keep taking 1.7 ms, and glass's shading keeps 1 of its 2.1.
  - Of antialiasing's time, a quarter goes to the images of what each offset drew. Not writing what an
    offset drew alike a cycle before took nothing off.
  - Of occlusion's stage, its own pass takes 0.6 ms, the back faces that reflections read 0.45 and the
    normals 0.4.
  - Five ways to do less were tried, and each costs the picture more than its time is worth:
    - One lamp's penumbra a pixel a frame, for all that show: 0.9 ms less, but grain that stays
      ([DEFECTS.md](DEFECTS.md)).
    - A third of the reflected rays averaged where a reflection is under a fifth of the light shown: 0.3
      ms less. But 32 frames after a view stops, the lab's foliage is a tenth farther off.
    - A stop of the probes' updates in a still view ([DEFECTS.md](DEFECTS.md)).
    - Half the steps through the view's depth for what glass reflects: up to 0.3 ms less. But it tears the
      reflections of what no ray finds, such as cut sprites and meshes that a game shades itself.
    - One probe in place of eight for occlusion: 0.1 ms less, but the lab's window room strays 1.7%
      farther.
  - Of shading and glass, all lights take about 5.5 ms, 3.6 of it their shadows
    ([DEFECTS.md](DEFECTS.md) has a fix). The sky's and bounce light take about 4, 1.4 of it the
    look-ups in probes. Those at half the view's size would save under 0.5 ms, by estimate.
  - Reflections' rays end at a roughness of 0.5. At 0.42 they would save another 0.7 ms, for light 1%
    farther from the paths'.
  - Rays could end at 0.33 where a surface shows little of what it reflects, as a dielectric does seen
    head-on. That would save 1.3 ms, still or walking, for light 0.4% farther. But the render lab's
    Glossy hall would stray 5% farther, as its oak loses the windows' sheen. So it needs a setting of
    its own in `Reflections`, or rays that end where a reflection is a small share of the light shown.
- **Skin in the paths**: a random walk below the surface, held to Cycles in a box. A first try's kernel
  lost writes on KosmicKrisp in 1 or 2 of 3,000 images. The raster's follows it.
- **Reviews left**: lights of a size in the raster, clearcoats and sheens in the raster, and the light
  gathered at close range had no second reader, or one that didn't finish.
- **Light gathered at close range, on by default**: `Settings::gathers_light` holds the render lab's
  views to the paths, but takes Bistro's frames 1.3 times as long at 3024×1890 on an M5 Max,
  and its noise fails four tests of still views.
  - Its rays go by the light probes found, which clears its clouding and sparks.
  - What it holds over frames starts over as dynamic resolution changes the drawn size. Its images need
    to be as big as the most the view is drawn at, as occlusion's are.
  - In Bistro at 3024×1890 it adds 12 ms to a frame of 35, and 7 to one of 24 at a render scale of 0.75.
    Its rays and the light of what they hit take 12 and 7, and its blurs and means 2 and 1. Occlusion
    and shading then take 3 and 2 less. When rays were walked, lighting what they hit took a fifth of
    their time and going on past near hits a seventh, or nearly half together. So fewer lights a hit,
    or no bounces under a pixel's width, save a part of it. Taking the color the view showed where a
    hit is on screen made the frame slower: other rays of a SIMD group light theirs all the same.
  - Its blur leaves a contact's foot too bright: under the lamp room's vase, 2.5 times what unblurred
    rays find. Blurs narrowed further brought specks back along the edges where walls meet.
  - Its light still lags in two places. The faint part of a moved thing's shadow, under 40% of the light,
    stays for seconds. A corner that probes don't see into starts from their light as a turning view
    uncovers it: 22% too bright by the lamp room's dresser, and 3% 16 frames after the view stops.
  - Trace a cell far only, and past it take the probes' light by direction. They keep their share of the
    sky so (`sky_share` in `shaders/bounce.slang`), and still need an octahedral image of the radiance
    they find. Most rays then light no hit.
  - Sponza's sky light under cornices needs a reach of 1 to 2 units. By a model of its darker half, rays
    0.5 far leave 1.28 times the paths' sky light, 1 far 1.16, and 2 far 1.03.
  - Light near hits only, and draw only emitters within a cell.
  - Then time it by turns with the machine idle, and turn it on.

**Phase 21** closes once two people on other networks, one on a phone's hotspot, play a match of
Shards' shipped builds through the rented relay (`--relay`, the host printing its code).

- Its numbers are read from both ends' logs and the relay's, and what they call for is fixed.

**Phase 10** closes once the sandbox is checked by hand on Linux:

- gamepads and their rumble;
- `Context::pick_file`'s dialogs;
- the drawn title bars;
- a torn-off window moved by its tab bar (X11 moves windows asynchronously);
- swapchains as windows resize, and whether Mesa's stretch them while they lag;
- on Wayland, whether the frame in flight after a maximize presents at its old size.

How new features are prioritized while every subsystem stays malleable is in
[ARCHITECTURE.md's Goals](../ARCHITECTURE.md#goals).

## Roadmap

**The showcase** sets what the engine builds next: each feature is polished in its scene. Flagship
games are on hold. What they ask of the engine is under Deferred, in Flagships.

**2D games through time.** Each era's demo, a repository of its own, asks for what its games need.
Each era's features are under Done, as showcase scenes. The engine's one-file demos in `games/`
stay as templates and tests.

| Era | Its games |
|---|---|
| Late 1980s | Zelda, Mario, Dragon Quest, Gradius |
| Early 1990s | Sonic, Super Metroid, Street Fighter II, Dune II, SimCity, Lemmings |
| Late 1990s | Diablo, StarCraft, Fallout, Age of Empires |
| 2000s | Worms, Dwarf Fortress, Braid |
| 2010s | Terraria, Stardew Valley, Celeste, Dead Cells, Vampire Survivors |
| 2020s | Octopath Traveler, Noita |

## Deferred

### Flagships

Each flagship is a repository of its own, made by `gg new` when its work resumes.

| Deferred | Add when |
|---|---|
| Phase 23, a colony and factory flagship seen from above, in the line of Factorio and RimWorld. Its scale: a million items moving and 100,000 machines at 60 ticks a second, deterministic, a tick within 8 ms; a world billions of tiles across, made as it's explored; a second player joining mid-game. Billions is tiles and per-tile fields, never entities: a billion entities at 32 bytes is 32 GB. Milestones 1 to 15 are under Done | Flagship work resumes |
| Its first hook, chosen 2026-12-03: heat, gas, liquid and fire on every tile, drawn in 2D as water, smoke, heat shimmer and firelight over the tile world's lit sprites | The colony flagship resumes |
| Its second hook, mods made by players' own agents: mods carrying sounds, textures and models, decoded at load in shipped builds; mods reloading as they're saved; a modding switch serving a narrow tool API (reading the world, captures, logs and reloads, never a save's edits); luau-lsp types and an AGENTS.md for mod authors | The colony flagship resumes |
| Layers to dig into: a `TileWorld`, its fields and a `PathGrid` in depth, and a view that reads them | The colony flagship's slice plays |
| A flagship seen from the side that digs and fights, in the line of Terraria and Hollow Knight | Flagship work resumes |

Defects are in [DEFECTS.md](DEFECTS.md).

### Agents and tools

| Deferred | Add when |
|---|---|
| A coding agent built into the editor | One built in serves the user better |
| Results as data: `gg build` and `gg test`, codes on dependencies' warnings, an error's entity and scene line as fields | An agent needs them unparsed |
| MCP resources, prompts, progress and roots; tools for `hello`, `view`, `patch`, `note`, `quit` | An agent needs one |
| Tokens for clients without the session file, grants narrower or kept to one scene, the project in `hello` | A client on another machine, or kept to less |
| RenderDoc captures through the tool API, several a run, after streaming, with synchronization validation | An agent needs a frame's GPU work |
| Captures on macOS, and of the editor's view (`api.no_view`) | Someone captures there |
| More through the API: each pass's GPU time, shadow draw counts, exposure, streaming, sounds playing, mods loaded, a run's last event, each log line's tick, the stats overlays' numbers | An agent needs it |
| More debug overlays: a script's own, after a `gg.draw_line`; wireframe and overdraw views; sprites and lines counted apart; the stats and panels in a capture's image; a game's own key for the bar; a server's round trips, which its links don't time; a pad gone; a cast's ray and hit; skeletons and axes over their meshes, which needs depth modes; lights in their own colors; colors kept apart from a game's; sounds while paused | A game or an agent needs one |
| Debug views of lights per cluster, shadow cascades, TAA's history and the navmesh; `gg pixel` at its sources' precision | They need debugging by sight |
| Full tick readings beyond peaks and transitions | A trial needs the trace between peaks |
| Confirmed network samples, edit previews and revision checks on the host | Agents test or share edits across peers |
| Scene locations for inherited and nested values, including prefab overrides | An agent needs the source of a field beyond a scene's explicit scalars |
| Follow a recipe output to the first frame that sampled it, including streamed models and maps | A texture load and a rendered revision cannot verify a visible change |
| Compare pending script events and random state across peers in addition to the world hashes | A prediction check needs to detect a difference before it changes a hashed field |
| Through the API: `gg mv` with the ID file; in 2D, the way from one entity to another and the pixels a unit; a world reset to its scene file, without what code made | An agent loses IDs, aims by stick or resets a world |
| A game's rules through the API, as `gg actions` gives its controls: what its enemies do, what wins | An agent plays a game it's given no goal for |
| Steps while minimized (`api.paused`); requests, and the compositor, answered while a dialog or a script's stop holds the main thread | A tool needs them |
| `gg fetch` of archives, and a scene's load of an unfetched file saying `gg fetch` fetches it | A project fetches an archive, or someone is lost |
| Cleaning up old JSON logs and a killed run's patch libraries | They pile up |
| `gg run` restarting on crashes from data and on manifest edits | Data crashes a game |
| `gg run --peers 2` passing a game's flags such as `--paused`, which `engine.args` refuses now; the peers' windows placed apart; a restart keeping the overlays' bar open and the Inspector's pick | Someone runs peers paused, or a restart loses their place |
| `gg run --peers 2` windows apart, through a relay or embedded; an app's name and run defaults in a manifest, the sandbox's too | Someone needs them |
| `gg input` clicks that leave the OS cursor ungrabbed | An agent plays a game through it while someone works at the desk |
| Restarts in place for rollback peers and for `gg rebuild --fresh`; one keeping the device, pipelines and textures | Rollback peers or fresh starts are edited often, or a restart's 130 ms grows |
| gg building patchable executables and patches itself on Linux and Windows too, saving dx's stages and patching a layer type a restart added (DEFECTS' Tools) | Someone works there to check it |
| Through the API: `cast` of a shape | An agent needs one |
| `gg status` reporting a crash or hang since the last `gg wait` | Agents check status between waits |
| `entities` paged by the last ID listed, so pages hold while the game plays | An agent pages a playing game's entities |
| Log lines over the API without `filename`, `line_number` and `threadName` | An agent's context fills with log lines |

### Shipping and CI

| Deferred | Add when |
|---|---|
| Windows signing in ship.yml, with an EV certificate or an Azure Trusted Signing account (`gg ship` signs with `GG_SIGN_CERT`); a bundle's identifier from `App::identifier`, and a name other than its package's | A game ships to players on macOS or Windows, or under another name |
| A Linux desktop entry, without which Wayland shows no window icon; minidumps of native crashes, which log nothing | A game ships with an installer, or crashes outside Rust's panics |
| `gg ship` of a game without code, as the reference player under its name | A game has no code of its own |
| Faster development builds: the engine as a dylib, every dependency optimized (.cargo/config.toml names those that are) | Rebuilds or debug physics get slow |
| Move shared draw data into a crate that world and simulation tests can use without the renderer | Rebuilding those tests after changes to render passes slows iteration |
| Debug events compiled out of shipping builds, which keep them for agents (`release_max_level_debug`) | They cost a shipped game |
| CI: GPU tests and live edits of a rendered game on Windows and macOS, windowed frames' allocations, captures' names, time gates | A runner with a GPU, or a break CI misses |
| ship.yml's caches; micro-benchmarks | ship.yml runs more than weekly, or a hot path gets a target |
| Faster CI builds: rust-lld on Windows (−9 to −16 s a job), gg-engine's four one-test binaries as one (−2 to −6 s) | CI's minutes or waits matter more |
| Tracy: thread names on macOS, egui's own scopes (`profiling` 1.0.18 takes tracy-client 0.18) | Someone profiles on macOS, or `profiling` moves to 0.19 |
| A clean exit on Ctrl+C in windowed runs; layers pushed and popped mid-run; a layer reading and drawing in one loop | A console ends runs, or a tool needs it |
| Hand checks: Windows' frame on Windows 10 and across monitors of mixed scale; the cursor's grab on Windows and Linux | Someone is at such a machine |
| Devices without BC (ASTC) or D32_SFLOAT depth, and compute where the one spare compute family takes uploads | A target device is such |
| Host image copy, and meshes written straight to GPU memory (ReBAR, unified memory) | Either measures faster |
| Android: `android_main` in a `cdylib`, a small crate of its own, the one exception to a thin `main` | The engine targets Android |
| Crates split from gg-engine: `gg-assets` (cooked formats the cooker shares), `gg-scene`, `gg-physics`, `gg-audio` | The cooker builds without the engine, or a part gets a second user |

### Rendering

| Deferred | Add when |
|---|---|
| The graph ordering passes by use and dropping unused ones; image passes on the compute queue; one submit a queue | Games add passes, or a profile shows them |
| Limit the threads that make pipelines | A limit improves startup or reload on a target device without delaying the first frame |
| `*IndirectCount` draws, one a pipeline, none recorded a run; visibility kept per slot and meshlet across frames | The render thread outlasts the GPU |
| HDR from the OS: the peak's and the paper white's defaults from Wayland's color management, and HDR offered on Windows only with the display's HDR mode on (DEFECTS' Windows and the dock) | Someone can test on a Linux HDR display, or a player without HDR sees the setting |
| Culling shadow casters by what's hidden, spots by their cones, blended draws, the canvas, layers' own meshes | A profile shows them |
| Less work a frame: lights that changed, rows that left tables, culling in place, IDs only when picked | A profile shows it |
| The render scale in Luau | A script sets it |
| One hierarchy in the world over what never moves, for rays that walk. In a kernel alone it took a third off Bistro's and Sponza's walks, for 294 MB of floats in Bistro beside today's 64 | A Mac before the M3 has to run a game's rays well |
| Visibility buffer for skinned meshes and games' opaque shaders (and in the pyramid); shading by material | A profile shows the cost |
| Several views (split screen, the editor's beside the game's), a camera's own aspect, glTF's `zfar` | A game or the editor draws several |
| Picks: the world point under the cursor, more than 64 a frame, answers a frame sooner | Placing at the cursor, many touches, or hover latency |
| Depth modes: draws that ignore it, skyboxes that test it, decals | Each with its first user |
| The terrain scene's boat baked from a model, as its tiles are; waterfalls where a river crosses a level | The flagship draws its colonists and rivers |
| Hiding an entity's draws while it stays: games set a sprite's or circle's alpha to 0 | A game hides a model, or many draws at once |
| Hitboxes: an owner or team a projectile's boxes pass, throw and push boxes, inputs buffered through hit-stop, hits Rust code reads outside events, a sprite flipped from a script | A game throws projectiles, grapples or turns fighters round |
| Parallax: shifts scaled by a 2D camera's zoom; overlays and the editor's handles where layers draw; particles in flight following their layer | A game zooms its 2D camera, or someone edits layers far from their anchor |
| Fog of war: lines of sight walls block, soft edges between tiles, fog per player in one session | A game's walls should hide, or two players share a screen |
| Minimaps: a click that moves the camera, a picture baked for maps of millions of tiles, a turned camera's view | A strategy game steers by its minimap, or a map outgrows a sprite per tile |
| Destructible terrain: pieces cut loose falling as bodies, carving 3D meshes | A game drops what it undercuts |
| Dug worlds: changed tiles marked as set, in place of each step comparing the whole map with its last copy (4.8 MB); culling for tilted and perspective views; minimaps, collider outlines and navigation bakes by chunk | Saves of large worlds take too long, a large map's step shows in a profile, or a dug world is seen at an angle |
| Tile light: back walls that stop the sky down a dug shaft, light brighter than 1 at corners, maps past 262,144 tiles in views that aren't straight down | A game's caves look wrong, or its light blooms |
| Roofs: a fade as one lifts, tile light and `tile_seen` that read roofs, and a `Stands` sprite that is a body itself, so a walker needs no stand-in; pitched roofs with a ridge and an edge's face, where rooms' are flat slabs; the terrain's ruins roofed by their rooms, which needs a path grid there; doors that swing over frames, where they now draw open or shut | A game's roofs look flat or pop, or colonists walk the terrain's ruins |
| 2D light by Radiance Cascades: soft light and shadows from any shape, beyond tiles. Until then lit sprites off a tile map take the 3D lights | A game's light needs shapes that aren't tiles |
| Tile rules: several neighbors in one rule, counters such as wetness per tile of a tile map (a tile world's are `TileFields`), rules from Luau, stepping only what changed | A tile map's materials need counters, or a map past a million tiles steps every tick |
| Rewinding: entities that don't rewind, playing back faster than a tick a tick, copies kept as differences, each player's own rewind in a session | A puzzle needs what stays put in time, or ten seconds of a large world don't fit in memory |
| Lines with joins, circles by screen size; outlines of hidden parts, of hovers, of several entities, by jump flooding | Each with its first user |
| Games' shaders: the view's size without parameters, GPU-table parameters past 64 bytes, data textures, wave ops, a fog module | A shader needs one |
| Save, hash and edit `MeshDraw` by asset name with typed shader parameters | A game builds draws from data or needs to remap texture parameters on restart |
| Hot reload of the engine's own shaders | Work on them wants it |
| `VK_KHR_pipeline_binary` (ash 0.38 lacks it); the pipeline cache saved as it fills, and pruned, where past 256 MiB it starts over | ash gains it, crash restarts slow, or starting over shows |
| Requiring Slang 2026.11 (SDK 1.4.363), dropping `decorate_non_uniform`; dev builds run away from their build's slangc | When required, or builds move |
| Layers' textures: mips, anisotropy, spaced sheets, one cell tiled, made from pixels, resized live; sprites snapped to the texel grid | A game's 2D art needs it |
| Tile maps: layers, sloped or one-way tiles, chunks drawn from a cache | A script digs or builds rooms, or a map's tiles cost a frame |
| Building: footprints colliding on tile maps (tile worlds' collide), floors that speed or slow walkers, footprints indexed by chunk for `fits` and the colony (each now reads the grid's children) | A game builds on a map, walks by floors, or holds thousands of buildings on one grid |
| glTF that `add_model` refuses or ignores: morph targets, over 4 joints, cameras, sparse accessors, transmission's and thickness's textures, Draco | Each with its first model |
| Materials: back-face culling for games' meshes | A game needs one |
| SMAA's other presets, T2x, S2x and 4x, edges by depth or color; FXAA; exclusive fullscreen and its resolutions | A game needs them |
| Exposure metered by center or spot, local, adapting while paused, on the GPU without lag | A game's light needs it |
| Bloom's radius and threshold, lens dirt and flares, `.cube` LUTs, curves, lens distortion, moving dither | A look needs them |
| Depth of field: bokeh shapes, autofocus, a camera's sensor and focal length, a full-size pass for circles under a texel past 1,200 rows | A look or its cost needs it |
| Motion blur: inner edges and tile neighbors as later filters do, a shutter in time, objects kept sharp | Edges look wrong, or high refresh rates |
| Shadows from several suns; colored ones from lamps through glass; a setting for the cascades' count, contact shadows | A game needs them |
| A model's lights left out where a scene places it: the 16 Bistros shine 16 suns | A scene places a sun-holding model more than once |
| Skies: clouds, night, space, sunlight dimmed at each point, haze on unlit draws; image skies turned, mipped, prefiltered over frames | A sky needs it |
| Fog: local volumes, fog that drifts, a scattering scale per light, quality levels, orthographic views' volume, its passes on the compute queue; its cover kept between frames, or one per band of distance for long reaches | A game needs mist or shadowed lamps, cheaper fog, or a reach past 500 |
| AO: bent normals, normal maps' horizons, ortho views, quality settings, a visibility bitmask, ray traced | A look, projection or device needs it |
| Reflections: probes, rays over the lobes without TAA, ortho views | Interiors without ray tracing, players on SMAA, slow devices |
| HD-2D: sprites in reflections, which needs their normals written; billboards casting turned to the sun, not the view, whose side light now thins their shadows; sprite shadows' and tilt-shift's frame times measured | A scene's water should mirror its sprites, a side sun looks wrong, or a profile asks |
| The tile grid drawn in 3D at scale: machines, belts and items as instanced models, culled by chunk, measured first at 100,000 machines; walls cut away near the cursor | A 3D flagship begins |
| Drawing at scale: culling for tilted and perspective views; children, parallax, motor-juiced rows and tables with other drawn kinds indexed; textures, lights and tile maps on the map, and picks on it; the index's scan of moving rows (0.8 ms at a million) and `Placements` visiting every row | A game draws a large world at an angle, a large world's drawn rows aren't plain sprites, or a profile asks |
| Particles sorted back to front by view depth (now by age); what blends taken by depth of field, AO, reflections, shadows | A game blends in 3D |
| Isometric views: props wider than a tile sorted by their footprints or per pixel; flat decals sorted by more than their origin; lit tile maps | A game's props overlap wrongly, or its floor should take light |
| The clustered light loop walked uniformly across a wave (`WaveActiveBitOr`): 13% slower on an M5 Max, and the model modules' vertex and mesh entry points refuse subgroup ops. It needs fragment and compute shading in modules of their own | A profile on AMD or NVIDIA shows light divergence |
| Particles: colliding, forced, ribbons, curves over life, drawn by layers or on the canvas, playing while stopped, faded near the camera, soft against what blends | A game's effect needs it |
| Particle pools that shrink, and bursts faster than a lifetime | A game's peak or burst rate needs it |
| Detail that falls to fit the GPU: a frame's caps sized by its memory budget, the farthest draws dropped first, and textures streamed without their largest mips. The caps are now the same on every GPU, and a world past its memory ends a shipped game | A game's world nears the memory of a GPU it targets |
| Upscalers behind the render scale: DLSS, FSR, XeSS | A game's frame needs one |
| The tracer held to Cycles past Lambertian surfaces, metals, plastic's coat, textures, smooth meshes, glass, image skies and lights' sizes, a scene each: a spot's soft edge and lights' ranges, which glTF defines its own way | Traced views must stand for Blender's light past those |

### Text, a game's UI and audio

| Deferred | Add when |
|---|---|
| Chinese, Japanese and Korean in the engine: a font of them shipped, and vertical text. A game names its own font in `fallback_fonts` | A game wants them without a font of its own, or written vertically |
| Line breaks between words without spaces, as Chinese, Japanese, Korean and Thai are written (UAX #14, and a dictionary for Thai) | A game wraps text in those languages |
| Justified text, and kashida, which justifies Arabic by stretching its joins; UIs mirrored for right-to-left languages, their rows and icons laid out from the right | A game ships in Arabic or Hebrew |
| A chain of fallback fonts for each font, in place of the game's one | Two of a game's fonts want different fallbacks, as a title's and a body's |
| Ligatures in Latin, variable and color fonts; wrapping the world's `Text` and buttons | A game's language or look needs it |
| Conversations as files the editor edits, with their conditions and effects | A game's writers want them |
| Dialogue a language model writes, its replies entered as input so recordings and peers keep them | Townsfolk must answer what players type |
| Text facing the camera; multiline Inspector text | A 3D game labels, or long texts are edited |
| UI text fields of several lines, and input methods, which Chinese, Japanese and Korean need | A game takes chat, or ships in those languages |
| UI layout: a grid, and rows that wrap; lists inside lists; only the rows in view made, for lists of thousands; sizes, padding and gaps that animate | An inventory of tiles, a tree, a list past about 5,000 nodes, or a panel that grows open |
| UI drawing: a fade of a whole group drawn off screen, where children overlap; a scroll's fade by the pixel in place of by the line; meshes and circles in a UI | A fading page shows its parts through each other, or wrapped paragraphs scroll under a fade |
| UI text of several colors or fonts; a UI file naming a button's picture inside a sentence, which code can (`Source::icon`) | Dialogue needs emphasis |
| UI authoring: files shown and edited in the editor; a formatter that writes them one way; trees built by Rust without a file | Someone lays out UIs by hand, or a UI needs what `for` and `if` can't say |
| Sounds: their distances, spatialization, Doppler, occlusion; volume, pitch and stop as they play, except a loop's; over 128 at once; pausing minimized | A game needs it |
| A mixer of the engine's own in place of kira's: occlusion and reverb for each sound, priorities as a bus fills, surround, plays that allocate nothing | A game wants sounds muffled by walls, reverb by place, or priorities |
| Music: loop points, layers, resuming, following the time scale; more effects on buses than muffling; a real-time audio thread; decoding whole to check it | A game mixes audio |
| Sounds seen: a live view of the mix, spectrograms of one channel | Someone mixes a game |
| Comparing sounds: aligning onsets or stretching time first; a distance weighted as ears hear (A-weighting, masking) | Fitting a recording trips on a late onset, or matches by numbers but not by ear |
| Sound files: synthesis live on the audio thread, driven by a game's numbers; recordings stretched in time at their pitch; LFOs, pulse widths and more filters; the editor showing each take | A game drives a sound by its numbers, or a sound file needs one |
| Fitting recordings: noise under 94 Hz, stereo, sounds shorter than the 43 ms window fitting nearer, transients as layers of their own | A fit misses a game's sound by ear or by distance |
| Refining sound files: moves that add or remove a layer or a curve's point, ranges and pans; fewer tries, as a coarse spectrogram first or a layer's render kept between tries | A refine misses what a layer more would catch, or takes too long in a development build |
| Painting and recording sounds: strokes through the tool API, levels held to what was painted (now within about 2 dB, and up to 6 dB under for a line a bin wide), an input device chosen, more than two channels kept | An agent paints a sound, or someone records from another device |
| The spectrogram's lines: levels and pans dragged, points added and removed, other filters' frequencies, Cmd+Z for a drag | Someone shapes a sound file by hand in the editor |
| A music folder watched for files saved to it as a development build runs, like sounds' | Someone adds music while the game runs |

### Input

| Deferred | Add when |
|---|---|
| Raw mouse motion on macOS, where winit gives the system's accelerated motion; windows of the engine's own in place of winit's | A game of mouse look ships on a Mac; a console port |
| Bindings: chords, modifiers, dead zones, sticks as buttons; rebinding what a layer reads outside actions, such as a click to fire | A game's controls need one |
| Gamepads polled in `Input`, their names, one per player, in an embedded game | Local multiplayer, or a pad in the editor |
| Holds shorter than a tick, fewer stick commands, a raw-mouse fly camera, zoom by keys | A game needs one |
| The mouse's motion and buttons as action bindings, read while the cursor is grabbed; a first-person walk of the engine's | A script or `gg input` must look or fire by name |

### Assets and cooking

| Deferred | Add when |
|---|---|
| Loading off the main thread: assets' files, sounds' decoding one at a time, music's reads, meshes' vertices; models over 8 GiB | A game's reads hitch |
| Streaming small mips first, a game's own upload budget (16 MiB a sixtieth of a second, 128 MiB a frame in the dark), a staging ring, copies started before submit | Pop-in shows, or a profile |
| `Gait`: clips for a wall slide and a ladder, a 3D world's billboards, half the rows of a sheet mirrored from the other half | A platformer climbs, an HD-2D game walks, or sheets grow large |
| Bodies: marks in clips for a blow landing or a footfall, a walk's upper body posed for what's held, faces that blink and speak, a clip's `speed` read by a 3D game | A game times hits or steps by them, or its characters talk close up |
| Sets of pieces as 3D tiles: `add_model` takes one, its pieces placed by a tile map | A 3D game's ground is built of tiles |
| Several pieces for the same place in a set, chosen by chance, so that a large ground doesn't show its repeat every metre | A game's plains look tiled |
| The modeler: a glTF model as a shape's base, Luau definitions for editors | An artist brings a scan, or writes models in an editor |
| Pixel art: normal maps for `.px` art, so a scene's lights shade it; Aseprite files read and written; a PNG turned to text; a finding for a clip whose silhouettes hardly change | A game lights its pixel art, an artist works in Aseprite, or clips stay stiff |
| Removing shaders and fonts, and any asset through the tool API | A game swaps them as it plays, or an agent frees one |
| Model and prefab edits taken live in recorded and lockstep runs, and models' across restarts; nodes matched by name; retargeted images | Such edits are made |
| Renames followed for files outside the asset root, and for sounds and music | Someone moves them while their game runs |
| IDs for shaders, scenes, sounds and music, for assets outside the root and through links | Each kind as something names it by ID |
| A warning of a path whose case differs from its file's, and a check that a package holds every file code loads | A file fails from its package alone |
| Loading assets that scene text names in a tick, for a lockstep joiner's API, and at a server's scene change (`net.no_scene_change`) | A game loads so |
| Levels of detail: hysteresis, small parts pruned, shared borders locked | A pop or gap shows |
| Packages: meshes compressed, compression chosen per texture, one image compressed on several threads, bytes alike on every OS | Size, cook time, art or build caches need it |
| Import settings in assets' ID files: a part a `.meta` file may add, which older files take the default of | An asset needs settings of its own |
| Bakes: normal maps loaded linear or as BC5 | A sheet's memory or shading needs it |

### Art

| Deferred | Add when |
|---|---|
| Kinds past the styles': levels, cleaned scans, LODs and impostors, vertex animation, realistic people and foliage | A game needs one |
| Textures baked from a `.model`'s shapes, with UV maps to lay them by. Its colors lie on vertices, so rock seen from up close is soft | A realistic game walks past rocks |
| Hurt and attack boxes taken from a body's bones as its clips bake. The fighters' were measured from their pixels, so a new bake needs new ones | A second game fights by boxes |
| A recipe's directions by clip: a sleeper faces one way and is baked in four | A sheet's size is felt |
| Sprites sorted by where they stand. Scenes lean the camera a tenth of a degree, or set z by a script | A game seen from above has more than a few movers |
| `Gait` for 3D models. Scenes turn walkers and pick their clips by a script | A 3D game has a crowd |
| Console rules: palettes per area, tile and sprite budgets, sprites a scanline, hand ramps per material | A game targets an era's hardware |
| Bakes of clips by shape keys, and turns between directions | A game's sprites need them |
| A light map baked beside the others, for light a sprite gives the ground | A lit sprite should light its tile |
| Palettes fitted per material or per model, or picked by hand, beside one fitted to a whole sheet | A sheet's small model loses its colors to a large one's, as a rock's greys did to a tree's greens |
| Dithered palettes, and pixel art's clean-up of stray pixels, jaggies and banding | A game's pixel art needs them |
| A baked sheet's glow map drawn over its sprites | Baked art has emissive materials |

### ECS, scenes and simulation

| Deferred | Add when |
|---|---|
| `About` at the 350 or so error sites with no subject at hand, mostly asset decoders that hold an absolute path without the project's root | An agent needs the asset a decode error is about |
| `Serialize` for `Code`, and the inner error's `About` kept where `snapshot.rs` rebuilds an error | The next change to either |
| Deferred edits queued from `par_for_each`, applied in row order | A system spawns from a parallel loop |
| The time scale in `gg status` | An agent debugs slow motion |
| Query filters (`With`, `Option`, `Changed`), an `EntityId` term, ordered reductions, generic derives | Each with its first user |
| ECS speed: systems in parallel, scripts on jobs, cached query matches, sparse storage, resolved paths, children spawned in place | A profile shows it |
| Simulation at scale: lines, sleep, networks and machines in `apps/player`'s tick; belts' items drawn between ticks; a copied line's reserved room kept | A mod or packaged game uses them, items stutter at high frame rates, or a profile asks |
| The world's state at scale: tile maps and sand hashed by chunk; a failed row loading alone, not its whole table; snapshots written without copying the world's bytes; an ID index of our own (45 to 71 bytes an entity) and narrower change ticks; heap bytes for names, texts and tile maps; memory in `gg status` | A profile of a large world's tick, save or memory asks |
| Worlds made as explored: the map view, minimaps, fog of war and navigation bakes on tile worlds; `f64` points for `world_tile`, `set_world_tile`, `carve_tiles` and their Luau calls, exact only within 2^24 units today; a smaller scene form for many edits (5.7 MB for 10,000 chunks); culling them in tilted and perspective views | A game lights, maps or navigates a tile world, digs far from its origin from a script, or saves a much-dug world as a scene |
| Colonies: paths in Luau; hauls the engine finds a source for, nearest of a kind; stockpile zones; stocks of several kinds | A mod or script moves colonists, or a game's hauls outgrow its scripts |
| Fields: chunks stepped on the job system's threads, each tile's sum alike whatever the order; a tool call reading a field by tile, where `gg get` reads `TileFields`' chunks whole | Awake chunks show in a profile, or an agent debugs a field |
| Fields' physics: liquid that carries heat and cools what it covers, fire that needs air, matter that heat changes past burning (ice that melts, water that boils), liquid that slows or drowns walkers; the showcase's water running down terraces, in a scene with a terrain generator | A game's fields need one, or someone looks for liquid on levels in the showcase |
| Reflection: aliases for renames, field flags, opaque values inside lists and fields | A rename must keep values |
| Scene files: a version, comments, names past ASCII, saved child order, partial loads, entities kept across levels | A format change, or a game needs it |
| IDs traced to the session that drew them, a load refusing IDs no session drew | The API should refuse made-up IDs |
| Prefabs: variants, removals per instance, overrides written back or finer than a field, nested links swapped, model nodes' overrides | A game needs it |
| Save as Prefab from a game's own Inspector, and elsewhere; overrides marked inside fields; spawns without reparsing | Prefabs made or spawned in play |
| Undo of a create whose entity has gained children | Someone misses it |
| An app's own tick rate (64 now), and a frame's ticks budgeted against the whole frame | A game needs another rate, or runs below 64 fps |
| Interpolation: drawn transforms for layers and handles, turned off per entity, Hermite curves, gliding sets, headless sub-tick frames | Cameras follow entities |
| Cheaper hashes and snapshots: copying only changed tables, interpolation's copies on jobs | Large worlds record or network |
| Determinism checks: job threads' FP environment, zero signs of f32 `min` and `max`, physics in the hash, layout divergences located | A replay parts unseen |
| Recordings of restored runs, rollback peers, servers and joiners, and of every run as a flight recorder | Such a run is worth replaying |
| Recordings that travel: holding what attach read, scripts, the commit, and stand-ins that keep the hash | A bug report replays elsewhere |
| Layers' own state (cameras, the look, the cursor's grab) kept across a restart from a snapshot | Someone misses where they looked, or grabbing again after a restart costs more than a click |
| Frames allocating nothing with egui, sounds, a pad, keys on Windows, asset watchers, physics, or job threads' first ticks | Frames must allocate nothing |
| Counting what the Vulkan loader, drivers, validation and VMA allocate (`VkAllocationCallbacks`) | A profile shows them allocating each frame |
| The job system in gg-core, where the renderer can reach it | gg-renderer needs jobs |

### Scripts and mods

| Deferred | Add when |
|---|---|
| A safe layer of the engine's own over Luau's C API, in place of mlua: no hidden methods called, no garbage for each string or table given to a script | The next Luau upgrade, if mlua still needs its workarounds |
| Scripts: a machine's state; a mod's grant to set or read its game's UIs, or read its actions | A script needs it |
| Script state: declared rotations and colors, lists of numbers, vectors or entities, enums with fields, asset references | A game asks for one |
| Script saves: slots listed and deleted, versions and migration, their text made off the main thread | A game ships save slots, or a save hitches |
| sRGB colors in scene files' color fields, as `"#rrggbb"` | A scene copies colors from a design |
| Rust hearing the events scripts send; calls into a script that return an answer | A game's Rust code needs what a script decided |
| A tick's budget for all of a game's script calls, or one by time in development builds | A runaway script's crawl gets in the way |
| Debugging over DAP (`gg dap`) | Someone debugs scripts in a code editor |
| Field reads typed by their kind, by typed handles in place of `entity[handle]`'s `any` | Scripts' type errors cost time |
| Debugger: watches, expressions, conditions, logpoints, stops on errors, chunk breakpoints, stepping from a pause, keys | Someone debugs at length |
| Mods: a menu to turn on and approve them, assets of their own, settings, migrations, live reloads and debugging | Players install mods |
| Mods' data and control: a hook for a chunk being made; a mod's data reloaded live; `ItemLooks` coloured from the data in the showcase's factory | A mod makes chunks, someone edits data in a running game, or the showcase's colours drift from its data |

### Physics, animation and navigation

| Deferred | Add when |
|---|---|
| 2D physics of the engine's own in place of rapier2d's: state that hashes, sends and copies flat, and bodies that collide with tiles directly | A side-view game's co-op has bodies in contact, or a rollback's profile is mostly physics copies |
| Physics: polygons, hulls, damping, a set mass, bodies under parents, children's colliders, rotation locked per axis, contacts' normals and points, collision layers by name | Each with its first game use |
| Characters of other shapes (a 3D box, a 2D capsule), turning; casts giving every hit, overlaps, filters | Each with its first game use |
| Bullets: hits Rust reads without scripts, 3D bullets, bullets that hit bullets, shapes past circles, emitters' patterns past rings, fans and spirals (waves, bursts, timelines), bullets kept in a pool rather than spawned | A shooter in Rust, in 3D, or past tens of thousands of bullets |
| Camera rigs: axis locks, look-ahead, dead zones, orbits steered by input | A game's camera needs one |
| Joints: ragdolls, breaking, multibody, turned frames, spherical limits and motors, to world points, gizmos in the editor | A game breaks, hinges or ragdolls |
| A restitution threshold, gravity from a scene, unsimulated colliders told apart, mesh colliders' outlines | rapier gains one, or someone is confused |
| Animation: root motion, layers and masks, events, IK, 2D blend spaces, shared machine assets, sub-machines, shared bind poses | Movement needs it |
| Flipbooks of spaced sheets, with clips and events; tweens of other entities and deeper fields, in sequences, with end events | Each with its first game use |
| Navigation: off-mesh links, area costs, tiled navmeshes, moving obstacles, crowds past ORCA; a 2D bake that counts a cell covered by any overlap, not its middle | A game's agents need it |
| Schedules: a walk clip while walking, places that move mid-walk, entities set at their places after a clock jump, entries by day of the month | A village game needs one |
| A platformer motor's jump out of a dash, ground pound, and a dash freeze that stops the world | A game's movement needs them |
| Hordes: piercing bullets, knockback per bullet, sweeps and whips past circles, kills by `strike_swarm` credited, copies of prefabs of several entities, flow fields past one field's reach, faster steering round a moving target (8 ms at 30,000) | A survivors game's weapons or maps need them |
| Sand: chunks stepped on job threads in a checkerboard; cells falling faster than one a tick; bodies floating in liquids; cells breaking off into bodies; collision groups on a grid's colliders; temperature and other fields per cell; only the seen chunks of huge grids drawn | A grid past 512 by 512, a game's sand needs the feel, or a body should float |
| Recast's regions, a navmesh per agent size, partial paths, a neighbor grid, agents facing where they go | Paths bend, sizes differ, or hundreds of agents |

### Networking and worlds

| Deferred | Add when |
|---|---|
| Lockstep and rollback past two peers, spectators, and smoothed corrections | More players, or corrections jar |
| A server under `gg run` with the API's edits, file watching and patches; a client's `net.desync` naming the field | Agents build a served game |
| TURN beside the engine's relay | A game is hosted where TURN runs |
| Connect the [local relay directory](../apps/relay/demand/README.md) to a restricted [Ohio trial](../apps/relay/demand/Ohio.md). Check startup, trust and cleanup before opening the service to games. | A provider account and budget are approved |
| Compare [automatic selection](../ARCHITECTURE.md#trust-and-transport) with each relay pinned, measuring both players' round trips and stalls | Two public regions and players on separate networks are available |
| Sessions measured over Docker's NATs with `--link`, packets kept on the relay: so far on loopback and one LAN, packets direct | Phase 21's sessions on other networks keep their packets on the relay |
| `--link` holding the handshake; states compressed by zstd's patch-from (2.7 times quicker, 10% larger) | A test needs it, or the states thread falls behind |
| Worlds: proxies for far cells (HLOD), kept states spilled to disk, terrain and heightfields | A world's horizon, memory or ground needs it |
| QUIC links in place of TCP and UDP, for congestion control and migration | A game needs congestion control, or links that survive an address change |
| A session's ticks on the tick thread: peers' inputs, rollback and SyncTest stay on the main thread, so a networked game's frames wait for its ticks | A networked game's ticks take a large part of its frames |

### Editor and demos

| Deferred | Add when |
|---|---|
| Lights and cameras drawn in the editor's view, a camera piloted from it, handles through the game's camera | Someone frames or places by eye |
| The view in a window of its own, key focus shown round it outside Play, a game's HUD hidden while editing | Someone misses it |
| The editor's camera: eased projection switches, a view lock, an Orbit cursor, kept settings, the grid to the horizon | Someone misses one |
| Handles: snap steps of one's own, drag readouts, trackball turns, picking through overlaps, a group pivot at the picks' center | Someone misses one |
| Dock: splits and tab drags in torn-off windows, minimum widths, top panels hidden, Alt keys, macOS's menu bar, Wayland, deferred viewports | A tool needs it |
| Inspector: list elements, drag speeds, picked entity fields, multi-edit, component search, script hints; Entities' icons and instance marks; entities copied and pasted, between scenes too | Edits need it |
| Scenes from the editor: opened from Assets, renamed, deleted; Play and Stop recorded or in lockstep | Someone works on scenes there |
| More drops from Assets: textures onto space or rows, fonts as text, from a torn-off panel | Someone lays out 2D so |
| The embedded game: its view shared without CPU copies (0.35 ms each way at 1080p), Logs filtered, `logs` saying what dropped | Past 1080p, or busy logs |
| The hub making a project from another template than `gg new`'s | A second kind of game to start from |
| Asking the other player before a session's New match | Players start matches over each other's |
| Shards' menu as a UI file | Shards' menu changes |
| Entries of a game's own in the main menu and the pause | A game's menu needs one |
| The launcher shown by Shift held at start, which needs the keys held as the window gains focus (event.rs drops them); a render API and VR offered there | A player turns it off and needs it back before the menus, or the engine gains another backend or XR |
| Drops onto surfaces: picks read back depth and answer the world point; models and prefabs land there; End drops the picked onto the surface below | Someone places on tables and ledges by eye |
| Assets: thumbnails of fonts, prefabs and UIs; New Folder, Rename, and New Script and Scene | Someone browses those, or files assets from the editor |
| Paint: rectangles and stamps, a new map from the editor, painting through the game's camera, the legend edited from the palette, sheets decoded off the main thread | Someone builds levels in the editor |
| Two views on one machine (split screen), a time scale per player | A game for two on one machine |
| The demos' optional feel: topdown on 2D character controllers, camera shake in rts, an fps hit-stop | A demo's feel is tuned |
