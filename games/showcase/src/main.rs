//! The showcase: a scene or a view per feature the engine draws or simulates, in `scenes/`.
//!
//! The editor's Scenes panel opens each one. While the game plays, Page Down and Page Up step
//! through them in the Scenes menu's order, through `World::change_scene`. Each has its own camera.
//!
//! A card at the top left says what the scene is and what its view shows (`ui/hud.ui`): the
//! gallery's name, and the view's caption or else the gallery's sentence. In-world text is left to
//! labels of what's there and to what scripts count.
//!
//! A scene that shows several features, or one in several ways, has views: a camera for each,
//! with a [`View`] and the Environment it shows with. A bar along the bottom picks among them
//! (`ui/views.ui`), as do keys 1 to 9 and 0, Q and E, V, and a pad's shoulders and Select
//! ([`Command::View`]). The arrows at its ends show the keys or buttons that step. A scene of more
//! than six views names only the one seen, and its other tabs show their keys. Views past the tenth
//! have no key, so their tabs show their names. Each part a view looks at stands far from the
//! others, out of its frame. A part is its view's [`Scenery`] instead, in the world only while the
//! view shows, if either holds:
//!
//! - It would light the others wherever it stood, as a sun does. Such parts share one place.
//! - Something in it moves, in a scene whose other views are still. What moves anywhere in the world
//!   starts the paths the editor's Render traces over, in every view.
//!
//! A player who picks a view whose surfaces bounce light sees it once that light has settled
//! ([`Fade`]). A change of scene by Page Up and Page Down isn't hidden so.
//!
//! Play starts in `welcome.ron`, the backdrop behind the title and menus, so it holds no text. The
//! engine's mark, `models/mark.gltf`, stands at night on a wet floor, `models/wet_floor.glb`. The
//! left of the view stays dark for a menu.
//!
//! - Its metal mirrors the soft boxes of an image sky, `textures/studio.hdr`, which is black where
//!   the view looks except for a low glow that the floor mirrors.
//! - The camera and a light sway without end (`scripts/drift.luau`).
//! - A script outside the repository made the mark, the floor and the sky. The mark's outline is
//!   the engine's `assets/front_end/mark.png`'s.
//!
//! # 2D
//!
//! - `sprites.ron`, three views:
//!   - Sprites: tints, textures, a sheet's cells, tiling, crisp and smooth sampling, flips and
//!     blends.
//!   - Shapes: circles, discs and rings, crisp and faded.
//!   - Shader: the game's own shader, `shaders/plasma.slang`, reloading as it's saved.
//! - `styles.ron`, five views: art through the eras. Four show one square with a house, a tree, a
//!   well or a fountain, a chest, a wall, a merchant and a hero and a beast on their rounds
//!   (`scripts/rounds.luau`), each in a style the engine's art tools make. The last is a
//!   courtyard, for its ground. Each view's place is a prefab, its [`Scenery`].
//!   - 1-bit (`scenery/styles_onebit.prefab`): pixel art in one color, `art/styles/onebit/`.
//!   - Tiny pixels (`scenery/styles_tiny.prefab`): 16 by 16 pixels under a thick line,
//!     `art/styles/tiny/`.
//!   - Flat (`scenery/styles_flat.prefab`): `gg.flat`'s shapes, `art/styles/flat/`, before the
//!     platforms scene's backdrop.
//!   - Toys (`scenery/styles_toys.prefab`): low-polygon models in 3D, `models/styles/`, whose
//!     walkers turn and step by `scripts/march.luau`.
//!   - Real ground (`scenery/styles_real.prefab`): a courtyard in ruins, its grounds baked from
//!     `art/styles/real/` onto `models/styles/real/square.gltf`, which a script outside the
//!     repository laid out.
//! - `tweens.ron`, two views:
//!   - Tweens: along each curve, of a size, a turn, a color and an alpha. A script pops a crate.
//!   - Flipbooks: sheet animation looping, back and forth and once, at its own rates, flipped.
//! - `text.ron`, two views:
//!   - Text: the engine's own drawn fonts, as the project's `.font` files cut them (`fonts/`),
//!     outlined, shadowed, aligned, colored and turned.
//!   - Languages: Arabic and Hebrew running right to left, with Latin and digits among them and
//!     they among Latin. A bold font falls back to the engine's bold Noto, and a button's picture
//!     draws inside a sentence. Two texts set at Start show each direction's start side.
//! - `physics.ron`: 2D boxes and circles, dynamic, kinematic and static.
//! - `iso.ron`: an isometric island at dusk. Its props and people are lit billboards of sheets
//!   baked from `art/iso/`'s models, over tile maps of the ground and upright sprites of its
//!   cliffs. Two people walk their rounds (`scripts/rounds.luau`, `Gait`) as a lamp circles
//!   (`Spin`), lighting the faces turned toward it.
//!
//! # UI
//!
//! - `interface.ron`, two views:
//!   - UI files: `ui/themes.ui`, which reloads as it's saved: a menu, a slider, toggle, stepper,
//!     text field, drop-down and buttons, a scrolling list and a HUD. Keys, WASD, a pad and the
//!     mouse move the focus. Each press and change reaches the world as a command, and the page
//!     shows what the layer counted. It's in the engine's look or in `ui/brutal.theme`, which plays
//!     `sounds/tick.wav` and `sounds/click.wav`; R or a pad's North swaps them.
//!   - Drawn by code: a UI on the view's canvas: labels at its edges and corners, a tick count,
//!     and a button that lights under the cursor and counts clicks.
//!
//! # Sound
//!
//! - `sound.ron`, three views, each part far past the others' hearing:
//!   - Listen: chimes heard in 3D by a camera the mouse turns (`Look`). A click grabs the cursor,
//!     and Escape lets it go (`CursorGrab`).
//!   - Panning: sounds from where their entities are in a 2D view: bells left, middle and right
//!     (`sounds/bell.wav`), and a pluck sweeping past the view's edges (`sounds/pluck.wav`), which
//!     hums as it goes (`sounds/hum.sound`, a `SoundLoop`).
//!   - Music: `music/loop.ogg`, looping while the view shows, its volume a field.
//!
//! Scripts outside the repository synthesized the bell, the pluck, the music, the tick and the
//! click.
//!
//! # Models and animation
//!
//! - `fox.ron`, two views of Khronos's Fox, skinned. `models/fox` is CC0 by PixelMannen, rigged
//!   and animated by tomkranis, and made glTF by AsoboStudio and scurest under CC BY 4.0. See its
//!   README.
//!   - Clips: Survey, Walk and Run each on its own, blended and cross-faded.
//!   - State machine: blending by speed round a circle, with a trigger once a round.
//! - `models.ron`: models that files of Luau make from shapes, with no other tool. An edit to one
//!   shows in the running game.
//!   - `models/made/knight.model`: a ready body, `gg.biped`, in armor grown from its own parts. His
//!     cape and plume swing by themselves.
//!   - `models/made/cottage.model`: bricks, planks and shingles by patterns and repeats.
//!   - `models/made/oak.model`: bark, moss and leaves.
//! - `bodies.ron`: ten characters on the modeler's ready bodies. The five on two legs share one state
//!   machine, word for word, because their bodies have the same clips at any proportions.
//! - `prefabs.ron`, two views:
//!   - Prefabs: `prefabs/lantern.prefab` placed four times, three overriding a field, and
//!     `prefabs/lamppost.prefab` linking two. All follow their files as they're saved.
//!   - Hierarchy: children carried by their parents.
//!
//! # Light and post-processing
//!
//! - `lab.ron`, Light and lens: a studio's views, each its own Environment, under one sun that
//!   gives way to each view's image sky's own: Poly Haven's Kloofendal 48d Partly Cloudy Puresky
//!   at 1K, CC0. Each view's set is its [`Scenery`], `scenery/lab_*.prefab`, because four of them
//!   turn.
//!   - Shadows: a sun's shadows.
//!   - Ambient occlusion: shapes piled in a corner.
//!   - Reflections: screen-space reflections in steel, stone and bronze (`models/gloss.gltf`),
//!     blurring with roughness.
//!   - Antialiasing: SMAA on thin slats, rails and a pole, without ghosts.
//!   - Depth of field: a focus at 7 m, as through a lens of f/1.4, with distant glowing bulbs
//!     (`models/bulb.gltf`) spreading into round bokeh discs behind an opaque focus plaque.
//!   - Motion blur: a carousel, a spinning crate and a tumbling torus, through a 180° shutter.
//!   - Lens: vignette, chromatic aberration and grain.
//!   - Color grading: a golden hour's: warmer, more contrast and saturation, teal shadows.
//!   - Models: glTF models, flat and smooth, textured, and unlit of several nodes.
//! - `night.ron`, under one moon:
//!   - Bloom: neon tubes, sparks and a glowing sphere.
//!   - Particles: a fountain blended by alpha, a fire adding light over its smoke, a burster's
//!     sparks, and a comet's trail.
//!   - Lights: metallic-roughness materials under a point light and a spot.
//!   - High dynamic range: colors from a quarter of white's brightness to 16 times, tonemapped.
//! - `atmosphere.ron`: Hillaire's atmosphere through a two-minute day, haze deepening on towers
//!   300 m to 12 km off. Its second view adapts its exposure, down to two lamps at night, faster to
//!   light than to dark.
//! - `diorama.ron`: HD-2D, a village street at dusk seen as a miniature through a tilt-shift. Its people are pixel art
//!   posed by 3D bodies (`art/diorama`), cut lit billboards that cast long shadows. Its houses, ground and trees are
//!   `gg.diorama`'s blocks on the same grid of pixels (`models/diorama`). Three of the people walk (`scripts/stroll.luau`), and
//!   lanterns, windows, a stream and a water wheel are alive.
//!
//! # Physics, navigation and worlds
//!
//! - `physics3d.ron`, two views:
//!   - Tumbling: boxes, balls and capsules, dynamic, kinematic and static, down a ramp.
//!   - Joints: revolute, spherical and prismatic joints, motors and limits, a rope, and continuous
//!     collision against a thin turning plate.
//! - `navigation.ron`: a navmesh baked from a maze, a dozen agents walking it, its mesh and paths
//!   shown as lines. Each agent's body walks and stands as it does (`scripts/amble.luau`), and the
//!   maze's pieces are `models/navigation/`'s, a child of each collider's entity.
//! - `paths.ron`: a 2D navmesh baked from a dungeon's tile map. Slimes find their way round its
//!   walls to the hero, whom the `Walk` keys move (`scripts/roam.luau`, `scripts/chase.luau`).
//!   Each room has its own floor, furniture and `Light`. Its torches, brazier, cauldron and fountain
//!   play clips of their sheets by name, and the fires' lights waver (`scripts/flicker.luau`). The
//!   camera leans a tenth of a degree, so that what stands lower in the view draws in front.
//! - `talk.ron`: a town square whose folk talk in `ui/dialogue.ui`: wrapped lines typed out,
//!   choices, and Mira's shop spending the hero's gold (`scripts/talker.luau`,
//!   `scripts/conversations.luau`). `Walk` walks, and `Talk` or `Jump` talks and goes on.
//! - `platforms.ron`: a run past slopes, one too steep to climb, one-way ledges to jump up through
//!   and drop through, crates resting on them, a lift, a platform sweeping over a pit and a turning
//!   bar (`scripts/hop.luau`, `scripts/shuttle.luau`). `Walk` runs, `Jump` jumps, and down with
//!   `Jump` drops. Its art is flat: tiles, a hero whose clips a `Gait` plays and whose feet keep to
//!   the slopes (`scripts/planted.luau`), and coins to take (`scripts/coin.luau`). Behind it are
//!   sky, mountains, clouds, hills, trees and a foreground, each a `Parallax` layer scrolling by its
//!   own share of the camera's movement, all but the sky wrapping endlessly, and a legend of each
//!   layer's share.
//! - `bullets.ron`: a boss whose four emitters fill an arena with hundreds of bullets: a ring, a
//!   spiral, curving petals and fans aimed at the ship. The ship flies by `Walk` and fires while
//!   `Jump` is held (`scripts/pilot.luau`). Each side counts the hits it takes
//!   (`scripts/tally.luau`).
//! - `swarm.ron`: 400 rats spawned in a cellar's hall, following one flow field through doors and
//!   round pillars to a cheese, and settling round it (`scripts/rally.luau`). `Walk` moves the
//!   cheese, and the Navigation overlay shows the field's arrows.
//! - `hitboxes.ron`: two fighters whose hurt boxes (blue) and attack boxes (red) change with each
//!   cell of their sheets, baked by `art/hitboxes_suzu.art` and `art/hitboxes_goro.art`
//!   (`scripts/fighter.luau`). `Walk` steps, jumps and blocks, `Jump` punches and `Talk` kicks. The
//!   rival closes in and swings. Each hit lands once a swing, holds both in hit-stop and takes
//!   from a health bar. The camera follows the two over a yard in parallax
//!   (`scripts/ringside.luau`).
//! - `rewind.ron`: a cannon fires bouncing gears into a clock tower while a hero hops about. Holding
//!   `Rewind` plays the last 10 seconds back a tick at a time: the gears fly back into the cannon,
//!   and the clock runs backwards (`scripts/cannon.luau`, `scripts/clock_hand.luau`, `Rewind`). A
//!   violet veil and trailing ghosts show it (`dress_rewind`).
//! - `scout.ron`: three scouts walk their routes over a map under fog of war, each a `Sight` that
//!   explores the tiles round it (`scripts/scout.luau`). Foes stay hidden until a scout sees them.
//!   What none has seen lies under cloud, and what they remember in dusk (`Cloudbank`). A minimap
//!   in the top right shows the map, the fog, everyone seen and the camera's view.
//! - `artillery.ron`: two mortars lob shells over hills of tiles (`scripts/mortar.luau`). Each
//!   shell carves a crater out of the tile maps where it lands (`scripts/shell.luau`,
//!   `gg.carve`), and crates fall into the holes.
//! - `fortress.ron`: a map of materials under dusk `TileLight` whose `TileRules` make a simulation
//!   of them. Glowing lava lights grass, and fire takes the trees and the fort: flames lick over
//!   planks and leaves, wood chars and glows with embers, and it crumbles to ash that falls. A dam
//!   breaks at 6 s (`scripts/dam.luau`): water falls, puts out the fire it reaches, boils on lava
//!   into rising steam and cools it to obsidian.
//! - `cells.ron`: an 8 by 8 grid of 64 m cells in `scenes/cells`, streaming in and out round a
//!   walking character. The mouse or a pad's right stick turns the camera round it
//!   (`scripts/orbit.luau`), and `Walk` walks it the way the camera looks (`scripts/walk.luau`).
//! - `world.ron`: 1,024 m cells reaching 1,000 km out. [`world_cell`] makes them. Two fliers 1,000
//!   km apart cross the world in 25 s, after 7 s in which the camera walks, and each is a streaming source. A gate of the cells' models
//!   at the east one's start keeps them loaded, as a server's session loads nothing as it plays.
//! - `caves.ron`: a world of tiles without edges (`TileWorld`), its columns from a billion, made
//!   from a seed (`TileGen`) a chunk at a time round the miner (`StreamingSource`) and where the
//!   view looks: hills, dirt, stone, caves, ore and lava. Light floods it by tile (`TileLight`):
//!   the sky down open columns, ore and lava glowing deep, and the miner's lamp. `Walk` runs and
//!   `Jump` jumps; `Dig` digs where the pointer is (`Point`) and `Place` places a torch, within
//!   reach (`scripts/digger.luau`). On a pad, the right stick aims instead (`Aim`): `Dig` digs the
//!   first tile in its way from the miner, which a ring shows, and `Place` lights the open tile
//!   before it ([`Command::Aim`]). Chunks far behind are dropped, and what was dug in them stays
//!   dug.
//! - `sand.ron`: a cave of 384 by 216 cells of falling sand (`Sand`), each a material that falls,
//!   flows, rises, burns or eats. Sand pours through an hourglass onto crates, oil rises through
//!   water in a basin and floats on it, a torch sets a wooden frame burning to smoke, and acid eats
//!   through a shelf of rock. Solid cells collide with the crates. `Dig` paints a brush where the
//!   pointer is (`Point`) and `Place` takes the next (`scripts/painter.luau`).
//! - `village.ron`: a village of houses, a shop, a square and a field under a `Clock` whose day
//!   lasts four and a half minutes. Five villagers keep `Schedule`s, walking round walls to work,
//!   meals and bed, some otherwise on weekends or in winter (`scripts/villager.luau`). Each has a
//!   `Gait`, which plays its walk the way it goes, and each place says what's done there
//!   (`scripts/station.luau`). The sun follows the daylight and lamps light at dusk
//!   (`scripts/daylit.luau`). Trees, beds and grass change with the season
//!   (`scripts/seasonal.luau`), and the HUD shows the day and time.
//!   `Decrease` and `Increase` halve and double the time scale (`scripts/timekeeper.luau`).
//! - `climb.ron`: a climb of tiles against the clock, moved by a `PlatformerMotor`: a step, one-way
//!   ledges, a gap to jump and dash over, a shaft to wall-jump up, and a hole in a ceiling that
//!   corner correction gets a dash up through. The goal at the top starts the run again, and a
//!   HUD shows its time (`scripts/climber.luau`). `MotorJuice` squashes and stretches the climber
//!   and trails its dashes, and its `Gait` runs, jumps, falls and lands it; landings raise dust, and hard ones shake the camera. `Walk` runs,
//!   `Jump` jumps, `Dash` dashes and `Roll` rolls.
//! - `horde.ron`: a hero beset by a horde that grows to 30,000 foes over two minutes
//!   (`scripts/waves.luau`), of four kinds (`prefabs/foe_*.prefab`), each spawned past the view's
//!   edge by a spawner of its own. Its aura and two orbiting swords strike the foes round it, and
//!   its bolts fly at the nearest (`scripts/aim.luau`). Foes leave a puff and a gem
//!   (`prefabs/gem.prefab`) that flies to the hero as it comes near. The pixel art is
//!   `art/horde/*.px`. A foe plays its cells by a `Flipbook` alone, which costs a horde next to
//!   nothing, and the camera leans a tenth of a degree, so that what stands lower in the view
//!   draws in front. `Walk` walks, and the HUD shows the foes and the gems.
//!
//! - `factory.ron`: a factory whose items ride transport lines (`Belt`): miners put ore on, a
//!   line turns two corners, and another side-loads onto it. The machines (`Machine`) craft the
//!   recipes of the game's own mod (`mods/factory/data.luau`). The smelter rests (`Machine`'s
//!   `asleep`) while it crafts, and until ore arrives at its line's front while it starves. A
//!   generator's power reaches the machines through poles (`Power`), short of what they draw as
//!   they craft, so they craft slower. The mod's sink takes whatever comes to the last line's front
//!   (`mods/factory/sink.luau`). A pump fills a row of pipes (`Pipe`), which shade as their network
//!   fills.
//! - `terrain.ron`: terrain seen from above, without edges, from a seed (`TerrainGen`): seas,
//!   coasts, grassland, forest, dry ground, hills and mountains by height and moisture, rivers, ore
//!   deposits, ruins built by wave function collapse, and caves winding through the mountains.
//!   Ground draws between tiles, so coasts and banks round, and walls connect (`Joins`). Roofs
//!   draw the mountain over its caves and shingles over the ruins (`Roof`). The land rises in
//!   levels with cliffs and ramps between. A bridge climbs from each bank to a run high enough for
//!   a boat to pass under, and a walker rises and falls as it crosses (`scripts/crossing.luau`),
//!   behind the near rail, a tile world of the deck's fronts over it. Two views:
//!   - Survey: `Walk` pans, `Dash` pans faster, and `Decrease` and `Increase` zoom (`scripts/survey.luau`).
//!   - Explore: the mountains and ruins from inside. An explorer starts in a cave, its roof lifted
//!     (`Peeks`); walking out through its mouth, the mountain closes over it, and walking into
//!     another cave or a ruin lifts that roof instead. Rock and cliffs' feet stop it. `Walk` moves
//!     (`scripts/explorer.luau`). The world rests where the survey found it, unmoved.
//! - `building.ron`: walls dragged as lines, floors as rectangles, doors, and buildings of several
//!   tiles placed whole and turned, which colonists build. A cabin and a workshop stand on floors
//!   laid under their walls (a `TileWorld`'s `floors`). Every room walls and doors enclose is
//!   roofed, raised over its walls with eaves, until the explorer walks in (`RoomRoof`), and a
//!   door opens as a colonist or the explorer passes (`OpenDoor`). A bed, a furnace and a
//!   storehouse are `Footprint`s it walks round. The pointer (`Point`) plans the

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]
//!   tool `Talk` picks, ghosts showing where it fits (`gg.fits`): `Dig` drags walls along a line
//!   and floors over a rectangle, and places a door or a building, which `Turn` turns a quarter;
//!   `Place` drags a rectangle to take down (`scripts/builder.luau`). Each plan is a blueprint
//!   (`scripts/blueprint.luau`): three colonists haul its stone or wood from the piles by the
//!   storehouse (`Stock`, `Haul`, `scripts/pile.luau`), then build its frame over time (`Job`).
//!   What's taken down comes back as its materials, piled on its tile (`scripts/construction.luau`).
//!   `Walk` moves (`scripts/explorer.luau`).
//! - `fields.ron`: temperature, smoke, water and fire on a tile world's tiles (`TileFields`), on a
//!   day of 5°. Each is shown by numbers, until fields are drawn.
//!   - A stove (`FieldSource`) warms a stone room and fills it with smoke. Its walls pass little
//!     heat and no smoke or water, and its wooden door little of any, as the scene's `matter`
//!     says. A colonist's errands (`scripts/errand.luau`) open the door, which lets heat and smoke
//!     out, and the outdoors takes them. The hint shows the room's mean temperature and smoke
//!     (`scripts/thermometer.luau`).
//!   - A basin of stone walls holds water poured at one end, which levels out. A pump (`Machine`)
//!     takes it down to a quarter of a level as it crafts, as its prototype in `mods/factory`
//!     says. Its gauge shows the water's least and most depth (`scripts/basin.luau`).
//!   - A grove of trees, matter with fuel, catches fire as the lighter heats a tree
//!     (`scripts/lighter.luau`). It burns tree by tree to dirt, smoking, with rising flames and warm
//!     point lights (`prefabs/flame.prefab`, `scripts/flames.luau`), and stops at a paved path that
//!     doesn't burn; its gauge counts the trees burning and burnt (`scripts/grove.luau`).
//!   - `Dig` takes down a wall where the pointer is (`Point`), which vents the room or lets the
//!     basin out, or builds one back (`scripts/mason.luau`). `Place` lights a fire there.
//! - `colony.ron`: five colonists in a bedroom, a dining hall and a quarry, parted by doors
//!   (`PathGrid`). They mine the quarry's ore from beside it (`Quarry`, `Job`), and it grows back.
//!   Hunger and rest fall (`Needs`), and send them to the table's seats and the beds. Each walks
//!   paths round the walls (`Walker`) and plays its job's clip there (`JobClip`), such as a pick's
//!   swings. A seat's and a bed's clip begins by sitting or lying down (`scripts/settles.luau`).
//!
//! # Paths traced
//!
//! `cornell_box.ron` holds the Cornell boxes that gg-renderer's paths are held to, pixel by pixel,
//! against Cycles' renders. The editor's Render traces each as Cycles renders it.
//!
//! - It has a view of each box, all through the same camera. A view's box is a prefab, its
//!   [`Scenery`], which takes the last view's place: each box's lights would light the others'.
//! - Each box's file in gg-renderer's `tests/references` gives its model, which a test writes
//!   (`models/cornell_box*.glb`), and its camera and lights.
//! - The scene is exposed at 1 under no sky, tonemapped by AgX, as Blender shows Cycles' render.
//!
//! Its views:
//!
//! - Ceiling light (`prefabs/cornell_box.prefab`): lit only by the light in its ceiling, an
//!   emitter. Only paths traced light by an emitter, so the raster shows the box dark.
//! - Lamps and sun (`prefabs/cornell_box_lights.prefab`): its ceiling closed, lit by three point
//!   lights and the sun through its open front.
//! - Silver and gold (`prefabs/cornell_box_metal.prefab`): its blocks rough silver and gold, lit
//!   by its ceiling's light and the sun.
//! - Plastic (`prefabs/cornell_box_plastic.prefab`): its blocks black plastic, the tall one glossy
//!   and the short one rough, lit by its ceiling's light and the sun.
//! - Textures (`prefabs/cornell_box_textured.prefab`): a tiled floor, a back wall of mapped facets,
//!   a block whose metallic and roughness come from maps, a ridged copper face and a patterned
//!   ceiling light, lit by it and the sun. Its textures are sampled at the nearest texel.
//! - Smooth spheres (`prefabs/cornell_box_smooth.prefab`): three coarse smooth spheres, of chalk,
//!   of knobs a normal map gives, and of brass, lit by its ceiling's light and the sun, their
//!   terminators toward the camera.
//! - Glass (`prefabs/cornell_box_glass.prefab`): solids of smooth glass, lit by its ceiling's light
//!   and the sun: a block that absorbs toward cyan, a clear sphere, and an amber sphere of water's
//!   IOR. Paths traced refract through them; the raster passes what's behind straight through.
//! - Rough glass (`prefabs/cornell_box_rough_glass.prefab`): the same solids, rough: a frosted
//!   block, a clear sphere of roughness 0.2 and an amber one of 0.45.
//! - Thin glass (`prefabs/cornell_box_thin_glass.prefab`): thin walls of glass where the short
//!   block stood: a smooth green pane, a frosted pane before the tall block, and a floating
//!   bubble.
//! - Clearcoat (`prefabs/cornell_box_coat.prefab`): the tall block red car paint under a glossy
//!   clearcoat, the short one blue under a rough one, and a sphere of a dielectric of IOR 1.8,
//!   orange head-on, lit by its ceiling's light and the sun.
//! - Sized lights (`prefabs/cornell_box_sized_lights.prefab`): its ceiling closed, lit by three
//!   lamps of different radii, one round an opaque bulb, a spot with a radius and a sun with an
//!   angle, with blocks of silver and glossy black plastic.
//! - Coats under sized lights (`prefabs/cornell_box_coat_lights.prefab`): the clearcoat view's two
//!   blocks under three lamps with radii and a sun with an angle.
//! - Cloth (`prefabs/cornell_box_cloth.prefab`): the tall block dark red velvet, the short one light
//!   cotton, and a sphere of blue car paint under dust, with a linen curtain and a paper lantern
//!   that let light through, lit by its ceiling's light and the sun.
//! - Fog (`prefabs/cornell_box_fog.prefab`): the first box full of fog, lit by its ceiling's light and
//!   a small blue lamp. The view has an environment of its own, for the fog.
//!
//! # Render lab
//!
//! `render_lab.ron` has a view for each of 12 hard cases of photoreal rendering, and two up close, for
//! the realtime raster to be compared with paths traced (`gg render-lab`).
//!
//! - Each view's place is a prefab, its [`Scenery`], `scenery/render_lab_*.prefab`, in meters,
//!   candela and lux. Its exposure is fixed, and it has bounce light, ambient occlusion and
//!   ray-traced reflections.
//! - A test makes the models and textures in code, `models/render_lab/`, so each material's numbers
//!   are in `src/tests/render_lab/`. `GG_UPDATE_REFERENCES=1 cargo test -p showcase render_lab`
//!   writes them. The potted shrub, chair, table, houses and street lamp stand in several places.
//! - Lights have real sizes: a bulb's radius of 2.1 cm, a street lamp's of 5 cm, the sun's 0.53
//!   degrees. A closed bulb would shut in a light traced as a point, so the lamps' shades hide that
//!   they hold none, and a street lamp's light is under its lens, whose own glow is dim beside it.
//! - No view is graded or blurred, because paths traced show none of that. None is fogged:
//!   `sponza.ron` has two that are.
//!
//! Its views:
//!
//! - Courtyard: sun on colored plaster, whose light bounces into an arcade's deep shade.
//! - Window room: a room lit by the sky and the sun through its one window.
//! - Lamp room: three shaded lamps and a spot at night. A wall 9 cm thick parts it from a dark room
//!   past a doorway, which the lamps must not leak into.
//! - Night street: street lamps and a lit shop window on asphalt after rain, whose roughness goes
//!   from 0.05 in puddles to 0.55. The sky is an atmosphere's, its sun below the horizon.
//! - Glossy hall: a stone floor in strips of roughness 0.05 to 0.6, before tall windows and bright
//!   and dark plinths.
//! - Metals: gold, copper, steel and aluminum, balls of roughness 0.05 to 0.6 and turned pieces.
//! - Car paint: a metallic base under KHR_materials_clearcoat.
//! - Cloth: velvet over a ball and cotton over a chair, with KHR_materials_sheen. The test lets both
//!   fall by position-based dynamics.
//! - Skin: a sculpted head by a tall window, the sun on it from behind. Its subsurface scattering's
//!   numbers have a place in `bust.rs`'s `skin`, for when the engine has any.
//! - Foliage: potted plants, vines and a hedge of masked cards, the sun behind them.
//! - Glass: bottles, a carafe, a tumbler and a leaning pane, solids that absorb, in a window.
//! - Emitters: a room lit by a panel, a strip and a globe that glow, and no light. The raster lights
//!   nothing by emission directly, so only bounce light shows any of it there.
//! - Lamplit wall and Lamplit chest: the lamp room from a meter away, where grain, sparks and patches
//!   show most.
//!
//! # Sponza and Bistro
//!
//! These need `cargo gg fetch` first.
//!
//! - `sponza.ron`, three views of Sponza:
//!   - Atrium: in a low fog under its sun's sky, with AO, bloom, color grading, reflections, auto
//!     exposure and a light lens.
//!   - Height fog: in a height fog that the Puresky and its sun light, the sky turned so the sun
//!     falls down the courtyard in a shaft.
//!   - Walk: a character walking it, colliding with its triangles and pushing crates, a camera
//!     following it (`CameraFollow`). The mouse or a pad's right stick turns the camera round the
//!     character (`scripts/orbit.luau`), and `Walk` walks it the way the camera looks.
//! - `volumetrics.ron`, Volumetric fog: Sponza at night, in a fog that takes the moon's shadows,
//!   so the moonlight falls down its courtyard in a shaft. Fire bowls light the fog round them. Its
//!   sky is the clear color, because an image sky's sun would take the moon's place.
//! - `bistro.ron`: Amazon Lumberyard Bistro: specular-glossiness materials, BC7 DDS images, its sun
//!   and 96 point lights, under a dusk sky dim enough for the lamps to show.
//! - `bistro_grid.ron`: 16 Bistros, 4 by 4, each with its lights, seen from the air.
//!
//! The Luau scripts in `scripts/` each say at their top what they do.
//!
//! The reference player runs the package without this code. Animation, navigation and physics still
//! step, but nothing the code registers or makes is there: the walking, the components this file
//! defines, and the world's cells.

