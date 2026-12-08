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
- **Phase 10, cooking and the player**: its milestones (2026-11-03); its Mac check is under Open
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
- **Phase 21, a game shipped to players**: sessions from a game's menu and across OSes, a relay
  for players, a shipped folder's name, icon, notices and symbols, round trips logged (2026-11-14);
  its match is under Open
- **Phase 22, games of their own, and a sweep**: the engine reads no game's folder, `gg new`
  outside the workspace, Foxball deleted, the docs checked against the code (2026-11-15)
- **A polish sweep**: a README, leaner docs and comments, crates untangled, a prelude and `gg new`'s
  game, faster frames and tests, cheaper CI (2026-11-17)
- **A reference path tracer**: ray queries over the models, shown and captured as `path_traced`;
  the raster's light held to it; its tests on lavapipe (2026-11-18)
- **Debug overlays** in place of games' panels: a bar under the key below Esc, stats, panels, lines
  in the world, shading channels and passes, a game's own, `gg overlays` (2026-11-25)
- **Games played by their controls**: `gg actions` listing each action's bindings; `gg input`
  setting actions, pads and aims; four games played to their goals by agents (2026-11-26)
- **Change by asking, tried**: six games grown by five requests each under `gg run`; play on a copy
  of the world as edited (`gg set --play`); `gg wait` listing every outcome (2026-11-27)
- **Restarts in place**: edits to a game's types, fields, components or modules restart it inside
  its process from a snapshot (`App::hot`), about 2 s from save against 5 to 9 (2026-11-27)
- **Saves answered in about 1 s**: gg builds patches itself on macOS; a body edit answers in 0.7 to
  0.8 s and a restart in place in 1.0 to 1.1 (2026-11-27)
- **A 3D game grown by asking**: five requests in one process, each code save restarting in place;
  a layer type a restart added takes patches on macOS (2026-11-28)
- **A networked game grown by asking**: Shards grown by five requests as two lockstep peers, no
  desync; peers restart in place together, keeping their session, in 1.6 to 1.9 s (2026-11-28)
- **A game grown through scripts and UI files**: a tower defense grown by five requests, script and
  UI saves reloading in under 0.3 s; scripts find entities, play sounds, set UIs (2026-11-29)
- **Scripts read a game's UIs**: presses and changes are the engine's own input, recorded and sent
  like commands; `gg.ui.pressed` and `gg.ui.changed` (2026-11-30)
- **Scripts added without Rust**: games load a folder of scripts, and a script added there loads as
  it's saved, through the edit a reload takes (2026-11-30)
- **Scripts read the player's actions**: a layer shares its actions' changes as the engine's own
  input, and `gg.action` reads each player's values, presses and releases (2026-11-30)
- **Scripts hear their components come and go**: `added` as a script first comes to an entity,
  `removed` with the component's last fields and place after it leaves; every demo shares its
  actions (2026-11-30)
- **Scripts receive events**: Rust code and scripts send an entity a named event with values, and
  its scripts' `received` hook gets it in the next tick; the card demo logs its fights' ends so
  (2026-11-30)
- **A game grown without Rust**: a game `gg new` made loads its `ui/` and `sounds/`, binds its
  actions from `actions.ron` and steps animation, so its scripts show UIs, play sounds, tween and
  read new keys; a tween nothing steps warns; UI files and sounds added to their folders load as
  they're saved (2026-11-30)
- **A game grown from files alone**: a survival game grown by five requests under `gg run` with no
  Rust edit; `gg wait` lists UIs and sounds added, sounds reloaded and actions bound (2026-12-01)
- **Script modules**: scripts share code through `require`, and a module's save reloads the
  scripts that require it; a restart loads a script whose file fails as its snapshot held it
  (2026-12-01)
- **Scripts typed in editors**: luau-lsp types the engine's calls and a game's components, so a
  misspelt field is an error in a strict script; `gg run` and `gg new` set it up (2026-12-01)
- **Audit, first wave**: crashes and hangs reach `gg wait`; shipped games show fatal errors, pace
  themselves and refuse peers' edits; scripts change scenes and name their mistakes; tool answers
  sized for agents; one engine build per edit, with Luau optimized (2026-12-01)
- **Audit, second wave**: scripts carry a game alone, with strings, enums, timers, music and saves;
  ticks read actions and UI presses; deferred edits, a time scale, camera rigs, 2D characters; the
  editor's game restarts in place and offers lost edits back (2026-12-01)
- **Delve, a dungeon crawler in Luau**: tile maps as text whose solid tiles collide, two floors of
  foes, keys, doors and stairs, art and sounds generated by code, a thin Rust layer (2026-12-02)
- **Tile painting in the editor**: a Paint tool draws, fills and erases the picked tile map's rows,
  one edit a stroke, from a palette of its sheet's cells; the game's walls follow (2026-12-02)
- **Sounds seen**: `gg spectrogram` and its MCP tool draw a sound's file and measure it, and the
  editor's Assets panel shows a sound's spectrogram (2026-12-02)
- **Delve together**: two players online from its menu, each with a hero, a camera and a HUD of its
  own, a partner reviving the downed; the engine gained cameras owned by a player, `gg.ui.of` and
  presses by player (2026-12-02)
- **The play area framed in the editor**: through the game's camera the view shows the game's
  window fitted and centered; Cmd+scroll or a pinch zooms about the cursor, and the readout fits it
  again (2026-12-03)
- **Asset thumbnails**: the editor's Assets panel shows textures shrunk, models lit from a corner
  as the bake draws them and sounds' spectrograms, drawn on a thread and kept on disk until a file
  changes (2026-12-03)
