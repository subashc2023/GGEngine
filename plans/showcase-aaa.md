# The showcase at an AAA console bar

Status: audit done and first fixes made (2026-12-14). Item 1 approved as option A; in progress.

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
Platforms' legend (behind its translucent panel).

## Frame rates

Measured with `gg status` over 4 s, RTX 4090, 1600x900, frames uncapped.

| Scene | Development build | Release build |
|---|---|---|
| Terrain, Survey | 7 | 154 |
| Fox | 12 to 28 | 1,625 |
| 3D physics | 12 to 20 | 1,907 |
| Lab's slowest views | 26 to 47 | 1,665 to 2,092 |
| Navigation, World | 33 | 1,659 to 1,708 |
| Building | 55 | 1,398 |

- Fox and 3D physics run at 450 to 500 fps paused in the development build, so their cost there is
  the ticks' unoptimized code. Frames wait for the ticks. This slows only the edit-as-it-runs loop.
- Terrain's Survey runs at 7 fps paused too, so its cost is drawing. At 6.5 ms a frame on a 4090
  it's the one scene a console GPU would drop below 60 fps. Survey draws the whole map, a sprite
  per tree. DEFECTS' first Rendering row covers sprites built on the CPU.

## Ranked work (my recommendation)

1. **A caption card in place of world titles and captions** (showcase only). The HUD draws the
   level's name and the seen view's caption on a `hud.panel` scrim, at one size, inside the TV-safe
   area. Options:
   - A (recommended): `View` gains `caption: String`; scenes without views take the gallery's
     `about`. The 32 entities named Title and Caption, and the unnamed texts that act as titles,
     leave the scene files. In-world labels stay, raised to a minimum size.
   - B: keep world text, add a backing plate and a minimum size. Cheaper, but objects still pass in
     front of it, and the size still varies with the camera.
   - A changes `View`'s fields in about 13 scene files and the HUD; a scratch script on the RON
     parser moves the texts. Check: every scene captured before and after; the views test extended
     to the caption.
2. **Scene polish, no engine work:**
   - Lab: one sky and exposure across views (1, 4 and 8 are murky beside the rest; the merge kept
     each view's own environment on purpose, which this would revisit). The AO view's effect barely
     shows. The Reflections view mixes three floors.
   - World: the ground is blown white, and the fliers are a few pixels.
   - Bistro: reflections are off on its street, and its lamps leave no warm pools.
   - Diorama: a bright strip at the ground's near edge.
   - Fields: the HUD's labels cross the trees.
   - Sound: a label is cut off at the view's right edge.
   - Hitboxes: P1's label says 72 while its bar is full (unchecked).
   - Swarm and Paths: navmesh outlines over the play view.
3. **Terrain's Survey drawing cost**: profile it, then fix what dominates.
4. **gg.ui's widget chrome**: a selection pill on menu rows, arrows on option rows, filled buttons
   with hover and press states. The interface scene is C+ against console menus.
5. **Engine look features**, each a plan of its own: volumetric fog with sun shafts; glow and light
   from 2D emitters (bullets, lava, fire); soft and streaked particles; bounce light; bokeh.
6. **Art**: characters, props and tile sets for the D-grade scenes, made with `gg art`. This is the
   largest item.

The development build's tick cost (Fox, 3D physics) is left alone: optimizing gg-sim in development
builds is a build-time trade, listed in PLAN's Deferred ("Faster development builds").