// A build without `dev`, as it ships, shows no console on Windows. Its JSON log still records the
// run. Output piped to another process still arrives.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]

mod clouds;
mod components;
mod fade;
mod gallery;
mod systems;
mod ui;

use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::math::IVec3;
use gg_engine::prelude::*;
use gg_engine::reflect::Value;
use gg_engine::{Cell, CursorGrab, FrontEnd, Grab, InputDevice, Look, MeshDraw, Music};
use gg_engine::{Data, GameMod, Grant, Mods};

use components::{Hud, Jukebox, NavmeshLines, Themes, Tone, View, register, shown};
#[cfg(doc)]
use components::{Plasma, Scenery};
use fade::Fade;
use systems::{apply, dress_rewind};
use ui::{draw_hud, drive_dialogue, drive_hud, drive_themes, drive_views, on_button, said};

#[cfg(test)]
mod tests;

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game. `main` runs it, its recordings replay it, and a restart in place builds it again
/// (`App::hot`).
fn app() -> App {
    let app = gg_engine::game!("Showcase").hot(app).bounce_light();
    app.layer(Showcase::new())
        .debug_overlays()
        .front_end(front_end())
}

/// The launcher, the title, the gallery and the credits, over [`START`].
fn front_end() -> FrontEnd {
    let fox = [
        "Fox by PixelMannen",
        "Rigged and animated by tomkranis, CC BY 4.0",
        "Made glTF by AsoboStudio and scurest, CC BY 4.0",
    ];
    FrontEnd::new("SHOWCASE")
        .launcher()
        .levels(gallery::levels())
        .levels_called("Scene", "Scenes")
        .music("music/title.ogg")
        .credit(
            "Places",
            ["Sponza by Crytek", "Bistro by Amazon Lumberyard, CC BY 4.0"],
        )
        .credit("Characters", fox)
        .credit("Sky", ["Kloofendal 48d Partly Cloudy by Poly Haven"])
}

