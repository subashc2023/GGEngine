//! The gallery the showcase's front end lists: each scene's name, a sentence about it, and the
//! actions that play it.

use gg_engine::Level;

/// A group's heading, then its scenes: file stem, name, what it shows, and its actions, each with
/// what it does there.
type Group = (&'static str, &'static [Scene]);
type Scene = (
    &'static str,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// The scenes, the most striking groups first. `welcome.ron`, the backdrop, isn't among them.
const GROUPS: [Group; 7] = [
    (
        "LIGHT AND LENS",
        &[
            (
                "sponza",
                "Sponza",
                "The atrium in low fog under its sun, with reflections, bloom and a light lens.",
                &[],
            ),
            (
                "bistro",
                "Bistro",
                "A street corner of 96 lamps under a low sun.",
                &[],
            ),
            (
                "walk",
                "A walk through Sponza",
                "A character collides with every stone, pushes crates, and is followed by a camera.",
                &[("Walk", "Walk"), ("Jump", "Jump")],
            ),
            (
                "diorama",
                "Diorama",
                "Pixel-art folk in a lit 3D village at sundown, seen through a tilt-shift lens.",
                &[],
            ),
            (
                "atmosphere",
                "Atmosphere",
                "A whole day in two minutes, with haze deepening on towers 12 kilometers off.",
                &[],
            ),
            (
                "fog",
                "Height fog",
                "Fog that settles low in Sponza, lit by its sky and sun.",
                &[],
            ),
            (
                "bloom",
                "Bloom",
                "Neon tubes, sparks and a glowing sphere at night.",
                &[],
            ),
            (
                "reflections",
                "Reflections",
                "Steel, stone and bronze reflect what's on the screen, blurrier as they roughen.",
                &[],
            ),
            (
                "lights",
                "Lights and materials",
                "Metals and plastics from smooth to rough under a sun, a lamp and a spotlight.",
                &[],
            ),
            (
                "sky",
                "Lit by the sky",
                "The same materials with no light but a photographed sky.",
                &[],
            ),
            (
                "shadows",
                "Shadows",
                "A sun's shadows, sharp from near to far.",
                &[],
            ),
            (
                "ambient_occlusion",
                "Ambient occlusion",
                "Shapes piled in a corner, shaded only where they keep the sky out.",
                &[],
            ),
            (
                "exposure",
                "Exposure",
                "The eye adapts from noon to two lamps at night, faster to light than to dark.",
                &[],
            ),
            (
                "hdr",
                "High dynamic range",
                "Colors from a quarter of white's brightness to 16 times it.",
                &[],
            ),
            (
                "grading",
                "Color grading",
                "A golden hour: warmer light, more contrast, teal in the shadows.",
                &[],
            ),
            (
                "depth_of_field",
                "Depth of field",
                "A focus seven meters off, as through a lens at f/1.4.",
                &[],
            ),
            (
                "motion_blur",
                "Motion blur",
                "A carousel, a spinning crate and a tumbling ring, through a 180° shutter.",
                &[],
            ),
            (
                "lens",
                "Lens and film",
                "Darkened corners, color fringes and grain.",
                &[],
            ),
            (
                "antialiasing",
                "Antialiasing",
                "Thin slats, rails and a pole, smoothed without ghosts.",
                &[],
            ),
            (
                "particles",
                "Particles",
                "A fountain, a fire over its smoke, bursts of sparks and a comet's trail.",
                &[],
            ),
            (
                "bistro_grid",
                "Sixteen Bistros",
                "The whole street four times each way, with all of its lamps.",
                &[],
            ),
        ],
    ),
    (
        "WORLDS",
        &[
            (
                "caves",
                "Caves",
                "An endless world of tiles from a seed. Dig for ore by the light of a lamp.",
                &[
                    ("Walk", "Walk"),
                    ("Jump", "Jump"),
                    ("Dig", "Dig"),
                    ("Place", "Torch"),
                ],
            ),
            (
                "terrain",
                "Terrain",
                "Seas, rivers, forests and ruins without an edge, made as you travel.",
                &[("Walk", "Travel"), ("Dash", "Faster"), ("Time", "Zoom")],
            ),
            (
                "roofs",
                "Under the mountain",
                "Roofs lift as you step inside, and close over you as you leave.",
                &[("Walk", "Walk")],
            ),
            (
                "building",
                "Building",
                "Walls, doors and floors go up a tile at a time; rooms built get roofs.",
                &[
                    ("Walk", "Walk"),
                    ("Talk", "Next tool"),
                    ("Dig", "Build"),
                    ("Place", "Take down"),
                ],
            ),
            (
                "fields",
                "Heat and smoke",
                "A stove warms a room; an open door or a wall taken down lets the warmth out.",
                &[("Dig", "Take down, build")],
            ),
            (
                "village",
                "Village",
                "Five villagers keep their schedules through a three-minute day.",
                &[("Time", "Slower, faster")],
            ),
            (
                "colony",
                "Colony",
                "Five colonists mine, eat and sleep by their own needs.",
                &[],
            ),
            (
                "factory",
                "Factory",
                "Ore rides belts through machines that slow as their power runs short.",
                &[],
            ),
            (
                "sand",
                "Falling sand",
                "Every grain falls, flows, burns or eats. Paint with sand, water, fire and acid.",
                &[("Dig", "Paint"), ("Place", "Next brush")],
            ),
            (
                "fortress",
                "Fortress",
                "Lava lights the grass, fire takes the wood, and then the dam breaks.",
                &[],
            ),
            (
                "cells",
                "A streamed world",
                "Cells of the world come and go around a walker.",
                &[("Walk", "Walk"), ("Jump", "Jump")],
            ),
            (
                "world",
                "A thousand kilometers",
                "Two fliers start a thousand kilometers apart and cross in 32 seconds.",
                &[],
            ),
        ],
    ),
    (
        "ACTION",
        &[
            (
                "climb",
                "The climb",
                "Wall jumps, dashes and rolls, against the clock.",
                &[
                    ("Walk", "Run"),
                    ("Jump", "Jump"),
                    ("Dash", "Dash"),
                    ("Roll", "Roll"),
                ],
            ),
            (
                "horde",
                "The horde",
                "One hero against thirty thousand foes.",
                &[("Walk", "Walk")],
            ),
            (
                "bullets",
                "Bullet storm",
                "Rings, spirals and aimed fans fill the arena. Fly between them and fire back.",
                &[("Walk", "Fly"), ("Jump", "Fire")],
            ),
            (
                "hitboxes",
                "Fighters",
                "Punches and kicks land by boxes drawn for each frame of the animation.",
                &[("Walk", "Walk"), ("Jump", "Punch"), ("Talk", "Kick")],
            ),
            (
                "platforms",
                "Platforms",
                "Slopes, lifts, a turning bar, and ledges that you jump up and drop down through.",
                &[("Walk", "Run"), ("Jump", "Jump")],
            ),
            (
                "rewind",
                "Rewind",
                "Hold to play the last ten seconds backwards.",
                &[("Walk", "Walk"), ("Jump", "Jump"), ("Rewind", "Rewind")],
            ),
            (
                "artillery",
                "Artillery",
                "Two mortars carve the hills away beneath the crates.",
                &[],
            ),
            (
                "scout",
                "Fog of war",
                "Three scouts uncover the map. Foes stay hidden until one is near.",
                &[],
            ),
            (
                "swarm",
                "Swarm",
                "Four hundred units follow your flag through doors and round pillars.",
                &[("Walk", "Move the flag")],
            ),
            (
                "parallax",
                "Parallax",
                "A run past mountains, clouds, hills and trees, each at its own distance.",
                &[("Walk", "Run"), ("Jump", "Jump")],
            ),
        ],
    ),
    (
        "PHYSICS AND PATHS",
        &[
            (
                "physics3d",
                "Tumbling",
                "Boxes, balls and capsules down a ramp.",
                &[],
            ),
            (
                "joints",
                "Joints",
                "Hinges, sliders, motors and a rope, and a plate too thin to fall through.",
                &[],
            ),
            (
                "physics",
                "Flat physics",
                "Boxes and circles that fall, roll and stack in two dimensions.",
                &[],
            ),
            (
                "navigation",
                "Through the maze",
                "A dozen agents find their way, and step around each other.",
                &[],
            ),
            (
                "paths",
                "The chase",
                "Slimes hunt you round a dungeon's walls.",
                &[("Walk", "Walk")],
            ),
        ],
    ),
    (
        "CHARACTERS AND MOTION",
        &[
            (
                "skeletal",
                "The fox",
                "A fox surveys, walks and runs, each alone and blended.",
                &[],
            ),
            (
                "states",
                "State machine",
                "The fox blends by its speed around a circle, with a trigger once a round.",
                &[],
            ),
            (
                "talk",
                "Conversation",
                "A town square whose folk have something to say, and something to sell.",
                &[("Walk", "Walk"), ("Talk", "Talk")],
            ),
            (
                "models",
                "Models",
                "Flat, smooth, textured and unlit, from glTF files.",
                &[],
            ),
            (
                "tweens",
                "Tweens",
                "Size, turn, color and fade along every curve.",
                &[],
            ),
            (
                "flipbooks",
                "Flipbooks",
                "Drawn frames that loop, bounce and play once.",
                &[],
            ),
            (
                "prefabs",
                "Prefabs",
                "One lantern placed four times, each with a difference.",
                &[],
            ),
            (
                "hierarchy",
                "Hierarchy",
                "Children carried along by their parents.",
                &[],
            ),
        ],
    ),
    (
        "DRAWING",
        &[
            (
                "iso",
                "Night plaza",
                "An isometric square whose baked sprites take the light of a circling lamp.",
                &[],
            ),
            (
                "sprites",
                "Sprites",
                "Tints, sheets, tiling, flips and blends.",
                &[],
            ),
            ("shapes", "Shapes", "Discs and rings, crisp and faded.", &[]),
            (
                "text",
                "Text",
                "Two typefaces, sharp at any size and angle.",
                &[],
            ),
            (
                "shader",
                "A shader of its own",
                "Plasma from the game's own shader, which reloads as it's saved.",
                &[],
            ),
        ],
    ),
    (
        "INTERFACE AND SOUND",
        &[
            (
                "menu",
                "A menu",
                "Buttons from a file, driven by keys, a pad or the mouse.",
                &[],
            ),
            (
                "widgets",
                "Widgets",
                "A slider, a switch, two lists of choices, a text field and a scrolling list.",
                &[],
            ),
            (
                "ui_themes",
                "Themes",
                "One page in two looks. A theme is one file of colors, type, motion and sounds.",
                &[],
            ),
            (
                "ui",
                "A heads-up display",
                "Labels that keep to the edges as the window changes shape.",
                &[],
            ),
            (
                "listen",
                "Listen",
                "Chimes around you in the dark. Turn to hear where they are.",
                &[],
            ),
            (
                "sounds",
                "Sounds in place",
                "Bells to the left, middle and right, and a hum sweeping past.",
                &[],
            ),
            ("music", "Music", "A loop without a seam.", &[]),
        ],
    ),
];

/// The scenes whose own screens, drawn by the showcase's UIs, say what they are.
const SCREENS: [&str; 4] = ["menu", "widgets", "ui_themes", "ui"];

/// What `cargo gg fetch` fetches, and the scenes that need it.
const FETCHED: [(&str, &[&str]); 2] = [
    ("models/sponza", &["sponza", "walk", "fog"]),
    ("models/bistro", &["bistro", "bistro_grid"]),
];

/// The path of the scene whose file is `stem`.ron.
fn scene(stem: &str) -> String {
    format!("scenes/{stem}.ron")
}

/// The gallery's scenes. The menus leave out those whose models aren't fetched.
pub(crate) fn levels() -> Vec<Level> {
    let levels = GROUPS.iter().flat_map(|(group, scenes)| {
        scenes.iter().map(|(stem, name, about, controls)| Level {
            scene: scene(stem),
            name: (*name).to_owned(),
            group: (*group).to_owned(),
            about: (*about).to_owned(),
            controls: (controls.iter())
                .map(|(action, does)| ((*action).to_owned(), (*does).to_owned()))
                .collect(),
            quiet: SCREENS.contains(stem),
            needs: (FETCHED.iter())
                .filter(|(_, scenes)| scenes.contains(stem))
                .map(|(folder, _)| (*folder).to_owned())
                .collect(),
            ..Level::default()
        })
    });
    levels.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The gallery lists every scene but the backdrop, once each, and names only actions the game
    /// has. So a scene added to the folder isn't forgotten here.
    #[test]
    fn the_gallery_lists_every_scene_once() {
        let levels = levels();
        let listed: BTreeSet<String> = levels.iter().map(|level| level.scene.clone()).collect();
        assert_eq!(listed.len(), levels.len(), "each once");
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/scenes");
        let files = std::fs::read_dir(folder).expect("the scenes folder");
        let names = files.map(|file| file.expect("a file").file_name());
        let there: BTreeSet<String> = names
            .filter_map(|name| name.to_str()?.strip_suffix(".ron").map(scene))
            .filter(|path| path != crate::START)
            .collect();
        assert_eq!(listed, there);
        let controls = gg_engine::Layer::actions(&crate::Showcase::new());
        let known = format!("{controls:?}");
        for level in &levels {
            assert!(level.about.ends_with('.'), "{}", level.scene);
            for (action, _) in &level.controls {
                assert!(
                    known.contains(action.as_str()),
                    "{action} of {}",
                    level.name
                );
            }
        }
    }
}
