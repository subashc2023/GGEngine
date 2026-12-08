//! The showcase: a scene per feature the engine draws or simulates, in `scenes/`.
//!
//! The editor's Scenes panel opens each one. While the game plays, Page Down and Page Up step
//! through them in name order, through `World::change_scene`. Each has its own camera, and play
//! starts in `welcome.ron`.
//!
//! # 2D
//!
//! - `sprites.ron`: tints, textures, a sheet's cells, tiling, crisp and smooth sampling, flips and
//!   blends.
//! - `flipbooks.ron`: sheet animation looping, back and forth and once, at its own rates, flipped.
//!   Its sheet, `textures/flipbook.png`, comes from a script outside the repository.
//! - `tweens.ron`: tweens along each curve, of a size, a turn, a color and an alpha. A script pops
//!   a crate.
//! - `shapes.ron`: circles, discs and rings, crisp and faded.
//! - `text.ron`: the engine's font and the project's, aligned, sized, colored and turned.
//! - `hierarchy.ron`: children carried by their parents.
//! - `physics.ron`: 2D boxes and circles, dynamic, kinematic and static.
//! - `shader.ron`: the game's own shader, `shaders/plasma.slang`, reloading as it's saved.
//! - `iso.ron`: an isometric plaza at night. Its props are lit billboards of sheets baked from 3D
//!   models (`gg-cook bake`, at the default 8 directions and a 96-pixel cell), each showing one
//!   direction's row: `models/crate.gltf`, and a barrel, rock, column and gear from glTF models
//!   outside the repository. A barrel turns through its rows as a lamp circles (`Spin`), lighting
//!   the faces turned toward it.
//!
//! # UI
//!
//! - `ui.ron`: a UI drawn by code on the view's canvas: labels at its edges and corners, a tick
//!   count, and a button that lights under the cursor and counts clicks.
//! - `menu.ron`: a UI file, `ui/menu.ui`, which reloads as it's saved. Keys, a pad and the mouse
//!   move the focus over its buttons, to `sounds/tick.wav` and `sounds/click.wav`. Its HUD and
//!   corner panels show the layer's state, and presses reach the world as commands.
//! - `widgets.ron`: `ui/widgets.ui`'s slider, toggle, drop-down, text field and scrolling list,
//!   each change reaching the world as a command.
//!
//! # Sound
//!
//! - `sounds.ron`: sounds from where their entities are: bells left, middle and right
//!   (`sounds/bell.wav`), and a pluck sweeping past the view's edges (`sounds/pluck.wav`).
//! - `music.ron`: `music/loop.ogg`, looping while the scene is open, its volume a field.
//! - `listen.ron`: chimes heard in 3D by a camera the mouse turns (`Look`). A click grabs the
//!   cursor, and Escape lets it go (`CursorGrab`).
//!
//! Scripts outside the repository synthesized the bell, the pluck, the music, the tick and the
//! click.
//!
//! # Models and animation
//!
//! - `models.ron`: glTF models, lit, flat and smooth, textured, and unlit of several nodes.
//! - `skeletal.ron`: Khronos's Fox, skinned, playing Survey, Walk and Run each on its own, blended
//!   and cross-faded. `models/fox` is CC0 by PixelMannen, rigged and animated by tomkranis, and
//!   made glTF by AsoboStudio and scurest under CC BY 4.0. See its README.
//! - `states.ron`: the Fox on a state machine, blending by speed round a circle, with a trigger
//!   once a round.
//! - `prefabs.ron`: `prefabs/lantern.prefab` placed four times, three overriding a field, and
//!   `prefabs/lamppost.prefab` linking two. All follow their files as they're saved.
//!
//! # Light and post-processing
//!
//! - `hdr.ron`: colors from a quarter of white's brightness to 16 times, tonemapped.
//! - `bloom.ron`: neon tubes, sparks and a glowing sphere at night.
//! - `grading.ron`: a golden hour's color grading: warmer, more contrast and saturation, teal
//!   shadows.
//! - `lights.ron`: metallic-roughness materials under a sun, a point light and a spot.
//! - `sky.ron`: the same under only a sky: Poly Haven's Kloofendal 48d Partly Cloudy Puresky at
//!   1K, CC0.
//! - `atmosphere.ron`: Hillaire's atmosphere through a two-minute day, haze deepening on towers
//!   300 m to 12 km off.
//! - `exposure.ron`: auto exposure from noon to two lamps at night, faster to light than to
//!   dark.
//! - `shadows.ron`: a sun's shadows.
//! - `ambient_occlusion.ron`: shapes piled in a corner, lit only by the Puresky.
//! - `reflections.ron`: screen-space reflections in steel, stone and bronze (`models/gloss.gltf`),
//!   blurring with roughness.
//! - `antialiasing.ron`: SMAA on thin slats, rails and a pole, without ghosts.
//! - `depth_of_field.ron`: a focus at 7 m, as through a lens of f/1.4.
//! - `diorama.ron`: HD-2D, a village at sundown seen as a miniature through a tilt-shift. Its
//!   folk and trees are pixel art (`textures/diorama`), cut lit billboards that cast long shadows
//!   from the low sun and take the houses'. A traveler walks the road a texel at a time
//!   (`scripts/stroll.luau`), and torches and windows glow. A script outside the repository drew
//!   the pixel art.
//! - `motion_blur.ron`: a carousel, a spinning crate and a tumbling torus, through a 180° shutter.
//! - `lens.ron`: vignette, chromatic aberration and grain.
//! - `particles.ron`: a fountain blended by alpha, a fire adding light over its smoke, a burster's
//!   sparks, and a comet's trail.
//!
//! # Physics, navigation and worlds
//!
//! - `physics3d.ron`: boxes, balls and capsules, dynamic, kinematic and static, down a ramp.
//! - `joints.ron`: revolute, spherical and prismatic joints, motors and limits, a rope, and
//!   continuous collision against a thin turning plate.
//! - `navigation.ron`: a navmesh baked from a maze, a dozen agents walking it, shown as lines.
//! - `paths.ron`: a 2D navmesh baked from a dungeon's tile map. Slimes find their way round its
//!   walls to the hero, whom the `Walk` keys move (`scripts/roam.luau`, `scripts/chase.luau`).
//! - `talk.ron`: a town square whose folk talk in `ui/dialogue.ui`: wrapped lines typed out, choices,
//!   and Mira's shop spending the hero's gold (`scripts/talker.luau`, `scripts/conversations.luau`).
//!   `Walk` walks, and `Talk` or `Jump` talks and goes on.
//! - `platforms.ron`: a run past slopes, one too steep to climb, one-way ledges to jump up through
//!   and drop through, crates resting on them, a lift, a platform sweeping over a pit and a turning
//!   bar (`scripts/hop.luau`, `scripts/shuttle.luau`). `Walk` runs, `Jump` jumps, and down with
//!   `Jump` drops.
//! - `bullets.ron`: a boss whose four emitters fill an arena with hundreds of bullets: a ring, a
//!   spiral, curving petals and fans aimed at the ship. The ship flies by `Walk` and fires while
//!   `Jump` is held (`scripts/pilot.luau`). Each side counts the hits it takes
//!   (`scripts/tally.luau`).
//! - `parallax.ron`: a run past sky, mountains, clouds, hills, trees and a foreground, each a
//!   `Parallax` layer scrolling by its own share of the camera's movement, the far ones wrapping
//!   endlessly (`scripts/hop.luau`). `Walk` runs and `Jump` jumps.
//! - `swarm.ron`: 400 units spawned in a hall, following one flow field through doors and round
//!   pillars to a flag, and settling round it (`scripts/rally.luau`). `Walk` moves the flag, and
//!   the Navigation overlay shows the field's arrows.
//! - `hitboxes.ron`: two fighters whose hurt boxes (blue) and attack boxes (red) change with each
//!   cell of their sheet, `textures/fighter.png` (`scripts/fighter.luau`). `Walk` steps, `Jump`
//!   punches and `Talk` kicks; the rival closes in and swings. Each hit lands once a swing, holds
//!   both in hit-stop and takes from a health bar. A script outside the repository drew the sheet.
//! - `rewind.ron`: a cannon fires bouncing balls into an arena while a hero hops about. Holding
//!   `Rewind` plays the last 10 seconds back a tick at a time: the balls fly back into the cannon
//!   (`scripts/cannon.luau`, `Rewind`).
//! - `scout.ron`: three scouts walk their routes over a map under fog of war, each a `Sight` that
//!   explores the tiles round it (`scripts/scout.luau`). Foes stay hidden until a scout sees them.
//!   A minimap in the top right shows the map, the fog, everyone seen and the camera's view.
//! - `artillery.ron`: two mortars lob shells over hills of tiles (`scripts/mortar.luau`). Each
//!   shell carves a crater out of the tile maps where it lands (`scripts/shell.luau`,
//!   `gg.carve`), and crates fall into the holes.
//! - `fortress.ron`: a map of materials whose `TileRules` make a simulation of them. Lava lights
//!   grass, fire takes wood and burns to ash that falls, and a dam breaks at 6 s
//!   (`scripts/dam.luau`): water falls, boils on lava into rising steam and cools it to obsidian.
//! - `cells.ron`: an 8 by 8 grid of 64 m cells in `scenes/cells`, streaming in and out round a
//!   walking character.
//! - `world.ron`: 1,024 m cells reaching 1,000 km out. [`world_cell`] makes them. Two fliers 1,000
//!   km apart cross the world in 32 s, and each is a streaming source. A gate of the cells' models
//!   at the east one's start keeps them loaded, as a server's session loads nothing as it plays.
//! - `caves.ron`: a world of tiles without edges (`TileWorld`), its columns from a billion, made
//!   from a seed (`TileGen`) a chunk at a time round the miner (`StreamingSource`) and where the
//!   view looks: hills, dirt, stone, caves, ore and lava. Light floods it by tile (`TileLight`):
//!   the sky down open columns, ore and lava glowing deep, and the miner's lamp. `Walk` runs and
//!   `Jump` jumps; `Dig` digs where the mouse points and `Place` places a torch, within reach
//!   (`scripts/digger.luau`). Chunks far behind are dropped, and what was dug in them stays dug.
//! - `sand.ron`: a cave of 384 by 216 cells of falling sand (`Sand`), each a material that falls,
//!   flows, rises, burns or eats. Sand pours through an hourglass onto crates, oil rises through
//!   water in a basin and floats on it, a torch sets a wooden frame burning to smoke, and acid eats
//!   through a shelf of rock. Solid cells collide with the crates. `Dig` paints a brush where the
//!   mouse points and `Place` takes the next (`scripts/painter.luau`).
//! - `village.ron`: a village of houses, a shop, a square and a field under a `Clock` whose day
//!   lasts three minutes. Five villagers keep `Schedule`s, walking round walls to work, meals and
//!   bed, some otherwise on weekends or in winter (`scripts/villager.luau`). The daylight tints the
//!   village from dawn to night (`scripts/daylit.luau`), and the HUD shows the day and time. `Time`
//!   halves and doubles the time scale (`scripts/timekeeper.luau`).
//! - `climb.ron`: a climb of tiles against the clock, moved by a `PlatformerMotor`: a step, one-way
//!   ledges, a gap to jump and dash over, a shaft to wall-jump up, and a hole in a ceiling that
//!   corner correction gets a dash up through. The goal at the top starts the run again, and a
//!   HUD shows its time (`scripts/climber.luau`). `MotorJuice` squashes and stretches the climber
//!   and trails its dashes; landings raise dust, and hard ones shake the camera. `Walk` runs,
//!   `Jump` jumps, `Dash` dashes and `Roll` rolls.
//! - `horde.ron`: a hero beset by a horde that grows to 30,000 foes over two minutes
//!   (`scripts/waves.luau`), spawning past the view's edge (`prefabs/foe.prefab`). Its aura and
//!   two orbiting blades strike the foes round it, and its gun fires at the nearest
//!   (`scripts/aim.luau`). Foes drop gems (`prefabs/gem.prefab`) that fly to the hero as it comes
//!   near. `Walk` walks, and the HUD shows the foes, the gems and what the horde's step costs.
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
//!   patches, ruins built by wave function collapse, and caves winding through the mountains.
//!   Ground draws between tiles, so coasts and banks round, and walls connect (`Joins`). Roofs
//!   draw the mountain over its caves and shingles over the ruins (`Roof`). The land rises in levels with cliffs and ramps
//!   between. A bridge climbs from each bank to a run high enough for a boat to pass under, and a
//!   walker rises and falls as it crosses (`scripts/crossing.luau`), behind the near rail, a tile
//!   world of the deck's fronts over it. `Walk` pans, `Dash` pans faster, and `Time` zooms
//!   (`scripts/survey.luau`).
//! - `roofs.ron`: the terrain's mountains and ruins from inside. An explorer starts in a cave,
//!   its roof lifted (`Peeks`); walking out through its mouth, the mountain closes over it, and
//!   walking into another cave or a ruin lifts that roof instead. Rock and cliffs' feet stop it.
//!   `Walk` moves (`scripts/explorer.luau`).
//! - `colony.ron`: five colonists in a bedroom, a dining hall and a quarry, parted by doors
//!   (`PathGrid`). They mine the quarry's ore from beside it (`Quarry`, `Job`), and it grows back.
//!   Hunger and rest fall (`Needs`), and send them to the table's seats and the beds. Each walks
//!   paths round the walls (`Walker`), tinted by what it does: orange mines, green eats, blue
//!   sleeps and grey waits.
//!
//! # Sponza and Bistro
//!
//! These need `cargo gg fetch` first.
//!
//! - `sponza.ron`: Sponza in a low fog under its sun's sky, with AO, bloom, color grading,
//!   reflections, auto exposure and a light lens.
//! - `fog.ron`: Sponza in a height fog that the Puresky and a sun light.
//! - `walk.ron`: a character walking Sponza, colliding with its triangles and pushing crates, a
//!   camera following it (`CameraFollow`).
//! - `bistro.ron`: Amazon Lumberyard Bistro: specular-glossiness materials, BC7 DDS images, its sun
//!   and 96 point lights.
//! - `bistro_grid.ron`: 16 Bistros, 4 by 4, each with its lights, exposed 4 stops down.
//!
//! The Luau scripts in `scripts/` each say at their top what they do.
//!
//! The reference player runs the package without this code. Animation, navigation and physics still
//! step, but nothing the code registers or makes is there: the walking, the components this file
//! defines, and the world's cells.