/// What the keys, the pointer and a pad do: walk the walkers of `walk.luau`, have them jump, talk
/// in `talk.ron`, rewind in `rewind.ron`, dig and place tiles in `caves.ron`, aim there by a pad,
/// build in `building.ron` and `fields.ron`, light fires in `fields.ron`, paint in `sand.ron`,
/// change the time scale in `village.ron`, and dash and roll in `climb.ron`.
/// The layer shares them, so the scripts and motors read them by name (`gg.action`,
/// `PlatformerMotor`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Walk,
    Jump,
    Talk,
    Rewind,
    Dig,
    Place,
    Decrease,
    Increase,
    Dash,
    Roll,
    Turn,
    Point,
    Aim,
}

/// What the mouse, the menus and the page keys do, queued for the next tick. Recordings keep them.
#[derive(Clone, Debug, PartialEq, Reflect)]
enum Command {
    /// Counts a click on the HUD's button, on each [`Hud`].
    Click,
    /// Turns each [`Look`] by the mouse's raw motion, right and down, while the cursor is grabbed.
    Look { by: Vec2 },
    /// Records on each [`Themes`] that the page's control named `widget` changed to `value`, or,
    /// with `value` `pressed`, that it was pressed. Back is the control `back`.
    Change { widget: String, value: String },
    /// Swaps the theme of each [`Themes`].
    SwapTheme,
    /// Replaces the world's entities with the scene at `path`, from the game's directory.
    Scene { path: String },
    /// Makes the camera of the [`View`] of `order` primary, and the other views' not, and puts its
    /// [`Scenery`] in place of theirs. Nothing changes if no view has it.
    View { order: u32 },
    /// Has each digger, `scripts/digger.luau`'s, aim by a pad's right stick (`Aim`), or by the
    /// pointer (`Point`): its `stick`. The layer sends it as the player's device changes.
    Aim { stick: bool },
}

