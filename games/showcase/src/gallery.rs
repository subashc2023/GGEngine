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
                "Sponza in fog and height fog, and a walk through it.",
                &[("Walk", "Walk"), ("Jump", "Jump")],
            ),
            (
                "volumetrics",
                "Volumetric fog",
                "Moonlight and fire bowls lighting Sponza's fog.",
                &[],
            ),
            (
                "bistro",
                "Bistro",
                "A street corner lit by 96 lamps at dusk.",
                &[],
            ),
            (
                "diorama",
                "Diorama",
                "Pixel-art characters in a 3D village, with tilt-shift.",
                &[],
            ),
            (
                "lab",
                "Light and lens",
                "Shadows, reflections, antialiasing, focus, motion blur and grading.",
                &[],
            ),
            (
                "night",
                "Night",
                "Lamps, bloom, particles and colors brighter than white.",
                &[],
            ),
            (
                "atmosphere",
                "Atmosphere",
                "A full day in two minutes, with haze and auto exposure.",
                &[],
            ),
            (
                "bistro_grid",
                "Sixteen Bistros",
                "16 Bistro scenes with every lamp lit.",
                &[],
            ),
            (
                "cornell_box",
                "Cornell box",
                "Four Cornell boxes, as Blender's Cycles renders them.",
                &[],
            ),
            (
                "render_lab",
                "Render lab",
                "Twelve hard cases of lifelike light, from a courtyard to skin.",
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
                "Endless terrain with seas and ruins, and roofs that hide inside.",
                &[
                    ("Walk", "Travel"),
                    ("Dash", "Faster"),
                    ("Decrease", "Zoom out"),
                    ("Increase", "Zoom in"),
                ],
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
                &[("Decrease", "Slower"), ("Increase", "Faster")],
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
                "Slopes, lifts and ledges, in front of parallax layers.",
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
        ],
    ),
    (
        "PHYSICS AND PATHS",
        &[
            (
                "physics3d",
                "3D physics",
                "Tumbling bodies, joints, motors, a rope and fast balls.",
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
                "fox",
                "The fox",
                "Skeletal clips, blends and a state machine.",
                &[],
            ),
            (
                "models",
                "Models from code",
                "A knight, a cottage and an oak, each a page of Luau.",
                &[],
            ),
            (
                "bodies",
                "The cast",
                "Ten characters on ready bodies that share their animations.",
                &[],
            ),
            (
                "talk",
                "Conversation",
                "Dialogue and shops in a town square.",
                &[("Walk", "Walk"), ("Talk", "Talk")],
            ),
            (
                "tweens",
                "Tweens and flipbooks",
                "Every easing curve, and frame animations that loop or play once.",
                &[],
            ),
            (
                "prefabs",
                "Prefabs and hierarchy",
                "A lantern placed four times, and children moving with parents.",
                &[],
            ),
        ],
    ),
    (
        "DRAWING",
        &[
            (
                "styles",
                "Art through the eras",
                "Five art styles, from 1-bit pixels to realistic ground.",
                &[],
            ),
            (
                "iso",
                "Night island",
                "Isometric baked sprites lit by a moving lamp.",
                &[],
            ),
            (
                "sprites",
                "Sprites and shapes",
                "Sprites, discs and rings, and a shader of the game's own.",
                &[],
            ),
            (
                "text",
                "Text",
                "Fonts at any size and angle, and Arabic and Hebrew.",
                &[],
            ),
        ],
    ),
    (
        "INTERFACE AND SOUND",
        &[
            (
                "interface",
                "Interface",
                "A menu, widgets and a list in two themes, and a HUD drawn by code.",
                &[],
            ),
            (
                "sound",
                "Sound",
                "Chimes to turn toward, panned bells and a seamless music loop.",
                &[],
            ),
        ],
    ),
];

/// The scenes whose own screens, drawn by the showcase's UIs, say what they are.
const SCREENS: [&str; 1] = ["interface"];

/// What `cargo gg fetch` fetches, and the scenes that need it.
const FETCHED: [(&str, &[&str]); 2] = [
    ("models/sponza", &["sponza", "volumetrics"]),
    ("models/bistro", &["bistro", "bistro_grid"]),
];

/// The path of the scene whose file is `stem`.ron.
fn scene(stem: &str) -> String {
    format!("scenes/{stem}.ron")
}

/// What the caption card says of the scene at `path`, as `scenes/caves.ron`: its name, then the
/// sentence about it. `None` for a scene the gallery lacks, and for one whose own screens say what
/// it is.
pub(crate) fn card(path: &str) -> Option<(&'static str, &'static str)> {
    let stem = path.strip_prefix("scenes/")?.strip_suffix(".ron")?;
    let mut scenes = GROUPS.iter().flat_map(|(_, scenes)| scenes.iter());
    let &(_, name, about, _) = scenes.find(|(listed, ..)| *listed == stem)?;
    (!SCREENS.contains(&stem)).then_some((name, about))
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
        for level in &levels {
            for (action, _) in &level.controls {
                assert!(
                    controls.bindings.iter().any(|(name, _)| name == action),
                    "{action} of {}",
                    level.name
                );
            }
        }
    }
}
