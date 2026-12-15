# Fewer showcase scenes

Status: approved and implemented (2026-12-14): a454bf34, 3830751e and the commit after.

## Progress and decisions

The user approved "as recommended":

1. Option A: a camera's own Environment.
2. Light and lens's views are all sunlit; the sky-only look goes.
3. None of the bigger merges for now.
4. `bistro_grid` stays in the gallery.

Done:

- Step 1, a454bf34: `environment::seen` takes the camera seen through and a function that says
  which entities are cameras, because gg-world can't name `Camera`.
- Steps 2 and 3 in one commit: views, and the ten merges that need no code: Light and lens
  (`lab.ron`), Night, Sponza, atmosphere, Fox, 3D physics, Tweens and flipbooks, Prefabs and
  hierarchy, Sprites and shapes, Text. 70 scenes to 48. They share the gallery, main.rs's docs
  and the tests, so one commit per merge would have cost more than it showed.

Decisions made while building:

- The views' keys are raw keys beside Page Up and Page Down, not an `Act`: a view's pick is the
  layer's, like a scene's, not a tick's input for scripts.
- The bar takes only the pointer, so keys and a pad keep playing the scene. It sits on a
  `hud.panel` so it reads over bright floors.
- Each lab view keeps its old Environment whole. Copying shadows' sky onto all of them made five
  views darker; under an image sky the one sun gives way to each view's sky's own anyway.
- Models' view takes the studio's sky, because it lost its fill light. Night's lights view is
  exposed two stops brighter, because it lost its dim sun.
- Sponza's walk moves 3 m down the nave, behind the atrium's camera; the building stays.