/// The scripts' types that read the pointer (`Point`): `scripts/painter.luau`'s,
/// `scripts/builder.luau`'s and `scripts/mason.luau`'s. While the world has one, a pad's right
/// stick moves the pointer. A digger reads the stick itself ([`Command::Aim`]).
const POINTED: [&str; 3] = ["Painter", "Builder", "Mason"];

/// The script's type that aims by a pad's right stick while the player plays by pad
/// ([`Command::Aim`]).
const DIGGER: &str = "Digger";

/// A corner of the plasma's square, laid out as `shaders/plasma.slang` reads it.
#[repr(C)]
#[derive(Clone, Copy, ShaderData)]
struct Corner {
    position: Vec3,
    uv: Vec2,
}

/// What `shaders/plasma.slang` draws a square in, laid out as it reads it: a [`Plasma`]'s fields.
#[repr(C)]
#[derive(Clone, Copy, ShaderData)]
struct Waves {
    tint: Vec4,
    cells: f32,
    speed: f32,
    pad: Vec2,
}

/// How long music takes to fade in as it starts and out as it stops.
const MUSIC_FADE: Duration = Duration::from_millis(1500);

/// How long the music's bus takes to reach a jukebox's volume.
const VOLUME_FADE: Duration = Duration::from_millis(100);