// A build without `dev`, as it ships, shows no console on Windows. Its JSON log still records the
// run. Output piped to another process still arrives.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]

mod components;
#[allow(dead_code, reason = "the front end lists it")]
mod gallery;
mod systems;
mod ui;

use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use bytemuck::NoUninit;
use gg_engine::math::IVec3;
use gg_engine::prelude::*;
use gg_engine::{Cell, CursorGrab, FogOfWar, Grab, Look, MeshDraw, Music, Rewind};
use gg_engine::{Collector2D, Horde2D, SwarmSpawner2D};
use gg_engine::{Data, GameMod, Grant, Mods};

#[cfg(doc)]
use components::Plasma;
use components::{Dialogue, Hud, Jukebox, Menu, Tone, Widgets, register};
use systems::apply;
use ui::{
    HordeShown, draw_clock, draw_horde, draw_hud, draw_rewind, drive_menu, drive_widgets,
    on_button, said, write_changed, write_clock,
};

#[cfg(test)]
mod tests;

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game. `main` runs it, its recordings replay it, and a restart in place builds it again
/// (`App::hot`).
fn app() -> App {
    let app = App::new("Showcase")
        .project(env!("CARGO_MANIFEST_DIR"))
        .source(env!("GG_SOURCE"))
        .hot(app);
    app.layer(Showcase::new()).debug_overlays()
}