- The last four, in one commit: Interface (`interface.ron`: one page from menu, widgets and
  ui_themes, and ui's code-drawn HUD as a view), Sound (listen, sounds, music), terrain (roofs),
  platforms (parallax's layers and legend). 48 scenes to 41: 40 in the gallery and the welcome.
  - `ui/menu.ui`, `ui/widgets.ui`, `Menu`, `Widgets` and `Command::Press` are gone; `Themes`
    records the page's presses and changes, and `Command::Change` carries both.
  - The crossing recording's scene command names `interface.ron`. Its world hashes are unchanged;
    only the column that carries on from earlier ticks was rewritten.
  - Survey moves the world, so it acts only while its view shows and otherwise rests the world at
    the origin; the explorer walks only in its own view, holding its place in the others.
  - Look, Jukebox and the HUD apply only while their camera is seen. The HUD lifts its bottom
    labels over the views' bar in a scene with views.
  - Captions that the bar covered (terrain's two, Sound's panning) moved up, and the panning and
    hierarchy cameras down half a unit.

Not done, the user's to decide: AGENTS.md still calls the showcase "a scene per feature", and it
can't be edited without approval.

## Goal

The gallery lists 69 scenes, plus the welcome. Cut that to about 40, so that each engine feature is
shown in one scene, not several. Scenes that differ only in a setting become views of one
scene: buttons in the scene switch the camera and the settings.

The done check: every feature an old scene showed is shown by a view or a part of a merged scene;
every test that pinned an old scene passes on its merged scene with the same expected values; the
crossing recording replays.

## What's there

70 files in `games/showcase/scenes`: 69 in the gallery and `welcome.ron`, the backdrop. 52 tests
in [tests.rs](../games/showcase/src/tests.rs), 34 of which open one scene by name.

The worst overlap is in Light and lens. 12 scenes are one studio: the same floor (`tiles.gltf`),
spheres, crate, torus and sky (`sky.hdr`), each with one Environment field changed. Examples:

- `lens.ron` and `grading.ron` differ only in `lens` and `color_grading`.
- `atmosphere.ron` and `exposure.ron` are the same day cycle. `exposure.ron` adds `auto_exposure`
  and two lamps.
- `antialiasing.ron` is `shadows.ron`'s sky, sun and spins, with slats added and SMAA instead of
  TAA.
- All of them set AO and bloom alike, and all but antialiasing use TAA.

The inventory below groups the scenes as the gallery does. The verdicts:

- **Keep**: nothing else shows the feature.
- **→ X**: merge into scene X, as a view or a part of it.

### Light and lens (21 → 7)

| Scene | Shows | Verdict | Test |
|---|---|---|---|
| sponza | Sponza with fog, AO, bloom, reflections, auto exposure | Keep, as **Sponza**, with fog and walk merged in | |
| fog | Sponza in height fog | → Sponza, a view | |
| walk | A character walking Sponza, pushing crates | → Sponza, a view following the walker | |
| bistro | Bistro, 96 lamps | Keep | |
| bistro_grid | 16 Bistros, a stress test | Keep | |
| diorama | HD-2D village with tilt-shift | Keep | yes |
| atmosphere | A two-minute day, distance haze | Keep, with exposure merged in | |
| exposure | Auto exposure, noon to night | → atmosphere, views "Fixed" and "Auto" on one day | |
| shadows | Cascaded sun shadows | → **Light and lens** (new `lab.ron`), a view | |
| ambient_occlusion | AO in a corner | → Light and lens | |
| reflections | SSR on steel, stone, bronze | → Light and lens | |
| antialiasing | SMAA on slats | → Light and lens: views SMAA, TAA, off, at one pose | |
| depth_of_field | Focus at 7 m, f/1.4 | → Light and lens | |
| motion_blur | Spinning objects, 180° shutter | → Light and lens | |
| lens | Vignette, aberration, grain | → Light and lens | |
| grading | Golden-hour grade | → Light and lens: views graded and plain, at one pose | |
| sky | The materials lit only by the sky | → Light and lens (see "Visible changes") | |
| lights | Materials under sun, point and spot | → **Night** (new `night.ron`), a view | |
| bloom | Neon, sparks, glow at night | → Night | |
| hdr | Colors 0.25× to 16× white | → Night: unlit swatches, the same in any exposure | |
| particles | Fountain, fire, smoke, sparks, trails | → Night. It and bloom both burst sparks | |

### Worlds (12 → 11)

| Scene | Shows | Verdict | Test |
|---|---|---|---|
| terrain | Generated terrain, survey camera | Keep, with roofs merged in | |
| roofs | The terrain's caves and ruins from inside | → terrain: views "Survey" and "Explore" | |
| caves, building, fields, village, colony, factory, sand, fortress | One system each: `TileGen`/`TileLight`, construction, `TileFields`, `Schedule`, `Needs`, `Belt`/`Machine`, `Sand`, `TileRules` | Keep (colony and building: see question 3) | yes, all |
| cells | 64 m cells from files, a walker | Keep: authored cells | yes |
| world | 1,000 km of generated cells | Keep: the crossing recording | yes |

### Action (10 → 9)

| Scene | Shows | Verdict | Test |
|---|---|---|---|
| platforms | Slopes, ledges, lift, bar | Keep, with parallax merged in | yes |
| parallax | Parallax layers behind a run | → platforms, as its background | yes |
| climb | `PlatformerMotor` run | Keep (see question 3) | yes |
| horde, bullets, hitboxes, rewind, artillery, scout, swarm | One feature each | Keep (scout and swarm: see question 3) | yes, all |

### Physics and paths (5 → 4)

| Scene | Shows | Verdict | Test |
|---|---|---|---|
| physics3d | Boxes, balls, capsules down a ramp | Keep, as **Physics 3D**, with joints merged in | |
| joints | Hinges, sliders, motors, rope, CCD | → physics3d, a view | yes |
| physics, navigation, paths | 2D bodies; a 3D navmesh; a 2D navmesh | Keep | yes (2) |

### Characters and motion (8 → 4)

| Scene | Shows | Verdict | Test |
|---|---|---|---|
| skeletal | The fox's clips, blended | Keep, as **Fox** (new `fox.ron`), with states merged in | yes |
| states | The fox on a state machine | → Fox, a view | yes |
| talk | Dialogue and a shop | Keep | yes |
| models | Flat, smooth, textured, unlit glTF | → Light and lens, a view | |
| tweens | Every easing curve | Keep, as **Tweens and flipbooks** | |
| flipbooks | Sheet animation | → tweens, a view | |
| prefabs | One lantern placed four times | Keep, as **Prefabs and hierarchy** | yes |
| hierarchy | Children carried by parents | → prefabs, a view | |

### Drawing (6 → 3)

| Scene | Shows | Verdict | Test |
|---|---|---|---|
| sprites | Tints, sheets, tiling, flips, blends | Keep, as **Sprites and shapes**, with shapes and shader merged in | |
| shapes | Discs and rings | → sprites, a view | |
| shader | A game's own shader | → sprites, a view | |
| text | Two fonts at any size and angle | Keep, with languages merged in | |
| languages | Arabic and Hebrew among Latin | → text, a view | |
| iso | Baked lit sprites, isometric | Keep | yes |

### Interface and sound (7 → 2)

| Scene | Shows | Verdict | Test |
|---|---|---|---|
| ui_themes | A page of a menu, every widget and a HUD, in two themes | Keep, as **Interface** (new `interface.ron`), with menu, widgets and ui merged in | yes |
| menu | Menu buttons by keys, pad and mouse | → Interface. `themes.ui` already has a menu | yes |
| widgets | Each widget, and a scrolling list | → Interface. `themes.ui` has every widget except the list, which moves into it | yes |
| ui | A HUD drawn by code | → Interface, a view | |
| listen | 3D chimes found by turning | Keep, as **Sound** (new `sound.ron`), with sounds and music merged in | |
| sounds | Panned bells and a passing hum | → Sound. listen already shows sound by position; the hum joins it | |
| music | A seamless loop | → Sound, a view that plays it | |

Total: 69 → 40. Question 3's merges would take it to about 36.

## Options for views

A view is a camera. Switching views makes its camera primary, which the engine already supports:
it cuts TAA's history when the primary camera changes (`Context::cut_camera`). Scripts can set
`Camera.primary`, because it's a bool.

The gap is settings. A world has one Environment. With several, the lowest ID wins and the engine
warns (`environment.tie`). Scripts can't reach an Environment's struct fields (`lens`,
`color_grading`) or optional ones (`ambient_occlusion`). So nothing can give each view its own
settings today.

| Option | For | Against |
|---|---|---|
| **A. An Environment on a camera's entity applies to that camera's view** (engine) | The standard design: Godot's `Camera3D.environment` and Unreal's per-camera post-process settings work this way. Each view's settings sit on its camera in the scene file, edited in the Inspector. Any game can use it, for example for a cutscene's grade. About 30 lines in `environment::seen` and its one caller | Changes a design rule: the Environment's doc says a world has one, and ARCHITECTURE.md's Rendering says ties go to the lowest ID. The editor's and tools' viewports see through no camera, so they use the primary camera's |
| B. A showcase component `View { environment: Environment }`, copied into the world's Environment by the showcase's code on a switch | No engine change | Two copies of each setting. An edit in the Inspector to the world's Environment is overwritten at the next switch. Only the showcase gets it |
| C. A prefab per preset, which a script spawns while despawning the old one | No Rust | About 15 more files, and the IDs change at each switch |

**Pick: A.**

## Interfaces

Engine, gg-world's [environment.rs](../crates/gg-world/src/environment.rs):

```rust
/// The environment the view renders `world` with, seen through `camera`.
///
/// - `camera`'s own [`Environment`], if its entity has one.
/// - Otherwise the lowest ID's among entities without a [`Camera`]. Several of those warn
///   (`environment.tie`) when they arise and when they change. `warned` tracks the tie.
///
/// The environments of other cameras don't apply.
pub fn seen(world: &World, camera: Option<Entity>, warned: &mut Option<Tie>) -> Option<Environment>
```

- [frame.rs](../crates/gg-engine/src/layer/frame.rs):767 passes the camera that the view sees
  through. A viewport that sees through no camera, such as the editor's or a tool's, passes the
  primary camera.
- Auto exposure keeps one meter, so it adapts from the last view's level after a switch. That's
  intended: the eye adapts too.

Showcase:

- `View { order: u32 }`, a component on each view's camera. Its `Name` labels the view's button,
  and `order` sorts the buttons.
- `ui/views.ui`: a bar along the bottom with a button per view, the current one lit. It shows only
  in scenes that have views.
- `Act::View`: keys 1 to 9 pick a view, V steps to the next, and so does the pad's Select (Xbox's
  View button). These are free today. Tab and the D-pad stay free, because they move a game's UI's
  focus, which the Interface scene's page needs.
- `Command::View { entity }`: makes that camera primary and the rest not. Recordings keep it.
- The components that drive per-view UI and sound (`Themes`, `Hud`, `Jukebox`) apply while the
  camera the view sees through has them, not while any entity does. A small helper in `ui.rs`
  answers "the components of the camera seen through".
- Scene scripts that move something only in their own view, such as `survey.luau` and
  `explorer.luau` in the terrain, read `Camera.primary` on their view's camera.

The views are Rust for the same reason the menu and widgets are. The UI must hide as the scene
goes, and only the layer sees that.

## Tests

- **Engine** (fails on revert): a camera's own Environment wins for its view. Another camera's
  doesn't apply. Without one, the world's applies. A tie warns only among the world's. Beside
  `the_lowest_ids_environment_is_seen`.
- **Views** (fails on revert): pressing a view's button, or its number key, makes its camera
  primary and unmakes the old one; the seen Environment is the new camera's; V wraps.
- **Moved tests**: 9 tests pin a scene that merges: prefabs, joints, menu, widgets, ui_themes,
  states, skeletal, platforms and parallax. Each opens the merged file instead, and finds its
  entities by the same names. Expected values don't change. Entities keep
  their names and positions, so where a view sits away from the origin, the test's positions move
  with it.
- **Count**: `every_scene_loads_and_saves_as_it_is` asserts 70 scenes. That becomes 41, as agreed
  here.
- **Recording**: `crossing.recording` replays `Scene { path: "scenes/widgets.ron" }` before the
  world. That line names `scenes/interface.ron`, and `GG_UPDATE_REFERENCES=1` rewrites its hashes.
- **End to end**: the showcase under `cargo gg run`, each merged scene opened from the gallery, each
  view picked by key, mouse and pad. Before the merge, capture each old scene; after it, capture
  the view that replaces it. A gg-looker subagent compares each pair and reports differences. The
  reference player's headless run, as CI runs it.

## Steps

Each leaves the gates green.

1. Engine: a camera's own Environment, its test, and ARCHITECTURE.md's Rendering section. One
   commit.
2. Showcase: views (`View`, `views.ui`, `Act::View`, `Command::View`, the per-camera helper) and
   their test, proved on the first merge: Light and lens. One commit.
3. One commit per merge after that: Night, Sponza, atmosphere, Fox, Physics 3D, Tweens and
   flipbooks, Prefabs and hierarchy, Sprites and shapes, Text, Interface with the recording, Sound,
   terrain, platforms.

Each merge's commit holds the merged scene and the deleted old ones. It also updates the gallery's
entry, main.rs's `//!` entry, the actions' descriptions that name the old files, the moved tests
and the scene count. Scenes merge through the engine's own loader and saver, in a scratch program
that offsets each part and saves canonical RON. The scratch program isn't committed.

## Visible changes

- The gallery shows 40 scenes, with new names for the merged ones.
- **Light and lens** keeps `shadows.ron`'s sun, held still. So the views of AO, reflections, lens,
  grading, depth of field and the sky are sunlit, where today they're lit by the sky alone. The sky
  still lights them. `sky.ron`'s point, a look lit only by the sky, goes.
- **Night**: `lights.ron`'s materials are seen at night, beside bloom's neon and the particles.
- `exposure.ron`'s lamps join atmosphere's day.
- Engine: an Environment on a camera's entity stops tying with the world's. No scene in the
  repository puts one there today; the check is a grep of every scene and prefab in step 1.

## Risks and rollback

- One view's content can show in another's frame, because a merged scene draws all its parts. The
  parts are placed apart, out of each other's frames. Shadows of far parts still cost; step 2
  measures the lab's frame time against today's heaviest light scene.
- Every commit is reverted alone. Step 1 is the only engine change; reverting it brings back the
  tie rule.

## Open questions

1. Per-view settings: A (recommended), B or C?
2. Light and lens: is it OK that its views are all sunlit, losing the sky-only look?
3. Bigger merges, each a design of its own, not in the count above. Each needs its own plan.
   - climb into platforms: one platformer level on `PlatformerMotor`, whose test values change.
   - colony and building, and maybe fields: one colony whose colonists build, mine, eat and sleep.
   - scout and swarm: units that follow a flag and reveal the fog of war.
4. Keep `bistro_grid` in the gallery? It's a stress test. I'd keep it.