/// The start scene, as the project's manifest names it.
const START: &str = "scenes/welcome.ron";

/// The folder of `world.ron`'s cells. It holds no file, because [`world_cell`] makes each cell.
const WORLD_FOLDER: &str = "scenes/world";

/// The world's first and last cells, each 1,024 m on a side.
/// The world is 977 cells along x and z, reaching 1,000 km from the origin, at y 0.
const WORLD_CELLS: [[i32; 3]; 2] = [[0, 0, 0], [976, 0, 976]];

/// The ground tile's model in `world_cell`: a 1 m desert terrain slab whose top is at y 0.5.
const WORLD_GROUND: &str = "a4c4000000000001";

/// The props a cell of the world holds, by kind.
/// Each has its name, its model, and its base's height over the ground as a multiple of its size.
const PROPS: [(&str, &str, f64); 4] = [
    ("Mesa", "a4c4000000000002", 0.0),
    ("Arch", "a4c4000000000003", 0.0),
    ("Tower", "a4c4000000000004", 0.0),
    ("Monolith", "a4c4000000000005", 0.0),
];

/// Cell `cell` of the world, as a canonical scene file would hold it.
///
/// The cell holds a tile of ground to stand on and four props. A hash of the cell picks the props.
///
/// Each entity's ID is the cell's place and its number. So every run, peer and platform makes the
/// cell the same, and no other entity shares an ID. Each entity stands within the cell, because a
/// streamed root belongs to the cell it stands in. So the cell goes out keeping nothing.
fn world_cell(cell: Cell) -> String {
    let [x, _, z] = cell.0.to_array();
    let place = u64::from(x.unsigned_abs()) << 28 | u64::from(z.unsigned_abs()) << 8;
    let id = |n: u64| format!("{:016x}", 0x5ce2_0000_0000_0000 | place | n);
    let [x, z] = [x, z].map(|n| f64::from(n) * 1024.0);
    let mut text = String::from("(\n    entities: {\n");
    write!(
        text,
        r#"        "{id}": (
            BoxCollider3D: (
                offset: (0.0, 0.0, 0.0),
                size: (1.0, 1.0, 1.0),
                density: 1.0,
                friction: 0.5,
                restitution: 0.0,
                sensor: false,
                membership: 4294967295,
                filter: 4294967295,
            ),
            ModelRoot: ("{WORLD_GROUND}"),
            Name: ("Ground"),
            RigidBody3D: (
                body_type: Static,
                fixed_rotation: false,
                continuous_collision: false,
                velocity: (0.0, 0.0, 0.0),
                angular_velocity: (0.0, 0.0, 0.0),
            ),
            Transform: (
                translation: ({x:?}, 0.0, {z:?}),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1024.0, 1.0, 1024.0),
            ),
        ),
"#,
        id = id(0),
        x = x + 512.0,
        z = z + 512.0,
    )
    .expect("a string takes any text");
    for n in 1..=4 {
        let hash = mix(place | n);
        let (name, model, up) = PROPS[(hash % 4) as usize];
        let [east, south] = [8, 24].map(|at| ((hash >> at) % 896 + 64) as f64);
        let size = ((hash >> 40) % 33 + 36) as f64;
        write!(
            text,
            r#"        "{id}": (
            ModelRoot: ("{model}"),
            Name: ("{name}"),
            Transform: (
                translation: ({x:?}, {y:?}, {z:?}),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: ({size:?}, {size:?}, {size:?}),
            ),
        ),
"#,
            id = id(n),
            x = x + east,
            // On the ground. The ground's top is half a unit up.
            y = 0.5 + size * up,
            z = z + south,
        )
        .expect("a string takes any text");
    }
    text + "    },\n)\n"
}