/// What the keys and a pad do: walk the walkers of `walk.luau`, have them jump, talk in
/// `talk.ron`, rewind in `rewind.ron`, dig and place tiles in `caves.ron`,
/// paint in `sand.ron`, change the time scale in `village.ron`, and dash and roll in `climb.ron`.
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
    Time,
    Dash,
    Roll,
}

/// What the mouse, the menus and the page keys do, queued for the next tick. Recordings keep them.
#[derive(Clone, Debug, PartialEq, Reflect)]
enum Command {
    /// Counts a click on the HUD's button, on each [`Hud`].
    Click,
    /// Turns each [`Look`] by the mouse's raw motion, right and down, while the cursor is grabbed.
    Look { by: Vec2 },
    /// Records a press of the menu's button named `button`, or `back` for back, on each [`Menu`].
    Press { button: String },
    /// Records on each [`Widgets`] that the widget named `widget` changed to `value`, or that it
    /// was pressed.
    Change { widget: String, value: String },
    /// Replaces the world's entities with the scene at `path`, from the game's directory.
    Scene { path: String },
    /// Sets the `aim` of each entity of [`AIMED`]'s types to `at`, where the mouse points in the
    /// world.
    Aim { at: Vec2 },
}

/// The scripts' types whose `aim` follows the mouse: `scripts/digger.luau`'s,
/// `scripts/painter.luau`'s and `scripts/builder.luau`'s.
const AIMED: [&str; 3] = ["Digger", "Painter", "Builder"];