- **Sound from outcomes**: `.sound` files of tones, noise and recordings rendered at load; `gg
  spectrogram --against`, `gg fit-sound` and `gg refine-sound` bring a sound near a recording; the
  editor's spectrogram window plays, zooms, compares and paints sounds, and drags a sound file's
  lines; the Assets panel records (2026-12-03)
- **A game's UI as files, and the front end**: gg-ui's language of nodes, styles, states, motion and
  themes; from launch to exit, the engine's mark, a title over a live scene, menus, settings that all
  work, rebinding, a pause, credits; HDR output; sound output, window surfaces and gamepads of the
  engine's own (2026-12-07)
- **The front end finished, and shipped games slimmed**: a pause that costs next to nothing, levels
  that a tick opens behind the fade, pictures of buttons in prompts, a stick that stands in for the
  mouse, a display kept awake, menus in every new game; glyph fields, KTX2, HDR and message boxes of
  the engine's own, egui out of shipped games, packages compressed, a start 110 ms shorter
  (2026-12-08)
- **What a player comes back to**: the main menu's Continue, levels locked until they're reached,
  and files that can't be read moved aside, never written over, with backups (2026-12-08)
- **A game's first launch**: shipped games open fullscreen, Reset returns to the graphics picked for
  the machine, V-sync turns off on every driver that can, files are written by a thread, and one
  identifier names a game's saves and its bundle (2026-12-08)
- **A fuller mix**: sounds that loop from their entities, sound files that loop without a seam, a
  limiter over the mix, volume sliders that follow the ear, and a folder's sounds decoded at once
  (2026-12-08)
- **Better low settings**: textures as sharp below full resolution as at it, and a shadow quality
  that trades fineness for speed and memory (2026-12-08)

## Open

**Phase 21** closes once two people on other networks, one on a phone's hotspot, play a match of a
game's shipped builds through the rented relay.

- Its numbers are read from both ends' logs and the relay's, and what they call for is fixed.
- Which game is an open question.

**Phase 10** closes once the sandbox is checked by hand on Linux:

- gamepads and their rumble;
- `Context::pick_file`'s dialogs;
- the drawn title bars;
- a torn-off window moved by its tab bar (X11 moves windows asynchronously);
- swapchains rebuilt as windows resize;
- on Wayland, whether the frame in flight after a maximize presents at its old size.

**2D games through time** comes first, era by era, from the late 1980s. Each feature the engine
grows gets a showcase scene, to try in the editor as it lands.

- 2D paths round walls: done (2026-12-02), `paths.ron`.
- Dialogue: done (2026-12-02), `talk.ron`. UI text wraps and types out, scripts focus a choice,
  and conversations are Luau data.
- Slopes, one-way and moving platforms: done (2026-12-02), `platforms.ron`. One-way boxes stop
  only what lands on their top, characters and dynamic bodies alike, and characters drop through.
- Thousands of short-lived bullets: done (2026-12-02), `bullets.ron`. Bullets are entities 2D
  physics flies and sweeps without bodies, hits are events, and emitters fire rings, spirals and
  aimed fans.
- Parallax: done (2026-12-02), `parallax.ron`. `Parallax` layers draw shifted by a share of the
  game's view and wrap endlessly; only drawing moves them.
- Frame-exact hitboxes: done (2026-12-02), `hitboxes.ron`. Hurt and attack boxes are set per
  flipbook cell and resolve in the fixed tick by entity ID, a hit per swing, with hit-stop.
- Flow fields for many units: done (2026-12-02), `swarm.ron`. Agents heading for one destination
  share a field marched over the navmesh, settle round it in a heap, and find neighbors by a grid.
- Fog of war and a minimap: done (2026-12-02), `scout.ron`. `Sight`s explore a `FogOfWar` tile
  map in the tick, `HideInFog` hides foes out of sight, and a `Minimap` draws the maps, fog,
  markers and view in a corner.
- Time rewound: done (2026-12-02), `rewind.ron`. A `Rewind` keeps the last seconds of ticks, and
  `step_rewind` plays them back while its action is held.
- Destructible terrain: done (2026-12-02), `artillery.ron`. `carve_tiles` and `gg.carve` cut
  round craters out of tile maps, and physics rebuilds their colliders at the next step.
- Deep simulation: done (2026-12-02), `fortress.ron`. `TileRules` make a tile map's characters
  change and move by their neighbors, so fire, water, lava, steam and ash interact as data says.
- Isometric sorting, sprites baked from 3D models and lit sprites: done (2026-12-02), `iso.ron`.
  Blended draws sort along a tilted view, `Billboard`s stand facing it, and lit sprites shade by
  the normal and surface sheets `gg-cook bake` draws of a glTF model.
- Worlds dug through and light by tile: done (2026-12-03), `caves.ron`. `TileGen` makes a world
  from a seed and saves as its generator, tile colliders rebuild by 32-tile chunk, maps draw only
  what's in view, `gg.tile` and `gg.set_tile` dig and build, and `TileLight` floods light from the
  sky, glowing tiles and `TileLamp`s, its sky colored by the clock's daylight.
- Schedules: done (2026-12-03), `village.ron`. A `Clock` keeps the day, time, weekday, season and
  daylight in the tick, and `Schedule`s walk NPCs to places by hour, weekday and season.
- Movement's feel: done (2026-12-03), `climb.ron`. A `PlatformerMotor` gives coyote time, jump
  buffering, apex hang, 8-way dashes, wall jumps, corner correction and a roll hitboxes skip, and
  `MotorJuice` draws squash and afterimages.
- Tens of thousands of foes: done (2026-12-03), `horde.ron`. `Swarmer2D` foes without bodies seek,
  keep apart on a grid, take bullets', `Strike2D`s' and `gg.strike`'s hits, and drop `Pickup2D`s;
  30,000 step in about 3 ms.