/// SplitMix64's step of `seed`: a hash that is the same on every platform.
fn mix(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The keys that pick views 1 to 10.
const VIEW_KEYS: [Key; 10] = [
    Key::Digit1,
    Key::Digit2,
    Key::Digit3,
    Key::Digit4,
    Key::Digit5,
    Key::Digit6,
    Key::Digit7,
    Key::Digit8,
    Key::Digit9,
    Key::Digit0,
];

/// The order of the [`View`] that `key` picks in `world`: one of [`VIEW_KEYS`] its own, V and E the
/// next and Q the one before ([`stepped_view`]). `None` if no view has it.
fn picked_view(world: &World, toward: Option<u32>, key: Key) -> Option<u32> {
    match key {
        Key::KeyV | Key::KeyE => return stepped_view(world, toward, true),
        Key::KeyQ => return stepped_view(world, toward, false),
        _ => {}
    }
    let at = VIEW_KEYS.iter().position(|&picks| picks == key)?;
    let order = u32::try_from(at + 1).expect("ten keys");
    world
        .query::<&View>()
        .any(|view| view.order == order)
        .then_some(order)
}

/// The order of the [`View`] that the view sees through, if it's one.
fn seen_view(world: &World) -> Option<u32> {
    let mut views = world.query::<(&Camera, &View)>();
    (views.find(|(camera, _)| camera.primary)).map(|(_, view)| view.order)
}

/// The order of the [`View`] after the one the view sees through, or is on its way `toward`, or the
/// first after the last. Not `forward`, the one before it, or the last before the first. `None`
/// without views.
fn stepped_view(world: &World, toward: Option<u32>, forward: bool) -> Option<u32> {
    let seen = toward.or_else(|| seen_view(world));
    let orders = || world.query::<&View>().map(|view| view.order);
    if forward {
        let after = |past: u32| orders().filter(|&order| order > past).min();
        after(seen.unwrap_or(0)).or_else(|| after(0))
    } else {
        let before = |next: u32| orders().filter(|&order| order < next).max();
        before(seen.unwrap_or(u32::MAX)).or_else(|| before(u32::MAX))
    }
}

/// The game's scenes, by their paths from the asset root: [`START`], then the gallery's order, as
/// the Scenes menu lists them. Any the gallery lacks follow by name.
/// A run from a package (a build without `dev`) lists the package's. Otherwise it lists the scenes
/// folder's.
fn scenes(cx: &Context) -> Vec<String> {
    let root = cx.asset_root().unwrap_or(Path::new(""));
    let mut paths = cx.package_files();
    if paths.is_empty() {
        let listed = std::fs::read_dir(root.join("scenes")).into_iter().flatten();
        paths = listed.flatten().map(|entry| entry.path()).collect();
    }
    let scene = |path: &PathBuf| {
        let within = path.strip_prefix(root).ok()?;
        let parts: Option<Vec<&str>> = within.iter().map(|part| part.to_str()).collect();
        let parts = parts?;
        let ron = within.extension().is_some_and(|ext| ext == "ron");
        (ron && parts.len() == 2 && parts[0] == "scenes").then(|| parts.join("/"))
    };
    let mut scenes: Vec<String> = paths.iter().filter_map(scene).collect();
    let gallery: Vec<String> = gallery::levels()
        .into_iter()
        .map(|level| level.scene)
        .collect();
    scenes.sort_by_cached_key(|scene| {
        let listed = gallery.iter().position(|listed| listed == scene);
        (scene != START, listed.unwrap_or(usize::MAX), scene.clone())
    });
    scenes
}

/// What the showcase loads beside its scripts, for its scenes' components.
struct Assets {
    /// The sounds, by [`Tone`].
    tones: [Sound; 2],
    music: Music,
    /// Inter Bold, for the HUD.
    font: Font,
    /// The plasma's square and shader.
    square: Mesh<Corner>,
    plasma: Shader<Corner, Waves>,
    /// What the scenes count, `ui/hud.ui`.
    hud: GameUi,
    /// The conversation and the hero's purse, `ui/dialogue.ui`, which `talk.ron`'s script sets.
    dialogue: GameUi,
    /// The page of a menu and widgets, `ui/themes.ui`, as [`Themes`] drive it and give it a theme.
    themes: GameUi,
    /// The views' bar, `ui/views.ui`, while the world has a [`View`].
    views: GameUi,
}

impl Assets {
    /// Loads the assets, by their paths from the asset root.
    /// Fails with the first that doesn't load, such as a shader that doesn't compile.
    fn load(cx: &mut Context) -> Result<Self, Error> {
        let sound = |cx: &mut Context, name: &str| cx.add_sound(name, format!("sounds/{name}.wav"));
        let tones = [sound(cx, "bell")?, sound(cx, "pluck")?];
        // What `sound.ron` names.
        cx.add_sound("hum", "sounds/hum.sound")?;
        let music = cx.add_music("loop", "music/loop.ogg")?;
        let font = cx.add_font("Inter Bold", "fonts/Inter-Bold.ttf")?;
        let plasma = cx.add_shader("plasma", "shaders/plasma.slang", Blend::Opaque)?;
        let corners = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|[u, v]| Corner {
            position: Vec3::new(u - 0.5, v - 0.5, 0.0),
            uv: Vec2::new(u, v),
        });
        let square = cx.add_mesh("plasma", &corners, &[0, 1, 2, 0, 2, 3]);
        let square = square.expect("the square is two whole triangles");
        let hud = cx.add_ui("hud", "ui/hud.ui")?;
        let dialogue = cx.add_ui("dialogue", "ui/dialogue.ui")?;
        let themes = cx.add_ui("themes", "ui/themes.ui")?;
        let views = cx.add_ui("views", "ui/views.ui")?;
        Ok(Self {
            tones,
            music,
            font,
            square,
            plasma,
            hud,
            dialogue,
            themes,
            views,
        })
    }
}

/// The game's own mod, `mods/factory`: the factory's items, recipes and machines, and its sink.
/// A package leaves mods' folders out, so the game compiles it in.
const FACTORY: GameMod<'static> = GameMod {
    manifest: include_str!("../mods/factory/mod.ron"),
    files: &[
        ("data.luau", include_str!("../mods/factory/data.luau")),
        ("sink.luau", include_str!("../mods/factory/sink.luau")),
    ],
};

/// The game's layer. A script, an asset or the start scene that doesn't load ends the run.
struct Showcase {
    actions: Actions<Act>,
    commands: Queue<Command>,
    /// Once loaded.
    assets: Option<Assets>,
    /// The ticks, from the load until the run takes them.
    play: Option<Play>,
    /// Whether the run's theme is `ui/brutal.theme`, as [`Themes`] last asked.
    brutal: bool,
    /// The text of the HUD's numbers, kept so that frames reuse its room.
    text: String,
    /// The looks turn while it holds the cursor: from a click in the view until Escape, while the
    /// world has a look.
    grab: CursorGrab,
    fade: Fade,
    /// The scenes, in the Scenes menu's order, for Page Up and Page Down.
    scenes: Vec<String>,
}