/// A corner of the plasma's square, laid out as `shaders/plasma.slang` reads it.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Corner {
    position: Vec3,
    uv: Vec2,
}

/// What `shaders/plasma.slang` draws a square in, laid out as it reads it: a [`Plasma`]'s fields.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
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

/// The props a cell of the world holds, by kind.
/// Each has its name, its model, and its middle's height over the ground as a multiple of its size.
const PROPS: [(&str, &str, f64); 4] = [
    ("Crate", "11d32c53785146e8", 0.5),
    ("Torus", "25ea9ac40f5d8623", 1.0),
    ("Ball", "fbca002a5a685a47", 0.5),
    ("Crystal", "48899f3b379ae447", 0.5),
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
            ModelRoot: ("f1335e6995be98d7"),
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
        let size = ((hash >> 40) % 17 + 8) as f64;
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

/// The game's scenes, by their paths from the asset root, in name order.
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
    scenes.sort();
    scenes
}

/// What the showcase loads beside its scripts, for its scenes' components.
struct Assets {
    /// The sounds, by [`Tone`].
    tones: [Sound; 2],
    /// The menu's and widgets' cues, quiet and short.
    /// `focus` plays as the focus moves, and `press` plays as a button is pressed.
    focus: Sound,
    press: Sound,
    music: Music,
    /// Inter Bold, for the HUD.
    font: Font,
    /// The plasma's square and shader.
    square: Mesh<Corner>,
    plasma: Shader<Corner, Waves>,
    /// The menu, `ui/menu.ui`, as [`Menu`] drives it.
    menu: GameUi,
    /// The widgets, `ui/widgets.ui`, as [`Widgets`] drives them.
    widgets: GameUi,
    /// The dialogue's box, choices and purse, `ui/dialogue.ui`, which `talk.ron`'s script sets.
    dialogue: GameUi,
}

