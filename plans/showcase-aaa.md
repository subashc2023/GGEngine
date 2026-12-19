# The showcase at an AAA console bar

Status: audit done and first fixes made (2026-12-14). Items 1 (as option A), 2, 3 and 4 done
(2026-12-15); item 5 done (2026-12-18); item 6 done (2026-12-19).

## Goal

Bring the showcase's scenes to what a current-generation first-party console game shows. The
showcase decides what the engine builds next (docs/PLAN.md's Roadmap), so its gaps rank the work.

## The audit

All 40 gallery scenes and their views: 65 captures at 1600x900 in a development build. Five
gg-looker agents judged them against first-party console games: 2D scenes against AAA 2D and HD-2D
releases. The captures, the brief and the agents' reports were working files and aren't kept.

| Grade | Meaning | Captures |
|---|---|---|
| A | Shippable AAA | none |
| B | Good indie | Sponza's atrium and fog, Bistro, Sixteen Bistros, Diorama, Text (both), Sprites (both still views), Tweens' flipbooks |
| C | Tech demo | most: Lab (all nine), Night, Atmosphere, Fox, 3D physics, Navigation, Interface, Sound, the action scenes |
| D | Placeholder or broken | Climb, Caves, Colony, Factory, Village, Talk, World |

What every batch put first:

- **Titles and captions are world `Text`.** Over a bright sky they're unreadable (Lab 2, 3, 6 and 7,
  Atmosphere, Sound, Fox). Objects pass in front of them (3D physics). Many are 11 to 16 px, under
  the ~20 px a TV needs at 900p. Some run outside the inner 90% (Fortress, Factory, Colony, Swarm,
  Paths). Sizes and places differ from view to view.
- **Content is primitives.** Spheres, boxes and flat rectangles stand in for characters, props and
  tiles in most scenes. The engine draws what it's given, so this is art, not rendering.
- **Effects lack energy.** 2D bullets, lava, fire and sparks don't glow or light what's near.
  Particles are hard discs. Fog has no sun shafts. Shade has no bounce light.

## Done in this pass