/// The game's ticks: the commands, then the scripts and mods, the scenes' own systems, the
/// engine's steps, and what follows the step.
struct Play {
    commands: Queued<Command>,
    scripts: Scripts,
    /// The game's own mod, then the player's.
    mods: Mods,
    /// The data the mods declared, which the factory's machines craft by. Each tick reads it
    /// again, because a lockstep joiner's becomes its host's.
    data: Data,
    /// The chimes' sounds, by [`Tone`].
    tones: [Sound; 2],
    /// The plasmas' square and shader.
    plasma: (Mesh<Corner>, Shader<Corner, Waves>),
    /// Each tick's scratch, kept so ticks reuse its room.
    rang: Vec<(Entity, Tone)>,
    drawn: Vec<(Entity, MeshDraw)>,
    tethered: Vec<(Entity, Transform)>,
    /// The bodies a tick launches, and where from, likewise.
    launched: Vec<(Entity, Transform)>,
    /// Each tick's scratch for the state labels, kept so ticks reuse its room.
    labeled: Vec<(Entity, Option<Entity>)>,
    label: String,
    /// Tiles a quarry looks at in a tick, kept for its memory.
    tiles: Vec<[i64; 2]>,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        for command in self.commands.drain() {
            apply(world, &command);
        }
        // A tick played back is the past's: nothing else runs.
        let back = step_rewind(world);
        dress_rewind(world);
        if back {
            return;
        }
        self.scripts.run(world);
        self.mods.run(world);
        clouds::drift(world);
        self.data = self.mods.data();
        self.ring(world);
        Self::burst(world);
        for hud in world.query_mut::<&mut Hud>() {
            hud.ticks = hud.ticks.saturating_add(1);
        }
        for themes in world.query_mut::<&mut Themes>() {
            themes.ticks = themes.ticks.saturating_add(1);
        }
        self.launch(world);
        systems::craft(world, tick, &self.data);
        systems::colony(world, tick, &self.data, &mut self.tiles);
        step_animation(world);
        step_navigation(world);
        step_physics(world);
        // After physics, so followers go where their targets ended up.
        step_cameras(world);
        self.tether(world);
        self.shade(world);
        self.label(world);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

impl Showcase {
    fn new() -> Self {
        let mut actions = Actions::default();
        let bound = actions.bind_all([
            (Act::Walk, Binding::WASD),
            (Act::Walk, Binding::ARROWS),
            (Act::Walk, Binding::stick(Stick::Left)),
            (Act::Jump, Binding::Button(Source::Key(Key::Space))),
            (
                Act::Jump,
                Binding::Button(Source::PadButton(PadButton::South)),
            ),
            (Act::Talk, Binding::Button(Source::Key(Key::KeyE))),
            (Act::Talk, Binding::Button(Source::Key(Key::Enter))),
            (
                Act::Talk,
                Binding::Button(Source::PadButton(PadButton::West)),
            ),
            (Act::Rewind, Binding::Button(Source::Key(Key::KeyR))),
            (
                Act::Rewind,
                Binding::Button(Source::PadButton(PadButton::LeftShoulder)),
            ),
            (Act::Dig, Binding::Button(Source::Button(MouseButton::Left))),
            (
                Act::Dig,
                Binding::Button(Source::PadButton(PadButton::RightTrigger)),
            ),
            (
                Act::Place,
                Binding::Button(Source::Button(MouseButton::Right)),
            ),
            (
                Act::Place,
                Binding::Button(Source::PadButton(PadButton::LeftTrigger)),
            ),
            (
                Act::Decrease,
                Binding::Button(Source::Key(Key::BracketLeft)),
            ),
            (Act::Decrease, Binding::Button(Source::Key(Key::Minus))),
            (
                Act::Decrease,
                Binding::Button(Source::PadButton(PadButton::DPadLeft)),
            ),
            (
                Act::Increase,
                Binding::Button(Source::Key(Key::BracketRight)),
            ),
            (Act::Increase, Binding::Button(Source::Key(Key::Equal))),
            (
                Act::Increase,
                Binding::Button(Source::PadButton(PadButton::DPadRight)),
            ),
            (Act::Dash, Binding::Button(Source::Key(Key::KeyX))),
            (Act::Dash, Binding::Button(Source::Key(Key::ShiftLeft))),
            (
                Act::Dash,
                Binding::Button(Source::PadButton(PadButton::East)),
            ),
            (Act::Roll, Binding::Button(Source::Key(Key::KeyC))),
            (
                Act::Roll,
                Binding::Button(Source::PadButton(PadButton::North)),
            ),
            (Act::Turn, Binding::Button(Source::Key(Key::KeyQ))),
            (
                Act::Turn,
                Binding::Button(Source::PadButton(PadButton::RightShoulder)),
            ),
            (Act::Point, Binding::Pointer),
            (Act::Aim, Binding::stick(Stick::Right)),
        ]);
        bound.expect("the game's bindings are each of one kind, of other sources");
        // What `gg actions` says each control does.
        let walk = "Walks every entity with a `Walk` component, in `sponza.ron` and `cells.ron`: \
                    [x, y], right and forward of where the camera named `Walk.view` looks by its \
                    `Look.yaw`, at `Walk.speed` units a second. The walker turns to face the way \
                    it walks at `Walk.turn_speed` radians a second";
        actions.describe(Act::Walk, walk);
        let jump = "Jumps every `Walk` and `Hop` entity that stands, leaving the ground at its \
                    `jump_speed` in units a second; a press in the air does nothing. In \
                    `platforms.ron`, with `Walk` held down, drops through a one-way ledge. In \
                    `bullets.ron`, held, fires the ship's gun";
        actions.describe(Act::Jump, jump);
        let talk = "In `talk.ron`, talks to the townsfolk within reach, and shows a line whole or \
                    goes on to the next. `Jump` does the same there. In `building.ron`, takes the \
                    next tool";
        actions.describe(Act::Talk, talk);
        let rewind = "In `rewind.ron`, held, plays the last 10 seconds back a tick at a time \
                      (`Rewind`)";
        actions.describe(Act::Rewind, rewind);
        let dig = "In `caves.ron`, held, digs out the tile where the pointer is (`Point`), within \
                   the digger's reach; while the player plays by pad, the first tile in the way \
                   that `Aim` points from the digger's middle. In `sand.ron`, held, paints the \
                   brush where the pointer is. \
                   In `building.ron`, plans the tool for colonists to build: a door or a building \
                   where the pointer is as it's pressed; walls along a line and floors over a \
                   rectangle, from the tile where it was pressed to the pointer's, as it's \
                   released. In `fields.ron`, takes down the wall where the pointer is, or builds \
                   one on ground";
        actions.describe(Act::Dig, dig);
        let place = "In `caves.ron`, places a torch where the pointer is, in open air within the \
                     digger's reach; while the player plays by pad, in the open tile before the \
                     one `Dig` would dig. In `sand.ron`, takes the next brush. In \
                     `building.ron`, takes down a layer on each tile of the rectangle from where \
                     it was pressed to the pointer's, as it's released: a building, else a wall \
                     or door, else a floor, a blueprint before what's built. What comes down is \
                     piled as its materials. In `fields.ron`, warms the tile where the pointer \
                     is, lighting it if it burns";
        actions.describe(Act::Place, place);
        let turn = "In `building.ron`, turns the building held a quarter clockwise, its columns \
                    and rows swapped";
        actions.describe(Act::Turn, turn);
        let point = "Where the pointer points in the world, on the plane z 0, which the mouse and, \
                     in `sand.ron`, `building.ron` and `fields.ron`, a pad's right stick move: \
                     where the scripts dig, paint and build";
        actions.describe(Act::Point, point);
        let aim = "In `caves.ron`, while the player plays by pad, the way the digger digs from its \
                   middle: [x, y], right and up. A push past 0.3 of the way sets it, and it stays \
                   as the stick comes to rest. A ring shows the tile it would dig";
        actions.describe(Act::Aim, aim);
        actions.describe(
            Act::Decrease,
            "Halves the time scale in Village or zooms out in Terrain",
        );
        actions.describe(
            Act::Increase,
            "Doubles the time scale in Village or zooms in in Terrain",
        );
        let dash = "In `climb.ron`, dashes the climber's `PlatformerMotor` 3.5 units the way `Walk` \
                    holds, one of eight, or the way it faces; one dash between landings";
        actions.describe(Act::Dash, dash);
        let roll = "In `climb.ron`, rolls the climber along the ground the way it faces, \
                    invulnerable for the roll's first 0.2 seconds";
        actions.describe(Act::Roll, roll);
        let look = "In `sound.ron`, `sponza.ron`'s Walk view and `cells.ron`, turns the camera \
                    while the cursor is grabbed, `Look.sensitivity` radians a unit: right turns \
                    right, lowering `Look.yaw`, and down looks down, lowering `Look.pitch`. The \
                    pitch stops at `Look.min_pitch` and `Look.max_pitch`: 89° either way in \
                    `sound.ron`, and 69° down to 20° up round the walkers, whose cameras orbit \
                    them (`Orbit`). A pad's right stick turns it too";
        actions.describe_control(Control::Motion, look);
        let click = "In `sound.ron`, `sponza.ron`'s Walk view and `cells.ron`, a press in the \
                     view, off its UI, grabs the cursor. In \
                     `interface.ron`, a click presses the page's button or widget under the \
                     cursor, and with the cursor on the HUD's button counts a click. On the views' \
                     bar, it picks a view";
        let left = Control::Source(Source::Button(MouseButton::Left));
        actions.describe_control(left, click);
        let cursor =
            "In `interface.ron`, the cursor over a button or widget of the page focuses it";
        actions.describe_control(Control::Cursor, cursor);
        let escape = Control::Source(Source::Key(Key::Escape));
        let back = "Lets go of the grabbed cursor, so the mouse stops looking. On \
                    `interface.ron`'s page it also presses back";
        actions.describe_control(escape, back);
        let swap = "In `interface.ron`, swaps the engine's theme and `ui/brutal.theme`";
        actions.describe_control(Control::Source(Source::Key(Key::KeyR)), swap);
        let next = "Changes to the next scene in the Scenes menu's order, wrapping from the last \
                    to the first";
        actions.describe_control(Control::Source(Source::Key(Key::PageDown)), next);
        let before = "Changes to the previous scene in the Scenes menu's order, wrapping from the \
                      first to the last";
        actions.describe_control(Control::Source(Source::Key(Key::PageUp)), before);
        let view = "In a scene with views, picks the view of its number, 0 the tenth: sees \
                    through its camera, with the Environment and screens on it";
        for key in VIEW_KEYS {
            actions.describe_control(Control::Source(Source::Key(key)), view);
        }
        let next = "In a scene with views, picks the next view, from the last to the first, as \
                    the arrow at the views' bar's right does";
        let before = "In a scene with views, picks the view before, from the first to the last, \
                      as the arrow at the views' bar's left does";
        let keys = [(Key::KeyV, next), (Key::KeyE, next), (Key::KeyQ, before)];
        let pads = [
            (PadButton::Select, next),
            (PadButton::RightShoulder, next),
            (PadButton::LeftShoulder, before),
        ];
        for (key, does) in keys {
            actions.describe_control(Control::Source(Source::Key(key)), does);
        }
        for (button, does) in pads {
            actions.describe_control(Control::Source(Source::PadButton(button)), does);
        }
        Self {
            actions,
            commands: Queue::new(),
            assets: None,
            play: None,
            brutal: false,
            text: String::new(),
            grab: CursorGrab::default(),
            fade: Fade::default(),
            scenes: Vec::new(),
        }
    }
}

impl Showcase {
    /// Hides the scenes' own screens, which the front end's are there instead of. Each is drawn
    /// until it has left.
    fn give_way(&mut self, cx: &mut Context) {
        let Some(assets) = &self.assets else {
            return;
        };
        let themed = shown::<Themes>(cx.world()).is_some();
        // The run's theme is the menus' too, so it goes with its scene.
        if !themed {
            drive_themes(cx, assets.themes, &mut self.brutal);
        }
        let others = [assets.hud, assets.dialogue, assets.views];
        for ui in (others.into_iter()).chain(themed.then_some(assets.themes)) {
            ui.show(cx, false);
            ui.draw(cx);
        }
    }