impl Assets {
    /// Loads the assets, by their paths from the asset root.
    /// Fails with the first that doesn't load, such as a shader that doesn't compile.
    fn load(cx: &mut Context) -> Result<Self, Error> {
        let sound = |cx: &mut Context, name: &str| cx.add_sound(name, format!("sounds/{name}.wav"));
        let tones = [sound(cx, "bell")?, sound(cx, "pluck")?];
        let (focus, press) = (sound(cx, "tick")?, sound(cx, "click")?);
        let music = cx.add_music("loop", "music/loop.ogg")?;
        let font = cx.add_font("Inter Bold", "fonts/Inter-Bold.ttf")?;
        let plasma = cx.add_shader("plasma", "shaders/plasma.slang", Blend::Opaque)?;
        let corners = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|[u, v]| Corner {
            position: Vec3::new(u - 0.5, v - 0.5, 0.0),
            uv: Vec2::new(u, v),
        });
        let square = cx.add_mesh("plasma", &corners, &[0, 1, 2, 0, 2, 3]);
        let square = square.expect("the square is two whole triangles");
        let menu = cx.add_ui("menu", "ui/menu.ui")?;
        let widgets = cx.add_ui("widgets", "ui/widgets.ui")?;
        let dialogue = cx.add_ui("dialogue", "ui/dialogue.ui")?;
        Ok(Self {
            tones,
            focus,
            press,
            music,
            font,
            square,
            plasma,
            menu,
            widgets,
            dialogue,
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
    scripts: Scripts,
    /// The game's own mod, then the player's, once loaded.
    mods: Option<Mods>,
    /// The data the mods declared, which the factory's machines craft by. Each tick reads it
    /// again, because a lockstep joiner's becomes its host's.
    data: Data,
    actions: Actions<Act>,
    commands: Vec<Command>,
    /// Once loaded.
    assets: Option<Assets>,
    /// Each tick's scratch, kept so ticks reuse its room.
    rang: Vec<(Entity, Tone)>,
    drawn: Vec<(Entity, MeshDraw)>,
    tethered: Vec<(Entity, Transform)>,
    /// The text of the HUD's numbers, kept so that frames reuse its room.
    text: String,
    /// Each tick's scratch for the state labels, kept so ticks reuse its room.
    labeled: Vec<(Entity, Option<Entity>)>,
    label: String,
    /// The looks turn while it holds the cursor: from a click in the view until Escape, while the
    /// world has a look.
    grab: CursorGrab,
    /// The scenes, in name order, for Page Up and Page Down.
    scenes: Vec<String>,
    /// Where the mouse last pointed in the world, as queued for the diggers.
    aimed: Option<Vec2>,
    /// How long the last tick took, which the horde's HUD shows.
    ticked: Duration,
    /// Tiles a quarry looks at in a tick, kept for its memory.
    tiles: Vec<[i64; 2]>,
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
                Act::Place,
                Binding::Button(Source::Button(MouseButton::Right)),
            ),
            (
                Act::Time,
                Binding::Axis {
                    negative: Source::Key(Key::BracketLeft),
                    positive: Source::Key(Key::BracketRight),
                },
            ),
            (
                Act::Time,
                Binding::Axis {
                    negative: Source::Key(Key::Minus),
                    positive: Source::Key(Key::Equal),
                },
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
        ]);
        bound.expect("the game's bindings are each of one kind, of other sources");
        // What `gg actions` says each control does.
        let walk = "Walks every entity with a `Walk` component, in `walk.ron` and `cells.ron`: \
                    [x, y], right and up. Up walks forward along where it faces at `Walk.speed` \
                    units a second; right turns it right at `Walk.turn_speed` radians a second";
        actions.describe(Act::Walk, walk);
        let jump = "Jumps every `Walk` and `Hop` entity that stands, leaving the ground at its \
                    `jump_speed` in units a second; a press in the air does nothing. In \
                    `platforms.ron`, with `Walk` held down, drops through a one-way ledge. In \
                    `bullets.ron`, held, fires the ship's gun";
        actions.describe(Act::Jump, jump);
        let talk = "In `talk.ron`, talks to the townsfolk within reach, and shows a line whole or \
                    goes on to the next. `Jump` does the same there";
        actions.describe(Act::Talk, talk);
        let rewind = "In `rewind.ron`, held, plays the last 10 seconds back a tick at a time \
                      (`Rewind`)";
        actions.describe(Act::Rewind, rewind);
        let dig = "In `caves.ron`, held, digs out the tile where the mouse points, within the \
                   digger's reach. In `sand.ron`, held, paints the brush where the mouse points";
        actions.describe(Act::Dig, dig);
        let place = "In `caves.ron`, places a torch where the mouse points, in open air within the \
                     digger's reach. In `sand.ron`, takes the next brush";
        actions.describe(Act::Place, place);
        let time = "In `village.ron`, a press halves the time scale (negative) or doubles it \
                    (positive), from a quarter to 4, so the clock and villagers run slower or \
                    faster";
        actions.describe(Act::Time, time);
        let dash = "In `climb.ron`, dashes the climber's `PlatformerMotor` 3.5 units the way `Walk` \
                    holds, one of eight, or the way it faces; one dash between landings";
        actions.describe(Act::Dash, dash);
        let roll = "In `climb.ron`, rolls the climber along the ground the way it faces, \
                    invulnerable for the roll's first 0.2 seconds";
        actions.describe(Act::Roll, roll);
        let look = "In `listen.ron`, turns the camera while the cursor is grabbed, \
                    `Look.sensitivity` radians a unit: right turns right, lowering `Look.yaw`, and \
                    down looks down, lowering `Look.pitch`. The pitch stops at `Look.min_pitch` \
                    and `Look.max_pitch`, 89° either way";
        actions.describe_control(Control::Motion, look);
        let click = "In `listen.ron`, a press in the view, off its UI, grabs the cursor. In \
                     `ui.ron`, a press with the cursor on the HUD's button counts a click. In \
                     `menu.ron` and `widgets.ron`, a press chooses the button or widget under the \
                     cursor";
        let left = Control::Source(Source::Button(MouseButton::Left));
        actions.describe_control(left, click);
        let cursor =
            "In `menu.ron` and `widgets.ron`, the cursor over a button or widget focuses it";
        actions.describe_control(Control::Cursor, cursor);
        let escape = Control::Source(Source::Key(Key::Escape));
        let back = "Lets go of the grabbed cursor, so the mouse stops looking. In `menu.ron` it \
                    also presses back";
        actions.describe_control(escape, back);
        let next = "Changes to the next scene in name order, wrapping from the last to the first";
        actions.describe_control(Control::Source(Source::Key(Key::PageDown)), next);
        let before = "Changes to the previous scene in name order, wrapping from the first to the \
                      last";
        actions.describe_control(Control::Source(Source::Key(Key::PageUp)), before);
        Self {
            scripts: Scripts::new().expect("Luau starts"),
            mods: None,
            data: Data::default(),
            actions,
            commands: Vec::new(),
            assets: None,
            rang: Vec::new(),
            drawn: Vec::new(),
            tethered: Vec::new(),
            text: String::new(),
            labeled: Vec::new(),
            label: String::new(),
            grab: CursorGrab::default(),
            scenes: Vec::new(),
            aimed: None,
            ticked: Duration::ZERO,
            tiles: Vec::new(),
        }
    }
}