- **Engine crash, fixed.** Opening the building scene panicked in drawing ("a drawn entity is
  placed") in 3 of 4 tries. `World::copy_to_draw` moved a source's change tick 2²⁴ past the
  source's own, not past the drawn copy's. A scene's new world counts from near 0, far behind a
  copy that has drawn a long run. So every child that joined it after the first copy looked older
  than the last placing, and was never placed. Building's piles spawn their labels as children.
  Any game that opens a scene and then spawns children under ticks on their own thread could
  crash, and children elsewhere silently went unplaced. Test:
  `a_drawn_copy_of_a_newer_world_places_what_joins_it`.
- Lab's Lens view: chromatic aberration 1.0 to 0.35 (9 px of fringe at the corners to 3), the
  vignette 0.6 to 0.8, grain 0.08 to 0.05.
- Platforms: the title left from the parallax merge said PARALLAX; it says PLATFORMS.

Checked live and not broken: Sprites' shader view (blank only while its shader compiled on first
use), Iso (dark by design; its ground doesn't take light, which PLAN defers), the cloud over
Platforms' legend (behind its translucent panel), Hitboxes' health (the bar's fill and its label
agree; the full bar seen was the backing behind the fill).

## Frame rates

Measured with `gg status` over 4 s, RTX 4090, 1600x900, frames uncapped.

| Scene | Development build | Release build |
|---|---|---|
| Terrain, Survey | 7 | 154; about 870 headless after item 3 |
| Fox | 12 to 28 | 1,625 |
| 3D physics | 12 to 20 | 1,907 |
| Lab's slowest views | 26 to 47 | 1,665 to 2,092 |
| Navigation, World | 33 | 1,659 to 1,708 |
| Building | 55 | 1,398 |

- Fox and 3D physics run at 450 to 500 fps paused in the development build, so their cost there is
  the ticks' unoptimized code. Frames wait for the ticks. This slows only the edit-as-it-runs loop.
- Terrain's Survey ran at 7 fps paused too, so its cost was drawing. It was the main thread's, not
  the GPU's: the main thread built every tile sprite it shows, each frame. Item 3 fixed that; the
  development build wasn't measured again.

## Ranked work (my recommendation)

1. **A caption card in place of world titles and captions**: done as option A (2026-12-15).
   - `ui/hud.ui` draws the card at the top left: the gallery's name over the seen view's caption
     (`View.caption`), or the gallery's sentence in a scene without views. Words on a solid shade
     that fades past them; one line each, which a test measures. Counts stand beside the card.
   - Every entity named Title, every static Hint, and the unnamed titles of Hitboxes and Platforms
     left the scenes. Building's and Fields' hints stay, because scripts rewrite them. Physics3d's
     entities named Caption were object labels, and stay as labels.
   - The card follows `World::scene`, as the level toast does: it shows for scenes reached by the
     Scenes menu, Page Up and Down, and play. It doesn't show for a scene the editor or `gg scene
     open` opened, because no public API tells a game that file. Adding one is an engine interface
     change, left for the user's approval.
   - Scenes the card covered were reframed: Hitboxes' bars, Village, Factory, Paths, Fortress, Fox's
     state label, Night's Bloom camera. In Lab's depth of field view, the board the title stood
     on went, and words at the focus distance ("In focus at 7 m") stand in open sky.
   - World labels under about 14 px capitals at 900p were raised to about 16 px, measured by
     `world-to-screen` in every view: Village, Bullets, Physics3d, Tweens, Prefabs, Sound, Fields,
     Sand, Building, Text, Fox. Labels at 14.4 to 15.7 px stayed.
2. **Scene polish, no engine work**: done (2026-12-15), except what needs the engine or art.
   - Inside the title-safe area now: Scout's minimap, Platforms' legend, Talk's gold and prompts,
     Hitboxes' bars and legends, the views bar, and Interface's HUD view. Climb's time is in the
     HUD beside the card, as the other counts are. Interface's saves list has room.
   - Only the maze draws its navmesh (`NavmeshLines`); Swarm and Paths play without the lines.
   - Reframed: Navigation, Sound's right bell, Fox's state machine, Diorama, Sixteen Bistros (from
     the air), and Sprites' and Prefabs' views, clear of the higher views bar.
   - Fox's cross-fading label stands upright in dark ink; the pace caption went. Caves opens in a
     cavern with ore, its caves readable, under a sky. Bistro and Sixteen Bistros are at dusk, so
     their lamps show. Iso is brighter and its lamp reaches farther. World and Cells take a clear
     sky's light, not blown white; World flies at 40 m and ends inside the world, not past its
     edge. Lab's AO view darkens at radius 1 and strength 2.
   - Left as they are: Lab's views keep their own skies, as the merge chose. The Reflections view's
     three floors are its steel, stone and bronze.
   - Left for the engine or art:
     - Minimap's default margin is 24 units.
     - Bistro's street is rough, so reflections add only glints: a wet street needs its materials.
       Sixteen Bistros float over a void, which shows the model's untextured backs. World's and
       Cells' grounds are plain concrete with few props (item 6).
     - World's cells can't stream in under a flier crossing 31 km a second, so no ground shows
       until it stops.
3. **Terrain's Survey drawing cost**: done (2026-12-15). Survey's frame took 6.2 ms (p50, release,
   headless at 1600x900), nearly all of it the main thread building its three tile worlds'
   sprites. It now takes 1.15 ms; the GPU takes 0.13 ms. The four scenes with tile worlds capture
   the same byte for byte.
   - The chunks round those seen are made too. Each chunk reads the tiles round it, and those
     outside every made chunk came from the generator one at a time, every frame: about 1.5 ms.
   - A chunk of spaces draws nothing. The two bridge worlds spent about 1.1 ms walking 24 empty
     chunks each, for 7 sprites.
   - Chunks are built, and their sprites handed to the renderer, on the job system's threads.
   - Left: every sprite is still built each frame, as docs/DEFECTS.md says.
4. **gg.ui's widget chrome**: done (2026-12-15).
   Menu rows already had their highlight. Option rows show their arrows at rest, buttons are
   raised above fields, and the footer is inside the title-safe area.
5. **Engine look features**, each a plan of its own: volumetric fog with sun shafts; soft
   particles; bounce light; bokeh.
   - Glow and light in 2D and streaked particles: done (2026-12-15).
   - Volumetric fog, and the sky's light kept from covered fog so Sponza's Height fog view shows a
     shaft by day: done (2026-12-15).
   - Soft particles: done (2026-12-15).
   - Bounce light (DDGI probes): done (2026-12-18), adopted and tuned across 8 showcase scenes
     (Sponza, Bistro, Sixteen Bistros, Night, Lab, Diorama, Cornell boxes, Volumetrics).
   - Volumetric fog stability ([fog-flicker.md](fog-flicker.md)): done (2026-12-18) — 8 px froxels
     (capped at 240), middle-froxel reprojection, antithetic pairs and 8-frame cycle; both Sponza
     Height fog and Volumetrics hold within 1 level even without TAA.
   - Bokeh depth of field ([bokeh.md](bokeh.md)): done (2026-12-18) — height-scaled gather,
     bilinear taps with conservative `GatherAlpha` silhouettes, bilateral prefilter, near-over-far
     CoC guard, and Lab's bokeh bulbs and focus plaque.
   - Glowing 2D tiles and Fields' flames ([tile-glow.md](tile-glow.md)): done (2026-12-18) —
     `Tile::glow` adopted in Caves and Fortress (with dusk `TileLight`), and rising flames + point
     lights in Fields.
6. **Art**: done (2026-12-19). All seven D-grade scenes (`climb`, `caves`, `colony`, `factory`,
   `village`, `talk`, `world`) upgraded to B+/A- console craft with 14 new `gg art` recipes,
   `looks/ortho.ron` for side-view and top-down orthographic bakes, reused `terrain_baked` sheets,
   2D PBR lighting rigs (moonlit sconces, warm hearths, smelter/generator glow, street lanterns),
   five sculpted 3D PBR desert-canyon models in `world_cell()` under physical `Sky::Atmosphere`
   with seamless horizon haze, and freshly recorded `crossing.recording`.

The development build's tick cost (Fox, 3D physics) is left alone: optimizing gg-sim in development
builds is a build-time trade, listed in PLAN's Deferred ("Faster development builds").