- Sprites in a lit 3D world (HD-2D): done (2026-12-03), `diorama.ron`. Sprites with a `cutoff`
  draw opaque, write depth and cast the sun's shadows, `snap` holds pixel art to whole texels, and
  depth of field has a tilt-shift band.
- Sand where every pixel falls: done (2026-12-03), `sand.ron`. A `Sand` grid's materials fall,
  flow, burn and react as data says, in 64 by 64 chunks that sleep once settled. It is hashed and
  saved, draws as a texture written where it changed, collides by chunk, and `gg.paint_sand`
  paints it.

What grows and what is frozen meanwhile is in [ARCHITECTURE.md's Goals](../ARCHITECTURE.md#goals).

## Roadmap

**The flagships** are two 2D games, each a repository of its own with its pitch and its milestones.
They set what the engine builds next. 3D flagships come after both.

| Game (working title) | Seen from | In the line of | What it asks of the engine |
|---|---|---|---|
| Colony | Above | Factorio and RimWorld | Phase 23 |
| Burrow | The side | Terraria and Hollow Knight | Listed here as it meets a gap |

**Phase 23, the flagship Colony: a colony and factory simulation.** Colonists with needs and jobs,
and machines, belts, pipes and power, in a world made chunk by chunk.

- Its scale: a million items moving and 100,000 machines at 60 ticks a second, deterministic, a
  tick within 8 ms. A world billions of tiles across, made as it's explored. A second player joins
  mid-game.
- "Billions" is tiles and per-tile fields, never entities: a billion entities at 32 bytes is 32 GB.
  Items on a belt are gaps along its line, and pipes and power are networks, as in Factorio.

Its milestones, in the order the scale probe set:

1. **A scale probe**, done (2026-12-02): `scale_probe` times the world's costs and the example
   `scale` draws it. At a million entities, ticks fit; drawing, the hash, snapshot files and
   memory don't.
2. **Drawing at scale**, done (2026-12-03): root sprites seen straight down are culled by chunk,
   their quads built across threads and kept while still, and zoomed out they draw as a map.
3. **Simulation at scale**, done (2026-12-03), `factory.ron`: `ChunkIndex` answers what's where,
   `Asleep` rows skip ticks until woken, `Belt` lines hold items as gaps, and pipes and power solve
   per network. A million items on lines with 100,000 machines tick in under 1 ms.
4. **The world's state at scale**, done (2026-12-03): the world's hash recomputes only rows changed
   since the last, snapshot files' worlds are bytes by column, and `World::memory` accounts for
   every byte by table and component.
5. **A world made as it's explored**, done (2026-12-03), `caves.ron`: a `TileWorld` makes its
   chunks from the seed near what needs them and drops them far away, keeping and saving only
   its edits, and `TileLight` lights it. Saves, hashes and joiners carry the edits, not the world.
6. **Colonists**, done (2026-12-03), `colony.ron`: a `PathGrid` finds paths over regions then
   tiles, remaking only changed chunks; rooms flood to doors; workers claim jobs one each by
   priority; needs cost nothing until read.
7. **Mods**, done (2026-12-03): mods' data stage declares items, recipes and machines, frozen
   and digested in hellos; `Machine` crafts them; hooks hear crafts, arrivals and jobs, and
   scripts reach lines, sleep, jobs and needs.
8. **The whole at scale**, done (2026-12-03): one world holds all of it, timed by phase by
   `flagship_probe`, and a lockstep joiner joins it mid-game.
9. **The worst tick within 8 ms**, done (2026-12-03): machines rest in a field instead of moving
   rows, the hash keeps a term per value and reads a line's items as one sum. On every core the
   flagship's tick averages 4.1 ms, with 6.0 at worst; one thread's worst, 16.6 ms, is in
   DEFECTS.md.

Its hooks, chosen 2026-12-03: a physical world, where heat, gas, liquid and fire live on every
tile and act on materials, and mods written by players' own coding agents. What the engine still
needs for them, each built as the game reaches it:

10. **Terrain seen from above**, done (2026-12-04), `terrain.ron`: a `TerrainGen` makes biomes
    from noise read as shares, rivers, ore patches and sites solved by wave function collapse, a
    chunk at a time. Ground draws on the dual grid from 5 pieces a ground; levels step the land
    with cliffs and ramps; decks carry bridges that boats pass under.
11. **Art made first party**, done (2026-12-04): `gg art` drives Blender and the Craft apps, from a shell or through
    `gg mcp`, and recipes in a game's repository rebuild on save ([Art](../ARCHITECTURE.md#art)).
    It is written afresh from what ~/dev/3D and ~/dev/2D learned; they retire after it.
    - Workers and looks, done (2026-12-04): `gg art up`, `ls`, `down`, `run` and `look`, also
      `gg mcp`'s `art`; the library's core (edits, geometry nodes' inputs, UVs, Cycles' texture
      bakes, glTF export); looks as RON in gg-api; Blender found by `gg setup`.
    - Sheets in a look, done (2026-12-04): the baker draws in a look, framed by a tile or a
      pivot, with shadow, glow and tint maps, packed with gutters and described in `.sheet`;
      `gg art bake`, `lint`, `status` and `build`; recipes rebuilt under `gg run`.
    - The terrain's kinds, done (2026-12-04): `gg`'s grounds as dual-grid sets periodic on a
      torus, cliffs and ramps, rocks, trees and grass tufts, each baked and checked by the engine.
    - 2D, done (2026-12-04): the Craft apps' tools pinned and installed by `gg setup`, run
      headless by `gg art craft` and a recipe's Craft stage; `gg art pixel`'s passes (hard alpha,
      an OKLab palette, outlines, posterized normals); textures kept exact as RGBA8 by `exact`.
12. **Terrain baked from 3D at 64 px**, done (2026-12-04): every piece is a model drawn in the
    `oblique` look at 64 pixels a tile, and terraces stand at their height.
    - Sheets by their description, done (2026-12-04): a texture with a `.sheet` beside it loads its
      normal and surface maps; tile maps' and worlds' cells lie inside their gutters, stand on
      their tiles and draw lit; packages cook the description; a tile world draws what stands row
      by row across its chunks.
    - Levels raised, done (2026-12-04): a tile on level L draws L tiles up with its ground,
      cliffs, ramp and objects; terraces in front hide what stands behind; `Stands` sprites draw
      among them; `TileWorld::tile_seen` picks by levels.
    - The art, done (2026-12-04): the showcase's `terrain` recipe bakes grounds, cliffs, ramps,
      trees, ores, walls and the bridge's deck, climbing from its ends to a run on piers, into one
      sheet in the legend's layout; grounds are `Dual` and draw their ground square alone; `gg`'s
      walls, decks and turned copies.
13. **Roofs and caves**, done (2026-12-04), `roofs.ron`: a `TerrainGen` winds caves through its
    mountains to mouths at their edges; a `TileWorld`'s `roofs` draw a cave as its mountain and a
    house as its roof, lifted over the cave or room a `Peeks` sprite stands in.
14. **Building**, as RimWorld builds, with Stardew's buildings placed whole: what players build is
    the grid's, so paths, rooms, roofs and later fields read it.
    - Floors and footprints, done (2026-12-04): a tile world's `floors` lay ground under walls
      and furniture; buildings of several tiles are `Footprint` entities that block paths and
      collide; `fits` and Luau's `gg.fits`, `gg.floor` and `gg.set_floor`.
    - The showcase's `building.ron`: a cabin and a workshop on floors, and a bed, a furnace and a
      storehouse placed whole by `scripts/builder.luau`. The art and the script are made; the
      scene and its three prefabs aren't.
    - Placing: walls dragged as lines and floors as rectangles, quarter turns, and the pointer's
      tile in Luau, not through a game's layer as the showcase passes it.
    - Construction: blueprints colonists haul materials to and build, as frames that finish over
      time; deconstruction refunds them; hauling.
    - Rooms roofed: roofs over the rooms the path grid floods, raised over their walls with eaves;
      doors that open as walkers pass.
15. **Fields on tiles**: temperature, gas, liquid depth and fire per tile, flowing by data's rules
    seen from above, in chunks that sleep once settled. They act on the properties of the
    materials data declares, never on named pairs, and machines trade with them. They are hashed,
    saved by chunk touched and sent to joiners.
16. **The fields drawn in 2D**: water, smoke, heat shimmer and firelight over the tile world's lit
    sprites.
17. **Mods made by players' agents**:
    - mods carry sounds, textures and models, decoded at load in shipped builds;
    - mods reload as they're saved;
    - a modding switch serves a narrow tool API: reading the world, captures, logs and reloads,
      never a save's edits;
    - the game ships luau-lsp types and an AGENTS.md for mod authors.
18. **Layers to dig into**, after the slice: a `TileWorld`, its fields and a `PathGrid` in
    depth, and a view that reads them.

**2D games through time.** Each era's features land as showcase scenes, and each era's demo, a
repository of its own, asks for what its games need. The engine's one-file demos in `games/` stay
as templates and tests. The late 1980s are under Open.

| Era | Its games | What the engine grows |
|---|---|---|
| Late 1980s | Zelda, Mario, Dragon Quest, Gradius | 2D paths round walls; dialogue; slopes, one-way and moving platforms; thousands of bullets |
| Early 1990s | Sonic, Super Metroid, Street Fighter II, Dune II, SimCity, Lemmings | Parallax, a minimap, frame-exact hitboxes, fog of war, flow fields for many units |
| Late 1990s | Diablo, StarCraft, Fallout, Age of Empires | Isometric sorting; sprites baked from 3D models with normal maps, by the cooker; lit sprites |
| 2000s | Worms, Dwarf Fortress, Braid | Destructible terrain, deep simulation, time rewound |
| 2010s | Terraria, Stardew Valley, Celeste, Dead Cells, Vampire Survivors | Worlds dug through, light by tile, schedules, movement's feel, tens of thousands of foes |
| 2020s | Octopath Traveler, Noita | Sprites in a lit 3D world (HD-2D), sand where every pixel falls |

**Text past Latin.** Glyphs baked as they're first used, fallback fonts and right-to-left text. It's
what's left of replacing libraries: a study of every dependency (2026-12-07) keeps the rest, or has
them replaced at a trigger, under Deferred.

## Deferred

Defects are in [DEFECTS.md](DEFECTS.md).

### Agents and tools

| Deferred | Add when |
|---|---|
| gg making a patch's base build itself on macOS, in place of dx, whose own stages take 2.1 s of an 8.8 s rebuild | The tools are next worked on |
| A coding agent built into the editor: the agent is Claude Code, through the user's subscription | One built in serves the user better |
| Results as data: `gg build` and `gg test`, codes on dependencies' warnings, an error's entity and scene line as fields | An agent needs them unparsed |
| MCP resources, prompts, progress and roots; tools for `hello`, `view`, `patch`, `note`, `quit`; `--grant` listing granted tools alone | An agent needs one |
| Tokens for clients without the session file, grants narrower or kept to one scene, the project in `hello` | A client on another machine, or kept to less |
| RenderDoc captures through the tool API, several a run, after streaming, with synchronization validation | An agent needs a frame's GPU work |
| Captures on macOS, and of the editor's view (`api.no_view`) | Someone captures there |
| More through the API: each pass's GPU time, shadow draw counts, exposure, streaming, sounds playing, mods loaded, a run's last event, each log line's tick, the stats overlays' numbers | An agent needs it |
| More debug overlays: a script's own, after a `gg.draw_line`; wireframe and overdraw views; sprites and lines counted apart; the stats and panels in a capture's image; a game's own key for the bar; a server's round trips, which its links don't time; a pad gone; a cast's ray and hit; skeletons and axes over their meshes, which needs depth modes; lights in their own colors; colors kept apart from a game's; sounds while paused | A game or an agent needs one |
| Debug views of lights per cluster, shadow cascades, TAA's history and the navmesh; `gg pixel` at its sources' precision | They need debugging by sight |
| Through the API: `gg mv` with the ID file; fields printed at each tick of a `step` or `input`, as a jump's height; in 2D, the way from one entity to another and the pixels a unit; a world reset to its scene file, without what code made | An agent loses IDs, samples a jump, aims by stick or resets a world |
| A game's rules through the API, as `gg actions` gives its controls: what its enemies do, what wins | An agent plays a game it's given no goal for |
| Steps while minimized (`api.paused`); requests, and the compositor, answered while a dialog or a script's stop holds the main thread | A tool needs them |
| `gg fetch` of archives, and a scene's load of an unfetched file saying `gg fetch` fetches it | A project fetches an archive, or someone is lost |
| Cleaning up old JSON logs and a killed run's patch libraries | They pile up |
| `gg run` restarting on crashes from data and on manifest edits | Data crashes a game |
| `gg run --peers 2` passing a game's flags such as `--paused`, which `engine.args` refuses now; the peers' windows placed apart; a restart keeping the overlays' bar open and the Inspector's pick | Someone runs peers paused, or a restart loses their place |
| `gg run --peers 2` windows apart, through a relay or embedded; an app's name and run defaults in a manifest, the sandbox's too | Someone needs them |
| `gg input` clicks that leave the OS cursor ungrabbed | An agent plays a game through it while someone works at the desk |
| Restarts in place for rollback peers and for `gg rebuild --fresh`; one keeping the device, pipelines and textures | Rollback peers or fresh starts are edited often, or a restart's 130 ms grows |
| gg building patches itself on Linux and Windows too, saving the 0.35 s `dx tools hotpatch` adds to each and patching a layer type a restart added (DEFECTS' Tools) | Someone works there to check it; CI patches only through dx, on Linux |
| Through the API: `cast` of a shape | An agent needs one |
| `gg status` reporting a crash or hang since the last `gg wait`; a held restart taken outside a frame while minimized, not after the window shows | Agents check status between waits, or games stay minimized while edited |
| `entities` paged by the last ID listed, so pages hold while the game plays | An agent pages a playing game's entities |
| Log lines over the API without `filename`, `line_number` and `threadName` | An agent's context fills with log lines |

### Shipping and CI

| Deferred | Add when |
|---|---|
| macOS notarizing; Windows signing in ship.yml, with an EV certificate or an Azure Trusted Signing account (`gg ship` signs with `GG_SIGN_CERT`); a bundle's identifier from `App::identifier`, and a name other than its package's | A game ships to players on macOS or Windows, or under another name |
| A Linux desktop entry, without which Wayland shows no window icon; minidumps of native crashes, which log nothing | A game ships with an installer, or crashes outside Rust's panics |
| `gg ship` of a game without code, as the reference player under its name | A game has no code of its own |
| Faster development builds: the engine as a dylib, every dependency optimized (.cargo/config.toml names those that are) | Rebuilds or debug physics get slow |
| Debug events compiled out of shipping builds, which keep them for agents (`release_max_level_debug`) | They cost a shipped game |
| CI: GPU tests and hot reload on Windows and macOS, windowed frames' allocations, captures' names, time gates | A runner with a GPU, or a break CI misses |
| ship.yml's caches; micro-benchmarks | ship.yml runs more than weekly, or a hot path gets a target |
| Faster CI builds: rust-lld on Windows (−9 to −16 s a job), gg-engine's four one-test binaries as one (−2 to −6 s) | CI's minutes or waits matter more |
| Tracy: thread names on macOS, egui's own scopes (`profiling` 1.0.18 takes tracy-client 0.18) | Someone profiles on macOS, or `profiling` moves to 0.19 |
| A clean exit on Ctrl+C in windowed runs; layers pushed and popped mid-run; a layer reading and drawing in one loop | A console ends runs, or a tool needs it |
| Hand checks: Windows' frame on Windows 10 and across monitors of mixed scale; the cursor's grab on each OS | Someone is at such a machine |
| Devices without BC (ASTC) or D32_SFLOAT depth, and compute where the one spare compute family takes uploads | A target device is such |
| Host image copy, and meshes written straight to GPU memory (ReBAR, unified memory) | Either measures faster |
| Android: `android_main` in a `cdylib`, a small crate of its own, the one exception to a thin `main` | The engine targets Android |
| Crates split from gg-engine: `gg-assets` (cooked formats the cooker shares), `gg-scene`, `gg-physics`, `gg-audio` | The cooker builds without the engine, or a part gets a second user |

### Rendering

| Deferred | Add when |
|---|---|
| The graph ordering passes by use and dropping unused ones; image passes on the compute queue; one submit a queue | Games add passes, or a profile shows them |
| `*IndirectCount` draws, one a pipeline, none recorded a run; visibility kept per slot and meshlet across frames | The render thread outlasts the GPU |
| Culling shadow casters by what's hidden, spots by their cones, blended draws, the canvas, layers' own meshes | A profile shows them |
| Less work a frame: lights that changed, rows that left tables, culling in place, IDs only when picked, a one-pass depth pyramid | A profile shows it |
| The render scale in Luau; sharpening after its upscale | A script sets it, or a scale below 1 looks soft |
| Visibility buffer for dev runs' models, skinned meshes, games' opaque shaders (and in the pyramid); shading by material | A profile shows the cost |
| Several views (split screen, the editor's beside the game's), a camera's own aspect, glTF's `zfar` | A game or the editor draws several |
| Picks: the world point under the cursor, more than 64 a frame, answers a frame sooner | Placing at the cursor, many touches, or hover latency |
| Depth modes: draws that ignore it, skyboxes that test it, decals | Each with its first user |
| The terrain scene's boat and walker baked from models, as its tiles are; waterfalls where a river crosses a level | The flagship draws its colonists and rivers |
| Hiding an entity's draws while it stays: games set a sprite's or circle's alpha to 0 | A game hides a model, or many draws at once |
| Hitboxes: an owner or team a projectile's boxes pass, throw and push boxes, inputs buffered through hit-stop, hits Rust code reads outside events, a sprite flipped from a script | A game throws projectiles, grapples or turns fighters round |
| Parallax: shifts scaled by a 2D camera's zoom; overlays and the editor's handles where layers draw; particles in flight following their layer; wrapped layers drawn more than once, in place of copies a scene places | A game zooms its 2D camera, or someone edits layers far from their anchor |
| Fog of war: lines of sight walls block, soft edges between tiles, fog per player in one session | A game's walls should hide, or two players share a screen |
| Minimaps: a click that moves the camera, a picture baked for maps of millions of tiles, a turned camera's view | A strategy game steers by its minimap, or a map outgrows a sprite per tile |
| Destructible terrain: pieces cut loose falling as bodies, carving 3D meshes | A game drops what it undercuts |
| Dug worlds: changed tiles marked as set, in place of each step comparing the whole map with its last copy (4.8 MB); culling for tilted and perspective views; minimaps, collider outlines and navigation bakes by chunk | Saves of large worlds take too long, a large map's step shows in a profile, or a dug world is seen at an angle |
| Tile light: back walls that stop the sky down a dug shaft, light brighter than 1 at corners, maps past 262,144 tiles in views that aren't straight down | A game's caves look wrong, or its light blooms |
| Roofs: a fade as one lifts, roofs raised a level over their walls with eaves, rooms' roofs from the path grid, tile light and `tile_seen` that read roofs, and a `Stands` sprite that is a body itself, so a walker needs no stand-in | A game's roofs look flat or pop, or its houses are built by players |
| 2D light by Radiance Cascades: soft light and shadows from any shape, beyond tiles. Until then lit sprites off a tile map take the 3D lights | A game's light needs shapes that aren't tiles |
| Tile rules: several neighbors in one rule, counters such as heat or wetness per tile, rules from Luau, stepping only what changed | A game's materials need temperature, or a map past a million tiles steps every tick |
| Rewinding: entities that don't rewind, playing back faster than a tick a tick, copies kept as differences, each player's own rewind in a session | A puzzle needs what stays put in time, or ten seconds of a large world don't fit in memory |
| Lines with joins, circles by screen size; outlines of hidden parts, of hovers, of several entities, by jump flooding | Each with its first user |
| Games' shaders: the view's size without parameters, GPU-table parameters past 64 bytes, data textures, wave ops, a fog module | A shader needs one |
| `MeshDraw`'s mesh and shader by name: saved, hashed, set and restored as `Sprite.texture` is | A game builds its draws from data, or rebuilds that add assets lose draws code made (DEFECTS' Snapshots) |
| Hot reload of the engine's own shaders | Work on them wants it |
| `VK_KHR_pipeline_binary` (ash 0.38 lacks it); the pipeline cache saved as it fills, and pruned | ash gains it, crash restarts slow, or it grows |
| Requiring Slang 2026.11 (SDK 1.4.363), dropping `decorate_non_uniform`; dev builds run away from their build's slangc | When required, or builds move |
| Layers' textures: mips, anisotropy, spaced sheets, one cell tiled, made from pixels, resized live; sprites snapped to the texel grid | A game's 2D art needs it |
| Tile maps: layers, autotiled walls, sloped or one-way tiles, chunks drawn from a cache | A script digs or builds rooms, or a map's tiles cost a frame |
| Building: footprints colliding on tile maps (tile worlds' collide), floors that speed or slow walkers, footprints indexed by chunk for `fits` and the colony (each now reads the grid's children) | A game builds on a map, walks by floors, or holds thousands of buildings on one grid |
| glTF that `add_model` refuses or ignores: morph targets, over 4 joints, cameras, sparse accessors, transmission, Draco | Each with its first model |
| Materials: back-face culling for games' meshes, emission in physical units | A game needs one |
| SMAA's other presets, T2x, S2x and 4x, edges by depth or color; FXAA; exclusive fullscreen and its resolutions | A game needs them |
| Exposure metered by center or spot, local, adapting while paused, on the GPU without lag | A game's light needs it |
| Bloom's radius and threshold, lens dirt and flares, `.cube` LUTs, curves, lens distortion, moving dither | A look needs them |
| Depth of field: bokeh shapes, autofocus, a camera's sensor and focal length, faster gathers for 4K | A look or its cost needs it |
| Motion blur: inner edges and tile neighbors as later filters do, a shutter in time, objects kept sharp | Edges look wrong, or high refresh rates |
| Shadows from point and spot lights and several suns, for models and sprites alike; blended cascades, a setting for their count, soft and contact shadows | A game needs them |
| Shadow cascades cached or staggered: four 2048x2048 maps take 2.2 ms of an M3 Pro's Retina frame, redrawn every frame. Caster culling ties each map to the view, so caching helps mainly still cameras | A still or slow 3D camera's frame needs the time |
| A model's lights left out where a scene places it: the 16 Bistros shine 16 suns | A scene places a sun-holding model more than once |
| Skies: clouds, night, space, sunlight dimmed at each point, haze on unlit draws; image skies turned, mipped, prefiltered over frames | A sky needs it |
| Volumetric fog, lit and shadowed in froxels; local fog volumes; fog that drifts | A game needs shafts or mist |
| AO: bent normals, normal maps' horizons, ortho views, quality settings, a visibility bitmask, ray traced | A look, projection or device needs it |
| Reflections: probes, rays sampled by roughness, cheaper traces, ortho views, TAA's history reused | Interiors, rough glossy floors, slow devices |
| HD-2D: sprites in reflections, which needs their normals written; billboards casting turned to the sun, not the view, whose side light now thins their shadows; sprite shadows' and tilt-shift's frame times measured | A scene's water should mirror its sprites, a side sun looks wrong, or a profile asks |
| The tile grid drawn in 3D at scale: machines, belts and items as instanced models, culled by chunk, measured first at 100,000 machines; walls cut away near the cursor | A 3D flagship begins |
| Drawing at scale: culling for tilted and perspective views; children, parallax, motor-juiced rows and tables with other drawn kinds indexed; textures, lights and tile maps on the map, and picks on it; the index's scan of moving rows (0.8 ms at a million) and `Placed` visiting every row | A game draws a large world at an angle, a large world's drawn rows aren't plain sprites, or a profile asks |
| Particles sorted back to front by view depth (now by age); what blends taken by depth of field, AO, reflections, shadows | A game blends in 3D |
| Isometric views: props wider than a tile sorted by their footprints or per pixel; flat decals sorted by more than their origin; lit tile maps; a sprite's row picked from where it faces | A game's props overlap wrongly, its floor should take light, or its units turn |
| The clustered light loop walked uniformly across a wave (`WaveActiveBitOr`): 13% slower on an M5 Max, and the model modules' vertex and mesh entry points refuse subgroup ops. It needs fragment and compute shading in modules of their own | A profile on AMD or NVIDIA shows light divergence |
| Particles: soft, lit, colliding, forced, ribbons, curves over life, drawn by layers or on the canvas, playing while stopped | A game's effect needs it |
| Particle pools that shrink, and bursts faster than a lifetime | A game's peak or burst rate needs it |
| Detail that falls to fit the GPU: a frame's caps sized by its memory budget, the farthest draws dropped first, and textures streamed without their largest mips. The caps are now the same on every GPU, and a world past its memory ends a shipped game | A game's world nears the memory of a GPU it targets |
| Upscalers behind the render scale: DLSS, FSR, XeSS, or TAA resolving into the view's size | A game's frame needs one |
| Ray-traced GI and reflections over the path tracer's scene, where the GPU has ray queries (no macOS driver does) | A game's look needs them |

### Text, a game's UI and audio

| Deferred | Add when |
|---|---|
| Text past the Roadmap's: ligatures, variable and color fonts; wrapping the world's `Text` and buttons | A game's language or look needs it |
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
| Action names interned, so a shared change allocates nothing (`PlayerInput::Action`'s name as `Arc<str>`) | A profile shows input events allocating |

### Assets and cooking

| Deferred | Add when |
|---|---|
| Loading off the main thread: assets' files, sounds' decoding one at a time, music's reads, meshes' vertices; models over 8 GiB | A game's reads hitch |
| Streaming small mips first, a game's own upload budget (16 MiB a frame), a staging ring, copies started before submit | Pop-in shows, or a profile |
| Removing shaders and fonts, and any asset through the tool API | A game swaps them as it plays, or an agent frees one |
| Model and prefab edits taken live in recorded and lockstep runs and across restarts; nodes matched by name; retargeted images | Such edits are made |
| Renames followed for files outside the asset root, and for sounds and music | Someone moves them while their game runs |
| IDs for shaders, scenes, sounds and music, for assets outside the root and through links | Each kind as something names it by ID |
| A warning of a path whose case differs from its file's, and a check that a package holds every file code loads | A file fails from its package alone |
| Loading assets that scene text names in a tick, for a lockstep joiner's API, and at a server's scene change (`net.no_scene_change`) | A game loads so |
| Levels of detail: in dev runs, hysteresis, simplified by attributes, small parts pruned, shared borders locked | A pop, color shift or gap shows |
| Packages: meshes compressed, compression chosen per texture, one image compressed on several threads, bytes alike on every OS | Size, cook time, art or build caches need it |
| Import settings in assets' ID files: a part a `.meta` file may add, which older files take the default of | An asset needs settings of its own |
| Bakes: skinned models posed by their clips, normal maps loaded linear or as BC5 | A game's units walk |

### Art

| Deferred | Add when |
|---|---|
| Kinds past the terrain's: characters and rigs, machines, levels, cleaned scans, LODs and impostors, vertex animation, a retro look | A game needs one |
| Console rules: palettes per area, tile and sprite budgets, sprites a scanline, hand ramps per material | A game targets an era's hardware |
| `gg art` driving the user's open Blender, through Blender Lab's MCP add-on | An agent edits a scene the user is working in |
| Bakes of skinned or animated models, a frame per cell | A game's sprites walk or turn as they move |
| A light map baked beside the others, for light a sprite gives the ground | A lit sprite should light its tile |
| Workers kept warm under `gg run`, so a rebuild skips Blender's start | Rebuilds on save feel slow |
| Palettes fitted per material or per model, or picked by hand, beside one fitted to a whole sheet | A sheet's small model loses its colors to a large one's, as a rock's greys did to a tree's greens |
| Dithered palettes, and pixel art's clean-up of stray pixels, jaggies and banding | A game's pixel art needs them |
| A tile map's or world's cells from several baked sheets, so flat ground needn't take the tallest piece's cell | A sheet's empty cells cost memory a game feels |

### ECS, scenes and simulation

| Deferred | Add when |
|---|---|
| Deferred edits queued from `par_for_each`, applied in row order | A system spawns from a parallel loop |
| The time scale in `gg status` | An agent debugs slow motion |
| Query filters (`With`, `Option`, `Changed`), an `EntityId` term, ordered reductions, generic derives | Each with its first user |
| ECS speed: systems in parallel, scripts on jobs, cached query matches, sparse storage, resolved paths, children spawned in place | A profile shows it |
| Simulation at scale: lines, sleep, networks and machines in `apps/player`'s tick; belts' items drawn between ticks; a copied line's reserved room kept | A mod or packaged game uses them, items stutter at high frame rates, or a profile asks |
| The world's state at scale: `par_for_each` marking rows, not whole columns, so still belts don't hash again; tile maps and sand hashed by chunk; a failed row loading alone, not its whole table; snapshots written without copying the world's bytes; an ID index of our own (45 to 71 bytes an entity) and narrower change ticks; heap bytes for names, texts and tile maps; memory in `gg status` | A profile of a large world's tick, save or memory asks |
| Worlds made as explored: the map view, minimaps, fog of war and navigation bakes on tile worlds; `f64` points for `world_tile`, `set_world_tile`, `carve_tiles` and their Luau calls, exact only within 2^24 units today; a smaller scene form for many edits (5.7 MB for 10,000 chunks); culling them in tilted and perspective views | A game lights, maps or navigates a tile world, digs far from its origin from a script, or saves a much-dug world as a scene |
| Colonies: paths and rooms in Luau; hauling items to and from places | A mod or script moves colonists, or a game hauls |
| Reflection: aliases for renames, undo across reloads that changed fields, field flags, opaque values inside lists and fields | A rename must keep values |
| Scene files: a version, comments, names past ASCII, saved child order, partial loads, entities kept across levels | A format change, or a game needs it |
| IDs traced to the session that drew them, a load refusing IDs no session drew | The API should refuse made-up IDs |
| Prefabs: variants, removals per instance, overrides written back or finer than a field, nested links swapped, model nodes' overrides | A game needs it |
| Save as Prefab from a game's own Inspector, and elsewhere; overrides marked inside fields; spawns without reparsing | Prefabs made or spawned in play |
| Undo across restarts, and of a create whose entity has gained children | Someone misses it |
| An app's own tick rate (64 now), and a frame's ticks budgeted against the whole frame | A game needs another rate, or runs below 64 fps |
| Interpolation: drawn transforms for layers and handles, turned off per entity, Hermite curves, gliding sets, headless sub-tick frames | Cameras follow entities |
| Cheaper hashes and snapshots: incremental or threaded hashing, copying only changed tables, interpolation's copies on jobs | Large worlds record or network |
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
| 2D physics of the engine's own in place of rapier2d's: state that hashes, sends and copies flat, and bodies that collide with tiles directly | Burrow's co-op has bodies in contact, or a rollback's profile is mostly physics copies |
| Physics: polygons, hulls, damping, a set mass, bodies under parents, children's colliders, rotation locked per axis, contacts' normals and points, collision layers by name | Each with its first game use |
| Characters of other shapes (a 3D box, a 2D capsule), turning; casts giving every hit, overlaps, filters, 2D casts | Each with its first game use |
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
| Short codes stretched by a PAKE; TURN beside the engine's relay | Players read codes out, or a game is hosted where TURN runs |
| Sessions measured over Docker's NATs with `--link`, packets kept on the relay: so far on loopback and one LAN, packets direct | Phase 21's sessions on other networks keep their packets on the relay |
| `--link` holding the handshake; states compressed by zstd's patch-from (2.7 times quicker, 10% larger) | A test needs it, or the states thread falls behind |
| Worlds: proxies for far cells (HLOD), kept states spilled to disk, terrain and heightfields | A world's horizon, memory or ground needs it |
| QUIC links in place of TCP and UDP, for congestion control and migration | A game needs congestion control, or links that survive an address change |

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
| Drops onto surfaces: picks read back depth and answer the world point; models and prefabs land there; End drops the picked onto the surface below | Someone places on tables and ledges by eye |
| Assets: thumbnails of fonts, prefabs and UIs; New Folder, Rename, and New Script and Scene | Someone browses those, or files assets from the editor |
| Paint: rectangles and stamps, a new map from the editor, painting through the game's camera, the legend edited from the palette, sheets decoded off the main thread | Someone builds levels in the editor |
| Two views on one machine (split screen), a time scale per player | A game for two on one machine |
| The demos' optional feel: topdown on 2D character controllers, camera shake in rts and fps, an fps hit-stop | A demo's feel is tuned |

## Open questions

- **Where uploads go on a device whose transfer queue copies only whole images** (granularity 0, 0,
  0).
  - Now: that queue is refused, so uploads take the compute queue's family and async compute is
    off.
  - Recommendation: upload on the graphics queue there, keeping async compute.
  - Decide before a game targets such a device.
- **Whether scripts' spawns get a limit of their own, a number a tick.**
  - Now: only each call's interrupt budget caps them. So a game's script, or a mod granted `write`,
    may spawn hundreds of thousands of entities a tick, which every peer simulates.
  - Recommendation: no cap for a game's own scripts, as Rust has none. For mods, a few hundred a
    tick beside their interrupt budget, failing as the budget does.
  - Decide before mods that spawn ship.
- **Which game Phase 21's match is played on.** The 3D demo, whose menu hosted and joined, is
  deleted.
  - The choices: Shards now, by its flags (`--relay`, the host printing its code), or a flagship
    once two play it online.
  - Recommendation: Shards, so the phase closes without waiting for a flagship. Delve, whose
    menu hosted and joined, is retired.
  - Decide before the match.