    /// Has each digger aim by a pad's right stick while the player plays by pad, and by the
    /// pointer otherwise, through a [`Command::Aim`] once its `stick` differs. It's sent from
    /// events, as the device changes with them, so a replay applies only what was recorded.
    fn aim_by(cx: &Context, commands: &Queue<Command>) {
        let stick = matches!(cx.input_device(), InputDevice::Pad(_));
        let world = cx.world();
        let Ok(mut diggers) = world.entities(Some(DIGGER)) else {
            return;
        };
        let stale = diggers.any(|digger| {
            let at = world.get_field(digger, DIGGER, "stick");
            !matches!(at, Ok(Value::Bool(on)) if on == stick)
        });
        let wanted = Command::Aim { stick };
        if stale && !commands.with_pending(|pending| pending.contains(&wanted)) {
            commands.push(wanted);
        }
    }

    /// Has a pad's right stick stand in for the mouse while the world has an entity of
    /// [`POINTED`]'s types, which reads the pointer, or a [`Look`], which the stick turns.
    fn share_stick(cx: &mut Context) {
        let world = cx.world();
        let pointed = POINTED.iter().any(|&kind| {
            let found = world.entities(Some(kind));
            found.is_ok_and(|mut found| found.next().is_some())
        });
        let looks = shown::<Look>(world).is_some();
        cx.set_stick_as_mouse((pointed || looks).then_some(Stick::Right));
    }
}

impl Layer for Showcase {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        // Each script declares the component it is. Development builds reload a script as it's
        // saved, and load one added to the folder. The game's own types come first, because the
        // walker and the orbit take `Look` as they load. The player loads them without it.
        register(cx.world_mut())?;
        let mut scripts = Scripts::new()?;
        scripts.load_folder(cx, "scripts")?;
        // Mods read the world and write only lines, as the factory's sink takes from its line.
        let grant = Grant::parse(["read", "write:Belt"]).expect("capabilities");
        let mods = Mods::load_with(cx, grant, &[FACTORY]);
        let [from, to] = WORLD_CELLS.map(|cell| Cell(IVec3::from_array(cell)));
        cx.make_cells(WORLD_FOLDER, from, to, world_cell);
        self.scenes = scenes(cx);
        // The builder spawns buildings turned, which no scene names.
        cx.add_prefabs("prefabs")?;
        // Only a scene with hitboxes, `hitboxes.ron`, has boxes to show.
        cx.set_hitboxes_shown(true);
        let assets = Assets::load(cx)?;
        self.play = Some(Play {
            commands: self.commands.queued(),
            scripts,
            mods,
            data: Data::default(),
            tones: assets.tones,
            plasma: (assets.square, assets.plasma),
            rang: Vec::new(),
            drawn: Vec::new(),
            tethered: Vec::new(),
            launched: Vec::new(),
            labeled: Vec::new(),
            label: String::new(),
            tiles: Vec::new(),
        });
        self.assets = Some(assets);
        Ok(())
    }

    /// Loads the start scene. Development builds watch it and apply its saves.
    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.load_start_scene()?;
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.play.take().map(Ticks::new)
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    /// Grabs the cursor while a look wants it, plays the music while a jukebox applies, and draws
    /// the HUD while a HUD applies and the front end's menus don't show ([`shown`]). A change of view
    /// darkens what's under the HUD.
    fn update(&mut self, cx: &mut Context, dt: Duration) {
        self.grab.set_allowed(shown::<Look>(cx.world()).is_some());
        self.grab.update(cx);
        cx.set_navmesh_shown(shown::<NavmeshLines>(cx.world()).is_some());
        Self::share_stick(cx);
        let Some(assets) = &self.assets else {
            return;
        };
        let (music, font) = (assets.music, assets.font);
        let jukebox = shown::<Jukebox>(cx.world()).copied();
        cx.play_music(jukebox.map(|_| music), MUSIC_FADE);
        if let Some(Jukebox { volume }) = jukebox
            && volume.is_finite()
        {
            cx.set_volume(Bus::Music, volume, VOLUME_FADE);
        }
        // The scenes' labels would run through the menus' words. The pause blurs them with the rest,
        // and `text.ron` has nothing else.
        let only_texts = cx.world().scene() == Some("scenes/text.ron");
        cx.set_texts_shown(!cx.in_menus() || cx.world_held() || only_texts);
        if cx.in_menus() {
            if let Some(order) = self.fade.end() {
                self.commands.push(Command::View { order });
            }
            self.give_way(cx);
            return;
        }
        let seen = seen_view(cx.world());
        let settling = cx.light_settling();
        if let Some(order) = self.fade.go_on(seen, settling, dt.as_secs_f32()) {
            self.commands.push(Command::View { order });
        }
        cx.darken(self.fade.dark());
        if let Some(hud) = shown::<Hud>(cx.world()).copied() {
            draw_hud(cx, hud, font, &mut self.text);
        }
        drive_hud(cx, assets.hud);
        drive_dialogue(cx, assets.dialogue);
        drive_themes(cx, assets.themes, &mut self.brutal);
        drive_views(cx, assets.views, self.fade.toward());
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // Queued as input for the next tick, whose scripts read it.
        self.actions.event_shared(cx, event, |_| {});
        let commands = &self.commands;
        Self::aim_by(cx, commands);
        let click = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        if *event == click
            && shown::<Hud>(cx.world()).is_some()
            && cx
                .canvas([Align::Center; 2])
                .cursor()
                .is_some_and(on_button)
        {
            commands.push(Command::Click);
        }
        if let Some(assets) = &self.assets {
            // The UIs are this run's own, like a lockstep peer's. What they say reaches the world
            // as commands.
            let change = match assets.themes.event(cx, event) {
                Some(UiEvent::Changed(widget, value)) => Some((widget.to_string(), said(&value))),
                Some(UiEvent::Pressed(widget)) => Some((widget.to_string(), "pressed".to_owned())),
                Some(UiEvent::Back) => Some(("back".to_owned(), "pressed".to_owned())),
                Some(UiEvent::Alt) => {
                    commands.push(Command::SwapTheme);
                    None
                }
                _ => None,
            };
            if let Some((widget, value)) = change {
                commands.push(Command::Change { widget, value });
            }
            // The script reads the choice pressed as input.
            let _ = assets.dialogue.event(cx, event);
            // The views' bar takes only the pointer, so keys and a pad keep playing the scene.
            let pointer = matches!(
                event,
                Event::CursorMoved { .. }
                    | Event::CursorEntered
                    | Event::CursorLeft
                    | Event::MouseButton { .. }
                    | Event::Scroll(_)
            );
            let picked = match pointer.then(|| assets.views.event(cx, event)).flatten() {
                Some(UiEvent::Pressed(button)) => button
                    .strip_prefix("view:")
                    .and_then(|key| key.parse().ok()),
                // The arrows at the bar's ends.
                Some(UiEvent::Next(by)) => stepped_view(cx.world(), self.fade.toward(), by > 0),
                _ => None,
            };
            if let Some(order) = picked {
                self.fade.pick(cx, commands, order);
            }
        }
        // The page's name field takes the keys that type, and the views' keys type too.
        let typing = shown::<Themes>(cx.world()).is_some()
            && (self.assets.as_ref())
                .is_some_and(|assets| assets.themes.focused(cx).as_deref() == Some("name"));
        if let Grab::Motion(by) = self.grab.event(cx, event) {
            commands.look(by, |by| Command::Look { by });
        }
        match *event {
            Event::Key {
                key: key @ (Key::PageUp | Key::PageDown),
                pressed: true,
                ..
            } if !self.scenes.is_empty() => {
                // Steps from the world's scene, the one the last change loaded. A refused change
                // leaves that scene in place.
                let count = self.scenes.len();
                let shown = cx.world().scene().unwrap_or(START);
                let at = self.scenes.iter().position(|scene| scene == shown);
                let by = if key == Key::PageDown { 1 } else { count - 1 };
                let at = at.map_or(0, |at| (at + by) % count);
                let path = self.scenes[at].clone();
                self.fade = Fade::default();
                commands.push(Command::Scene { path });
            }
            Event::Key {
                key,
                pressed: true,
                repeat: false,
            } if !typing => {
                if let Some(order) = picked_view(cx.world(), self.fade.toward(), key) {
                    self.fade.pick(cx, commands, order);
                }
            }
            Event::PadButton {
                button,
                pressed: true,
                ..
            } => {
                // The shoulders step either way, and Select steps on.
                let forward = match button {
                    PadButton::LeftShoulder => Some(false),
                    PadButton::RightShoulder | PadButton::Select => Some(true),
                    _ => None,
                };
                let toward = self.fade.toward();
                let picked = forward.and_then(|forward| stepped_view(cx.world(), toward, forward));
                if let Some(order) = picked {
                    self.fade.pick(cx, commands, order);
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}