impl Showcase {
    /// Queues where the mouse points in the world, on the plane z 0, while the world has an entity
    /// of [`AIMED`]'s types. Each frame looks again, because the camera moves under a still mouse.
    fn aim(&mut self, cx: &Context) {
        let world = cx.world();
        let aimed = AIMED.iter().any(|&kind| {
            let found = world.entities(Some(kind));
            found.is_ok_and(|mut found| found.next().is_some())
        });
        if !aimed {
            self.aimed = None;
            return;
        }
        let ray = cx.input().cursor().and_then(|at| cx.ray(at));
        let Some(hit) = ray.and_then(|ray| ray.meets_plane(DVec3::ZERO, Vec3::Z)) else {
            return;
        };
        let at = hit.truncate().as_vec2();
        if self.aimed == Some(at) {
            return;
        }
        self.aimed = Some(at);
        match self.commands.last_mut() {
            Some(Command::Aim { at: queued }) => *queued = at,
            _ => self.commands.push(Command::Aim { at }),
        }
    }
}

impl Layer for Showcase {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        // Each script declares the component it is. Development builds reload a script as it's
        // saved, and load one added to the folder.
        self.scripts.load_folder(cx, "scripts")?;
        register(cx.world_mut())?;
        // Mods read the world and write only lines, as the factory's sink takes from its line.
        let grant = Grant::parse(["read", "write:Belt"]).expect("capabilities");
        self.mods = Some(Mods::load_with(cx, grant, &[FACTORY]));
        let [from, to] = WORLD_CELLS.map(|cell| Cell(IVec3::from_array(cell)));
        cx.make_cells(WORLD_FOLDER, from, to, world_cell);
        self.scenes = scenes(cx);
        // Only a scene with hitboxes, `hitboxes.ron`, has boxes to show.
        cx.set_hitboxes_shown(true);
        self.assets = Some(Assets::load(cx)?);
        Ok(())
    }

    /// Loads the start scene. Development builds watch it and apply its saves.
    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.load_start_scene()?;
        Ok(())
    }

    fn tick(&mut self, world: &mut World, tick: Tick) {
        let start = Instant::now();
        for command in self.commands.drain(..) {
            apply(world, &command);
        }
        // A tick played back is the past's: nothing else runs.
        if step_rewind(world) {
            return;
        }
        self.scripts.run(world);
        if let Some(mods) = &mut self.mods {
            mods.run(world);
            self.data = mods.data();
        }
        self.ring(world);
        Self::burst(world);
        for hud in world.query_mut::<&mut Hud>() {
            hud.ticks = hud.ticks.saturating_add(1);
        }
        for menu in world.query_mut::<&mut Menu>() {
            menu.ticks = menu.ticks.saturating_add(1);
        }
        Self::launch(world);
        systems::craft(world, tick, &self.data);
        systems::colony(world, tick, &mut self.tiles);
        step_animation(world);
        step_navigation(world);
        step_physics(world);
        // After physics, so followers go where their targets ended up.
        step_cameras(world);
        self.tether(world);
        self.shade(world);
        self.label(world);
        self.ticked = start.elapsed();
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    /// Grabs the cursor while the looks want it, plays the music while a jukebox is in the world,
    /// and draws the HUD while a HUD is in the world.
    fn update(&mut self, cx: &mut Context, _: Duration) {
        self.grab
            .set_allowed(cx.world().query::<&Look>().next().is_some());
        self.grab.update(cx);
        // Scenes with a navmesh volume show it, except under fog, which it would give away, and
        // by a clock, whose daylight it would cover.
        let fogged = cx.world().query::<&FogOfWar>().next().is_some();
        cx.set_navmesh_shown(!fogged && cx.world().clock().is_none());
        self.aim(cx);
        let Some(assets) = &self.assets else {
            return;
        };
        let (music, font) = (assets.music, assets.font);
        let jukebox = cx.world().query::<&Jukebox>().next().copied();
        cx.play_music(jukebox.map(|_| music), MUSIC_FADE);
        if let Some(Jukebox { volume }) = jukebox
            && volume.is_finite()
        {
            cx.set_volume(Bus::Music, volume, VOLUME_FADE);
        }
        if let Some(hud) = cx.world().query::<&Hud>().next().copied() {
            draw_hud(cx, hud, font, &mut self.text);
        }
        if let Some(rewind) = cx.world().query::<&Rewind>().next() {
            let shown = (rewind.rewinding, rewind.kept);
            draw_rewind(cx, shown, font, &mut self.text);
        }
        let scale = cx.world().time_scale();
        if let Some(clock) = cx.world().clock() {
            write_clock(clock, scale, &mut self.text);
            draw_clock(cx, font, &self.text);
        }
        if cx.world().query::<&SwarmSpawner2D>().next().is_some() {
            let world = cx.world();
            let foes = world.resource::<Horde2D>().map_or(0, Horde2D::swarmers);
            let horde = world
                .resource::<Horde2D>()
                .map_or(Duration::ZERO, Horde2D::time);
            let gems = world.query::<&Collector2D>().map(|c| c.collected).sum();
            let tick = self.ticked;
            let shown = HordeShown {
                foes,
                gems,
                horde,
                tick,
            };
            draw_horde(cx, &shown, font, &mut self.text);
        }
        let (ui, widgets_ui) = (assets.menu, assets.widgets);
        let menu = cx.world().query::<&Menu>().next().cloned();
        ui.set_input(cx, menu.is_some());
        if let Some(menu) = menu {
            drive_menu(cx, ui, &menu, &mut self.text);
        }
        // The widgets are read in place, and their record is written into the text that shows it.
        // So a frame copies none of the world's strings.
        let widgets = cx.world().query::<&Widgets>().next();
        let shown = widgets.map(|widgets| write_changed(widgets, &mut self.text));
        widgets_ui.set_input(cx, shown.is_some());
        if shown.is_some() {
            drive_widgets(cx, widgets_ui, &self.text);
        }
        // The script sets what the dialogue shows. Its choices' presses reach it as input.
        let talk = cx.world().query::<&Dialogue>().next().is_some();
        assets.dialogue.set_input(cx, talk);
        if talk {
            assets.dialogue.draw(cx);
        }
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // Queued as input for the next tick, whose scripts read it.
        self.actions.event_shared(cx, event, |_| {});
        let commands = &mut self.commands;
        let click = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        if *event == click
            && cx.world().query::<&Hud>().next().is_some()
            && cx
                .canvas([Align::Center; 2])
                .cursor()
                .is_some_and(on_button)
        {
            commands.push(Command::Click);
        }
        if let Some(assets) = &self.assets {
            // The menu is this run's own, like a lockstep peer's. A press reaches the world as a
            // command.
            let (menu, focus, press) = (assets.menu, assets.focus, assets.press);
            match menu.event(cx, event) {
                Some(UiEvent::Pressed(button)) => {
                    let button = button.to_string();
                    commands.push(Command::Press { button });
                    cx.play_sound(press, Place::Nowhere);
                }
                Some(UiEvent::Back) => {
                    let button = "back".to_owned();
                    commands.push(Command::Press { button });
                }
                Some(UiEvent::Focused(_)) => cx.play_sound(focus, Place::Nowhere),
                Some(UiEvent::Changed(..)) | None => {}
            }
            // Like the menu's, a change or a press of a widget reaches the world as a command.
            let change = match assets.widgets.event(cx, event) {
                Some(UiEvent::Changed(widget, value)) => Some((widget, said(&value))),
                Some(UiEvent::Pressed(widget)) => {
                    cx.play_sound(press, Place::Nowhere);
                    Some((widget, "pressed".to_owned()))
                }
                Some(UiEvent::Focused(_)) => {
                    cx.play_sound(focus, Place::Nowhere);
                    None
                }
                Some(UiEvent::Back) | None => None,
            };
            match assets.dialogue.event(cx, event) {
                Some(UiEvent::Pressed(_)) => cx.play_sound(press, Place::Nowhere),
                Some(UiEvent::Focused(_)) => cx.play_sound(focus, Place::Nowhere),
                Some(UiEvent::Changed(..) | UiEvent::Back) | None => {}
            }
            if let Some((widget, value)) = change {
                let widget = widget.to_string();
                commands.push(Command::Change { widget, value });
            }
        }
        // Each tick turns the looks once, by the motion since the tick before.
        if let Grab::Motion(by) = self.grab.event(cx, event) {
            match commands.last_mut() {
                Some(Command::Look { by: queued }) => *queued += by,
                _ => commands.push(Command::Look { by }),
            }
        }
        match *event {
            // What the front end chose: a scene of the gallery, or the backdrop.
            Event::OpenScene(path) => commands.push(Command::Scene {
                path: path.to_owned(),
            }),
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
                commands.push(Command::Scene { path });
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}
