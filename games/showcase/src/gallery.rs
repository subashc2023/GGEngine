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
                "Sponza atrium with fog, reflections and bloom.",
                &[],
            ),
            (
                "bistro",
                "Bistro",
                "A street corner lit by 96 lamps at sunset.",
                &[],
            ),
            (
                "walk",
                "A walk through Sponza",
                "Third-person walking, collision and crate pushing.",
                &[("Walk", "Walk"), ("Jump", "Jump")],
            ),
            (
                "diorama",
                "Diorama",
                "Pixel-art characters in a 3D village, with tilt-shift.",
                &[],
            ),
            (
                "atmosphere",
                "Atmosphere",
                "A full day cycle in two minutes, with distance haze.",
                &[],
            ),
            ("fog", "Height fog", "Low fog lit by the sky and sun.", &[]),
            (
                "bloom",
                "Bloom",
                "Neon, sparks and glowing objects at night.",
                &[],
            ),
            (
                "reflections",
                "Reflections",
                "Screen-space reflections on metal and stone.",
                &[],
            ),
            (
                "lights",
                "Lights and materials",
                "Metal and plastic materials under three light types.",
                &[],
            ),
            (
                "sky",
                "Lit by the sky",
                "The same materials lit only by an HDR sky.",
                &[],
            ),
            (
                "shadows",
                "Shadows",
                "Cascaded sun shadows, near to far.",
                &[],
            ),
            (
                "ambient_occlusion",
                "Ambient occlusion",
                "Ambient occlusion on shapes in a corner.",
                &[],
            ),
            (
                "exposure",
                "Exposure",
                "Auto exposure from noon to night.",
                &[],
            ),
            (
                "hdr",
                "High dynamic range",
                "Colors from 0.25× to 16× white.",
                &[],
            ),
            ("grading", "Color grading", "A warm golden-hour grade.", &[]),
            (
                "depth_of_field",
                "Depth of field",
                "Focus at 7 m, f/1.4.",
                &[],
            ),
            (
                "motion_blur",
                "Motion blur",
                "Spinning objects with a 180° shutter.",
                &[],
            ),
            (
                "lens",
                "Lens and film",
                "Vignette, chromatic aberration and grain.",
                &[],
            ),
            (
                "antialiasing",
                "Antialiasing",
                "Thin geometry with temporal anti-aliasing.",
                &[],
            ),
            (
                "particles",
                "Particles",
                "Fountain, fire, smoke, sparks and trails.",
                &[],
            ),
            (
                "bistro_grid",
                "Sixteen Bistros",
                "16 Bistro scenes with every lamp lit.",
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
                "Endless generated caves. Dig for ore.",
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
                "Endless generated terrain with seas, rivers and ruins.",
                &[("Walk", "Travel"), ("Dash", "Faster"), ("Time", "Zoom")],
            ),
            (
                "roofs",
                "Under the mountain",
                "Roofs that hide when you go inside.",
                &[("Walk", "Walk")],
            ),
            (
                "building",
                "Building",
                "Build walls, doors and floors. Rooms get roofs.",
                &[
                    ("Walk", "Walk"),
                    ("Talk", "Next tool"),
                    ("Dig", "Build"),
                    ("Place", "Take down"),
                ],
            ),
            (
                "fields",
                "Heat, water and fire",
                "Heat, water and fire spreading across tiles.",
                &[("Dig", "Take down, build"), ("Place", "Light a fire")],
            ),
            (
                "village",
                "Village",
                "Villagers follow daily schedules.",
                &[("Time", "Slower, faster")],
            ),
            (
                "colony",
                "Colony",
                "Colonists mine, eat and sleep by need.",
                &[],
            ),
            (
                "factory",
                "Factory",
                "Conveyor belts, machines and power.",
                &[],
            ),
            (
                "sand",
                "Falling sand",
                "Falling-sand simulation. Paint sand, water, fire and acid.",
                &[("Dig", "Paint"), ("Place", "Next brush")],
            ),
            (
                "fortress",
                "Fortress",
                "Lava, fire and a breaking dam.",
                &[],
            ),
            (
                "cells",
                "A streamed world",
                "World cells streaming around the player.",
                &[("Walk", "Walk"), ("Jump", "Jump")],
            ),
            (
                "world",
                "A thousand kilometers",
                "Two fliers crossing 1,000 km of world.",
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
                "Wall jumps, dashes and rolls against the clock.",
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
                "One hero against 30,000 enemies.",
                &[("Walk", "Walk")],
            ),
            (
                "bullets",
                "Bullet storm",
                "Bullet-hell rings, spirals and fans. Dodge and fire back.",
                &[("Walk", "Fly"), ("Jump", "Fire")],
            ),
            (
                "hitboxes",
                "Fighters",
                "Per-frame hitboxes for punches and kicks.",
                &[("Walk", "Walk"), ("Jump", "Punch"), ("Talk", "Kick")],
            ),
            (
                "platforms",
                "Platforms",
                "Slopes, lifts, a rotating bar and one-way ledges.",
                &[("Walk", "Run"), ("Jump", "Jump")],
            ),
            (
                "rewind",
                "Rewind",
                "Hold to rewind the last 10 seconds.",
                &[("Walk", "Walk"), ("Jump", "Jump"), ("Rewind", "Rewind")],
            ),
            (
                "artillery",
                "Artillery",
                "Mortars blasting destructible terrain.",
                &[],
            ),
            (
                "scout",
                "Fog of war",
                "Fog of war revealed by three scouts.",
                &[],
            ),
            (
                "swarm",
                "Swarm",
                "400 units following your flag around obstacles.",
                &[("Walk", "Move the flag")],
            ),
            (
                "parallax",
                "Parallax",
                "Mountains, clouds, hills and trees in parallax layers.",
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
                "Hinges, sliders, motors, ropes and continuous collision.",
                &[],
            ),
            (
                "physics",
                "Flat physics",
                "2D boxes and circles falling, rolling and stacking.",
                &[],
            ),
            (
                "navigation",
                "Through the maze",
                "Pathfinding agents avoiding each other in a maze.",
                &[],
            ),
            (
                "paths",
                "The chase",
                "Slimes chasing you around a dungeon.",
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
                "Skeletal fox animations, played alone and blended.",
                &[],
            ),
            (
                "states",
                "State machine",
                "An animation state machine blending by speed, with triggers.",
                &[],
            ),
            (
                "talk",
                "Conversation",
                "Dialogue and shops in a town square.",
                &[("Walk", "Walk"), ("Talk", "Talk")],
            ),
            (
                "models",
                "Models",
                "Flat, smooth, textured and unlit glTF models.",
                &[],
            ),
            (
                "tweens",
                "Tweens",
                "Scale, rotation, color and fade on every easing curve.",
                &[],
            ),
            (
                "flipbooks",
                "Flipbooks",
                "Frame animations that loop, ping-pong or play once.",
                &[],
            ),
            (
                "prefabs",
                "Prefabs",
                "One lantern prefab placed four times with overrides.",
                &[],
            ),
            (
                "hierarchy",
                "Hierarchy",
                "Child entities moving with their parents.",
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
                "Isometric baked sprites lit by a moving lamp.",
                &[],
            ),
            (
                "sprites",
                "Sprites",
                "Tints, sheets, tiling, flips and blend modes.",
                &[],
            ),
            (
                "shapes",
                "Shapes",
                "Crisp and soft-edged discs and rings.",
                &[],
            ),
            (
                "text",
                "Text",
                "Two fonts, sharp at any size and angle.",
                &[],
            ),
            (
                "languages",
                "Languages",
                "Arabic and Hebrew right to left, among Latin and icons.",
                &[],
            ),
            (
                "shader",
                "A shader of its own",
                "A custom plasma shader with hot reload.",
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
                "Menu buttons for keyboard, controller and mouse.",
                &[],
            ),
            (
                "widgets",
                "Widgets",
                "Sliders, switches, choices, text fields and scrolling lists.",
                &[],
            ),
            (
                "ui_themes",
                "Themes",
                "One page in two themes, each a single file.",
                &[],
            ),
            (
                "ui",
                "A heads-up display",
                "HUD labels anchored to the screen edges.",
                &[],
            ),
            (
                "listen",
                "Listen",
                "Spatial chimes in the dark. Turn to find them.",
                &[],
            ),
            (
                "sounds",
                "Sounds in place",
                "Panned bells and a passing hum.",
                &[],
            ),
            ("music", "Music", "A seamless music loop.", &[]),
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
