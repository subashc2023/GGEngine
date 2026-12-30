use std::collections::HashSet;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gg_api::{Fetch, Project};
use gg_engine::Transform;
use gg_engine::math::{DVec3, Quat, Vec3};
use gg_engine::reflect::Value;
use gg_engine::{Entity, Flipbook, ParticleEmitter, SheetClip, UiValue};

use super::*;
use crate::components::{Burster, Chime, Plasma, StateLabel, Themes};
use crate::systems::RING;

mod cornell;
mod render_lab;

/// The game's project's directory.
fn dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The game's project's manifest is canonical, and it starts the game in its welcome.
/// Canonical means it writes back to its own bytes.
#[test]
fn the_project_is_canonical_and_starts_in_its_welcome() {
    let text = fs::read_to_string(dir().join(Project::FILE)).expect("the manifest");
    let project = Project::parse(&text).expect("the project reads");
    assert_eq!(project.text(), text);
    let start = dir().join("scenes").join("welcome.ron");
    assert_eq!(project.start_path(dir()), start);
}

/// Each texture, model, font and prefab under the game's asset root has its ID file beside it.
///
/// Each ID file is committed with its asset and holds an ID of its own. No ID file is left without
/// its asset. So every checkout gives each asset the ID the repository holds, and scenes name the
/// asset by that ID.
#[test]
fn every_asset_has_its_id_file_beside_it() {
    let project = Project::read(dir()).expect("the project reads");
    let found = gg_api::asset::scan(&project.assets_dir(dir()));
    assert!(
        found.assets.len() >= 20,
        "7 textures, a sky's and the Fox's among them, 10 models, a font, 7 prefabs and a UI"
    );
    found.assert_committed();
}

/// The scene files, each in the scenes folder, by name.
fn scenes() -> Vec<PathBuf> {
    let listed = fs::read_dir(dir().join("scenes")).expect("the scenes folder");
    let mut scenes: Vec<PathBuf> = (listed.map(|entry| entry.expect("an entry").path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "ron"))
        .collect();
    scenes.sort();
    scenes
}

/// Takes the building scene's work in hand away, for a test to start from an empty site and idle colonists.
fn clear_site(world: &mut World) {
    let plans: Vec<_> = (world.entities(Some("Blueprint")).expect("a type")).collect();
    for plan in plans {
        world.despawn(plan).expect("a blueprint");
    }
}

/// A context of the game's root with its scripts and its own mod loaded, and the layer.
/// The scripts load the way the game's layer loads them, and that declares their components. The
/// context is the game's, so its own mod loads, and its mods folder isn't there, so no player's
/// mod does.
fn loaded() -> (Context, Game) {
    let mods = dir().join("target/no mods");
    let mut cx = Context::seeded(1).root(dir()).mods("Showcase", mods);
    let mut showcase = Showcase::new();
    showcase.load(&mut cx).expect("loaded");
    (cx, Game::new(showcase))
}

/// The layer and its ticks. A test runs a tick on any world ([`tick`](Self::tick)), or on a
/// context's world as a run's tick does, through [`Context::tick_with`] and `ticks`.
struct Game {
    layer: Showcase,
    play: Arc<Mutex<Play>>,
    ticks: Ticks,
}

impl Game {
    /// Takes the loaded `layer`'s ticks.
    fn new(mut layer: Showcase) -> Self {
        let play = Arc::new(Mutex::new(layer.play.take().expect("loaded")));
        let ticks = Ticks::new(Shared(Arc::clone(&play)));
        Self { layer, play, ticks }
    }

    /// Runs tick `tick` on `world`, taking in what the layer queued since the last.
    fn tick(&mut self, world: &mut World, tick: Tick) {
        run(&self.play, world, tick);
    }
}

impl Deref for Game {
    type Target = Showcase;

    fn deref(&self) -> &Showcase {
        &self.layer
    }
}

impl DerefMut for Game {
    fn deref_mut(&mut self) -> &mut Showcase {
        &mut self.layer
    }
}

/// The game's ticks as a context runs them, the same as the test's own.
struct Shared(Arc<Mutex<Play>>);

impl Ticker for Shared {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        run(&self.0, world, tick);
    }
}

/// Runs tick `tick` of `play` on `world`, taking in what the layer queued since the last.
fn run(play: &Mutex<Play>, world: &mut World, tick: Tick) {
    let mut play = play.lock().expect("no tick panicked holding it");
    play.commands.receive();
    play.commands.share(1.0);
    play.tick(world, tick);
}

/// What `queue` holds for the next tick, left there.
fn queued(queue: &Queue<Command>) -> Vec<Command> {
    let queued = taken(queue);
    for command in &queued {
        queue.push(command.clone());
    }
    queued
}

#[test]
fn short_taps_keep_their_direction_for_time_and_zoom() {
    let (mut cx, mut showcase) = loaded();
    let world = cx.world_mut();
    let map = world.spawn((Transform::IDENTITY,));
    world.add_default(map, "Timekeeper").unwrap();
    world.add_default(map, "Survey").unwrap();
    for (number, key, expected) in [
        (0, Key::BracketRight, 2.0),
        (1, Key::Minus, 1.0),
        (2, Key::Equal, 2.0),
        (3, Key::BracketLeft, 1.0),
    ] {
        for pressed in [true, false] {
            let event = Event::Key {
                key,
                pressed,
                repeat: false,
            };
            let _ = showcase.event(&mut cx, &event);
        }
        cx.tick_with(&mut showcase.ticks, Tick { number });
        assert_eq!(cx.world().time_scale(), expected);
        assert_eq!(cx.world().get::<Transform>(map).unwrap().scale.x, expected);
    }
}

/// Takes what `queue` holds for the next tick.
fn taken(queue: &Queue<Command>) -> Vec<Command> {
    let mut taken = queue.queued();
    taken.receive();
    taken.share(1.0);
    taken.drain().collect()
}

/// The names scenes use for the fetch list's files that aren't there yet.
/// A file isn't there before `cargo gg fetch` has fetched it. Its names are its path and the ID
/// the list gives it.
fn unfetched() -> Vec<String> {
    let fetch = Fetch::read(dir()).expect("the fetch list reads");
    let missing = fetch.files().filter(|file| !file.at(dir()).is_file());
    let names = missing.flat_map(|file| [Some(file.path), file.id.map(|id| id.to_string())]);
    names.flatten().collect()
}

/// What the fetch list fetches stays out of the repository.
/// The project's .gitignore leaves out each folder the list fetches into.
#[test]
fn fetched_files_stay_out_of_the_repository() {
    let fetch = Fetch::read(dir()).expect("the fetch list reads");
    let ignore = fs::read_to_string(dir().join(".gitignore")).expect("the .gitignore");
    for source in &fetch.0 {
        let line = format!("/{}/", source.into);
        assert!(
            ignore.lines().any(|ignored| ignored == line),
            "{line} isn't in .gitignore"
        );
    }
}

/// Every scene loads, holds a camera the view sees through, and saves to its own bytes.
///
/// A scene loads with the textures, models and font it names by their IDs or paths. So a type of
/// the game's or the engine's, or a script's component, that changes under a scene fails here. The
/// exception is a scene naming a file the fetch list fetches, before the file is fetched.
#[test]
fn every_scene_loads_and_saves_as_it_is() {
    let unfetched = unfetched();
    // One context serves every scene, and each scene loads into an empty world. A scene finds what
    // it names, by ID or path, whether or not an earlier scene loaded it. The prefabs' own tests
    // load theirs afresh.
    let (mut cx, _showcase) = loaded();
    let mut checked = 0;
    for path in scenes() {
        let text = fs::read_to_string(&path).expect("the scene");
        if let Some(name) = (unfetched.iter()).find(|name| text.contains(&format!("\"{name}\""))) {
            println!(
                "{} isn't loaded: it names {name}, which `cargo gg fetch` fetches",
                path.display()
            );
            continue;
        }
        cx.world_mut().clear();
        let roots = cx.load_scene_file(&path);
        let roots = roots.unwrap_or_else(|error| panic!("{}: {error:#}", path.display()));
        let primary = cx.world().query::<&gg_engine::Camera>();
        assert_eq!(
            primary.filter(|camera| camera.primary).count(),
            1,
            "{path:?}"
        );
        let saved = cx.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{}", path.display());
        assert_cells(cx.world(), &path);
        checked += 1;
    }
    assert!(checked > 0, "no showcase scenes checked");
}

/// Each sprite of a baked sheet in `world`, loaded from `path`, shows one cell of it or a part of one.
///
/// A flipbook without a [`SheetClip`] cuts the sheet into the cells it has. So a sheet laid out on
/// another grid fails here until the scenes that number its cells follow. `gg art status --check` finds
/// art that changed places in the same grid.
fn assert_cells(world: &World, path: &Path) {
    for (entity, sprite) in world.query::<(Entity, &Sprite)>() {
        let described = (sprite.texture).and_then(|texture| world.assets().sheet(texture));
        let Some(described) = described else {
            continue;
        };
        let grid = described.cells.grid();
        let named = world.get::<SheetClip>(entity).is_some();
        let about = format!("{}: {:?}", path.display(), world.name(entity));
        if let Some(book) = world.get::<Flipbook>(entity)
            && !named
        {
            assert_eq!([book.columns, book.rows], grid, "{about} cuts another grid");
        }
        let [one, other] = sprite.rect;
        for (from, to, cells) in [(one.x, other.x, grid[0]), (one.y, other.y, grid[1])] {
            // In cells, from the sheet's left or top. A rect's ends are rounded.
            let [first, last] = [from.min(to), from.max(to)].map(|end| end * cells as f32);
            let whole = first < 0.001 && last > cells as f32 - 0.001;
            assert!(
                whole || (first + 0.001).floor() >= (last - 0.001).floor(),
                "{about} shows its sheet from cell {first} to {last}, across a border"
            );
        }
    }
}

/// The world of cells' scene names the folder its cells are in, and each cell loads and saves.
///
/// Each file in the folder is a cell's file, on the 8 by 8 grid of cells from the origin along x
/// and z. Each cell loads beside the others, as cells come in, and saves to its own bytes.
#[test]
fn every_cell_of_the_world_loads_and_saves_as_it_is() {
    let world = fs::read_to_string(dir().join("scenes/cells.ron")).expect("the world");
    assert!(world.contains("folder: \"scenes/cells\""), "{world}");
    let listed = fs::read_dir(dir().join("scenes/cells")).expect("the cells' folder");
    let mut names: Vec<String> = (listed.map(|entry| entry.expect("an entry").file_name()))
        .map(|name| name.into_string().expect("a name"))
        .collect();
    names.sort();
    let mut grid: Vec<String> = (0..8)
        .flat_map(|x| (0..8).map(move |z| format!("{x}_0_{z}.ron")))
        .collect();
    grid.sort();
    assert_eq!(names, grid);
    let (mut cx, _showcase) = loaded();
    for name in names {
        let path = dir().join("scenes/cells").join(&name);
        let text = fs::read_to_string(&path).expect("the cell");
        let roots = cx.load_scene_file(&path);
        let roots = roots.unwrap_or_else(|error| panic!("{name}: {error:#}"));
        let saved = cx.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{name}");
    }
}

/// The cells the game makes for the world's scene load and save as they are.
///
/// The world's scene names the folder of its cells, and that folder holds no file. The game makes
/// each cell as a scene file would hold it. Each cell loads, with what it names, and saves to its
/// own bytes. Each entity's ID is its own, at the world's corners and between them.
#[test]
fn the_world_s_made_cells_load_and_save_as_they_are() {
    let world = fs::read_to_string(dir().join("scenes/world.ron")).expect("the world");
    assert!(
        world.contains(&format!("folder: \"{WORLD_FOLDER}\"")),
        "{world}"
    );
    assert!(!dir().join(WORLD_FOLDER).exists(), "made, not filed");
    let (mut cx, _showcase) = loaded();
    // Which names what they name, as a server's session loads nothing as it plays.
    cx.load_scene_file(dir().join("scenes/world.ron"))
        .expect("loaded");
    let mut ids = HashSet::new();
    for [x, z] in [[0, 0], [1, 0], [0, 1], [488, 311], [976, 976]] {
        let text = world_cell(Cell(IVec3::new(x, 0, z)));
        let roots = cx.world_mut().load_scene(&text);
        let roots = roots.unwrap_or_else(|error| panic!("{x}_0_{z}: {error:#}"));
        assert_eq!(roots.len(), 5, "{text}");
        ids.extend(
            roots
                .iter()
                .map(|&root| cx.world().id(root).expect("alive")),
        );
        let saved = cx.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{x}_0_{z}");
    }
    assert_eq!(ids.len(), 25, "each its own");
}

/// The crossing's recording replays without a GPU to the hashes it recorded.
///
/// The recording, `tests/references/crossing.recording`, is of a run of the world. Its fliers
/// cross 1,000 km of cells that the game makes as they come near. It replays in a debug build as
/// in a release one, and on every platform.
///
/// - `GG_UPDATE_REFERENCES=1` writes its hashes again, after a change meant to change the
///   simulation or what the hash reads.
/// - A change to how the game makes its cells needs a new recording. So does a change to a
///   command's type that the recording's lines no longer read as.
///
/// A new recording is a run under `cargo gg run
/// --release -- --headless --real-time --record tests/references/crossing.recording`. It goes from
/// the welcome to the world by Page Down, through `cargo gg input`. It quits through `cargo gg
/// quit` some 2,160 ticks after the world's cells came in, with both fliers across. Then the lines
/// that open the scenes on its way, and bring their cells in, are taken out of its text, and its
/// hashes written again. So a change to another scene doesn't touch it.
#[test]
fn the_crossing_replays_to_its_hashes() {
    let path = dir().join("tests/references/crossing.recording");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("can't read {}: {error}", path.display()));
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        let rewritten = gg_engine::recording::Replay::rewrite(app(), &text);
        fs::write(&path, rewritten.unwrap_or_else(|error| panic!("{error:#}"))).expect("written");
        println!("wrote {}", path.display());
        return;
    }
    assert!(text.ends_with("\nend\n"), "the recording has its end");
    let mut replay = gg_engine::recording::Replay::new(app(), &text);
    let replay = replay.as_mut().unwrap_or_else(|error| panic!("{error:#}"));
    let mut ticks = 0;
    // Each flier's cells at the ends of its way. The east flier starts near the origin and ends
    // 975 cells east, inside the world's last cell but one. The west flier goes the other way
    // round, 976 cells south of it.
    let near = |world: &World, x: i32, z: i32| {
        let mut cells = world.cells_in();
        cells.any(|cell| (cell.0.x - x).abs() <= 2 && (cell.0.z - z).abs() <= 2)
    };
    let ends = |world: &World| {
        let [started, ended] =
            [[0, 976], [976, 0]].map(|[east, west]| near(world, east, 0) && near(world, west, 976));
        (started, ended)
    };
    let (mut started, mut ended) = (false, false);
    while let Some(tick) = replay.step().unwrap_or_else(|error| panic!("{error:#}")) {
        ticks = tick.number + 1;
        let (start, end) = ends(replay.world());
        started |= start;
        ended |= started && end;
    }
    let hashes = text
        .lines()
        .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()));
    assert_eq!(ticks, hashes.count() as u64);
    assert!(
        started && ended,
        "the fliers crossed the world, each its way"
    );
}

/// Each prefab under the game's asset root loads and saves to its own bytes.
/// A prefab loads as the scene of one subtree that it is.
#[test]
fn every_prefab_loads_and_saves_as_it_is() {
    let buildings = ["bed", "furnace", "storehouse"];
    let turned = buildings.map(|stem| [1, 2, 3].map(|turn| format!("{stem}_{turn}")));
    let names = [
        "lantern",
        "bullet_blast",
        "bullet_spark",
        "lamppost",
        "gem",
        "coin",
        "foe_bat",
        "foe_ghost",
        "foe_skeleton",
        "foe_slime",
        "flame",
        "stone_pile",
        "wood_pile",
        "building_site",
        "cornell_box",
        "cornell_box_lights",
        "cornell_box_metal",
        "cornell_box_plastic",
        "cornell_box_textured",
        "cornell_box_smooth",
        "cornell_box_glass",
        "cornell_box_rough_glass",
        "cornell_box_thin_glass",
        "cornell_box_coat",
        "cornell_box_sized_lights",
        "cornell_box_coat_lights",
        "cornell_box_cloth",
    ]
    .map(str::to_owned);
    let names = names.into_iter().chain(buildings.map(str::to_owned));
    for name in names.chain(turned.into_iter().flatten()) {
        let name = name.as_str();
        let path = dir().join("prefabs").join(format!("{name}.prefab"));
        let text = fs::read_to_string(&path).expect("the prefab");
        let (mut cx, _showcase) = loaded();
        cx.add_prefab(name, &path).expect("added");
        let roots = cx.world_mut().load_scene(&text);
        let roots = roots.unwrap_or_else(|error| panic!("{}: {error:#}", path.display()));
        assert_eq!(roots.len(), 1, "{}", path.display());
        let saved = cx.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{}", path.display());
    }
}

/// The prefabs scene's lanterns are the prefab's, and each has the changes it makes itself.
///
/// The lamppost's two lanterns are among them, and its right one's flame is blue. The lantern that
/// changes nothing has a caption of the prefab's.
#[test]
fn the_prefabs_scene_links_its_lanterns() {
    use gg_engine::{Name, PrefabRoot, Sprite, Text};

    let (mut cx, _showcase) = loaded();
    let path = dir().join("scenes").join("prefabs.ron");
    cx.load_scene_file(&path).expect("loaded");
    let world = cx.world();
    let lanterns = world.query::<(gg_engine::Entity, &Name)>();
    let lanterns = lanterns.filter(|(_, name)| name.0 == "Lantern");
    let lanterns: Vec<gg_engine::Entity> = lanterns.map(|(entity, _)| entity).collect();
    assert_eq!(lanterns.len(), 6, "four in the scene, two in the lamppost");
    for &lantern in &lanterns {
        assert!(world.get::<PrefabRoot>(lantern).is_some());
    }
    let named = |name: &str| {
        let found = world.query::<(gg_engine::Entity, &Name)>();
        let found = found
            .filter(|(_, named)| named.0 == name)
            .map(|(entity, _)| entity);
        found.collect::<Vec<_>>()
    };
    let colors: Vec<[f32; 4]> = (named("Flame").into_iter())
        .map(|flame| {
            world
                .get::<Sprite>(flame)
                .expect("a sprite")
                .color
                .to_array()
        })
        .collect();
    let orange = [1.0, 0.62, 0.18, 1.0];
    assert_eq!(colors.iter().filter(|&&color| color == orange).count(), 4);
    assert!(colors.contains(&[0.3, 1.0, 0.45, 1.0]), "the green flame");
    assert!(
        colors.contains(&[0.3, 0.6, 1.0, 1.0]),
        "the lamppost's blue flame"
    );
    let captions: Vec<String> = (named("Caption").into_iter())
        .map(|caption| world.get::<Text>(caption).expect("a text").text.clone())
        .collect();
    assert_eq!(captions.iter().filter(|text| *text == "Lantern").count(), 1);
    assert!(captions.contains(&"Nested".to_owned()), "{captions:?}");
}

/// Spin turns its entity, and Bob moves its entity up and back.
///
/// - Spin turns about the axis it's given, made a unit, or about Z without one. At 90° a second, it
///   makes a quarter turn in a second.
/// - Bob is at its top a quarter of its period in, and where it started once the period's done. It
///   keeps the time it has run.
#[test]
fn the_scripts_turn_and_bob_what_theyre_on() {
    let (mut cx, mut showcase) = loaded();
    let quarter = std::f32::consts::FRAC_PI_2;
    let world = cx.world_mut();
    let mut with = |component: &str, fields: &[(&str, Value)]| {
        let entity = world.spawn(Transform::IDENTITY);
        world
            .add_default(entity, component)
            .expect("its script loaded");
        for (field, value) in fields {
            let set = world.set_field(entity, component, field, value);
            set.unwrap_or_else(|error| panic!("{error:#}"));
        }
        entity
    };
    let spun = with("Spin", &[("speed", Value::F64(quarter.into()))]);
    let tilted = with(
        "Spin",
        &[
            ("axis", Value::Vec3(Vec3::new(0.0, 2.0, 0.0))),
            ("speed", Value::F64(quarter.into())),
        ],
    );
    let bobbed = with("Bob", &[("height", Value::F64(0.5))]);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |world: &mut World, count: usize| {
        for tick in ticks.by_ref().take(count) {
            showcase.tick(world, tick);
        }
    };
    let transform = |world: &World, entity| *world.get::<Transform>(entity).expect("placed");
    run(cx.world_mut(), 32);
    assert!((transform(cx.world(), bobbed).translation.y - 0.5).abs() < 1e-4);
    run(cx.world_mut(), 32);
    for (entity, turn) in [
        (spun, Quat::from_rotation_z(quarter)),
        (tilted, Quat::from_rotation_y(quarter)),
    ] {
        let turned = transform(cx.world(), entity).rotation;
        assert!(turned.angle_between(turn) < 1e-3, "{turned:?}");
    }
    run(cx.world_mut(), 64);
    assert!(transform(cx.world(), bobbed).translation.y.abs() < 1e-4);
    let time = cx
        .world()
        .get_field(bobbed, "Bob", "time")
        .expect("its time");
    assert_eq!(time, Value::F64(2.0));
}

/// Drift sways what it's on round its home, facing its look.
///
/// - It's never farther from home than its sway along any axis, and moves a little each tick.
/// - A period ends at home, where the next begins, so it never jumps.
#[test]
fn a_drift_sways_round_its_home_and_faces_its_look() {
    let (mut cx, mut showcase) = loaded();
    let (home, look) = (Vec3::new(1.0, 2.0, 8.0), Vec3::new(-3.0, 4.0, 0.0));
    let sway = Vec3::new(1.0, 0.25, 0.5);
    let world = cx.world_mut();
    let entity = world.spawn(Transform::from_translation(home.as_dvec3()));
    world
        .add_default(entity, "Drift")
        .expect("its script loaded");
    for (field, value) in [
        ("home", Value::Vec3(home)),
        ("look", Value::Vec3(look)),
        ("period", Value::F64(4.0)),
        ("sway", Value::Vec3(sway)),
    ] {
        let set = world.set_field(entity, "Drift", field, &value);
        set.unwrap_or_else(|error| panic!("{error:#}"));
    }
    let mut before = home;
    let mut farthest = Vec3::ZERO;
    // Two periods and a tick, at 64 ticks a second.
    for number in 0..=512 {
        showcase.tick(world, Tick { number });
        let at = *world.get::<Transform>(entity).expect("placed");
        let place = at.translation.as_vec3();
        assert!(place.distance(before) < 0.1, "tick {number}: {place}");
        assert!(
            (place - home).abs().cmple(sway + 1e-4).all(),
            "tick {number}: {place}"
        );
        let ahead = at.rotation * Vec3::NEG_Z;
        let way = (look - place).normalize();
        assert!(ahead.distance(way) < 1e-3, "tick {number}: {ahead}");
        if number == 255 || number == 511 {
            assert!(place.distance(home) < 1e-3, "tick {number}: {place}");
        }
        farthest = farthest.max((place - home).abs());
        before = place;
    }
    assert!(farthest.cmpgt(sway * 0.99).all(), "{farthest}");
}

/// Pulse pops what it's on to its size once its seconds have passed.
/// A tween then eases it back to its rest. It springs past its rest as it settles, and is there at
/// the tween's end.
#[test]
fn a_pulse_pops_and_a_tween_eases_it_back() {
    let (mut cx, mut showcase) = loaded();
    let world = cx.world_mut();
    let popped = world.spawn(Transform::IDENTITY);
    world
        .add_default(popped, "Pulse")
        .expect("its script loaded");
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, world: &mut World| {
        let tick = ticks.next().expect("ticks without end");
        showcase.tick(world, tick);
        world.get::<Transform>(popped).expect("placed").scale
    };
    // A second and a half, 96 ticks, before it pops.
    for _ in 0..95 {
        assert_eq!(run(&mut showcase, cx.world_mut()), Vec3::ONE);
    }
    let popped_to = run(&mut showcase, cx.world_mut());
    assert!(popped_to.x > 1.0 && popped_to.x < 1.5, "{popped_to}");
    let settling: Vec<Vec3> = (0..52)
        .map(|_| run(&mut showcase, cx.world_mut()))
        .collect();
    let least = settling
        .iter()
        .map(|scale| scale.x)
        .fold(f32::INFINITY, f32::min);
    assert!(least < 1.0, "springs past its rest: {least}");
    assert_eq!(settling.last(), Some(&Vec3::ONE));
}

/// Walk walks and jumps its character by the actions, the way its view looks, and its view's orbit
/// keeps the camera behind the way the mouse turns it.
///
/// - Walk moves the character the way the keys say: forward and right of where its view looks, by
///   the view's `Look`'s yaw. It turns to face the way it walks.
/// - Walk jumps once when the jump key is pressed, if the character stands.
/// - The orbit keeps its camera behind and above where it looks, and the mouse's motion turns it
///   round the character. The camera comes nearer where a wall comes between them.
#[test]
fn the_walker_walks_the_way_its_view_looks_and_the_view_orbits() {
    use gg_engine::{
        BodyType, BoxCollider3D, CameraFollow, CapsuleCollider3D, CharacterController3D, LookTurns,
        Name, RigidBody3D,
    };
    use std::f32::consts::FRAC_PI_2;

    let (mut cx, mut showcase) = loaded();
    let world = cx.world_mut();
    let fixed = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let floor = Transform::from_xyz(0.0, -0.5, 0.0).with_scale(Vec3::new(40.0, 1.0, 40.0));
    world.spawn((floor, fixed, BoxCollider3D::default()));
    let moved = (
        Transform::from_xyz(0.0, 1.02, 0.0),
        CharacterController3D::default(),
        CapsuleCollider3D::default(),
    );
    let walker = world.spawn(moved);
    world
        .add_default(walker, "Walk")
        .expect("its script loaded");
    let view = Value::String("Eye".to_owned());
    world
        .set_field(walker, "Walk", "view", &view)
        .expect("a field");
    // 5 behind and 2 above a point 0.75 over the walker's origin, as the scenes have it.
    let follow = CameraFollow {
        aim: Vec3::new(0.0, 0.75, 0.0),
        lag: 0.0,
        pull_in: 0.25,
        ..CameraFollow::of(walker)
    };
    let look = Look {
        pitch: -0.244_978_67,
        min_pitch: -1.2,
        max_pitch: 0.35,
        turns: LookTurns::Nothing,
        ..Look::default()
    };
    let eye = Name("Eye".to_owned());
    let camera = world.spawn((Transform::IDENTITY, follow, look, eye));
    world
        .add_default(camera, "Orbit")
        .expect("its script loaded");
    let distance = Value::F64(5.153_882);
    world
        .set_field(camera, "Orbit", "distance", &distance)
        .expect("a field");
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        for tick in ticks.by_ref().take(count) {
            cx.tick_with(&mut showcase.ticks, tick);
        }
    };
    let key = |showcase: &mut Game, cx: &mut Context, key: Key, pressed: bool| {
        let event = Event::Key {
            key,
            pressed,
            repeat: false,
        };
        let _ = showcase.event(cx, &event);
    };
    let transform = |world: &World, entity| *world.get::<Transform>(entity).expect("placed");
    let controller = |world: &World| {
        *world
            .get::<CharacterController3D>(walker)
            .expect("a character")
    };
    run(&mut showcase, &mut cx, 16);
    let start = transform(cx.world(), walker).translation;
    // A second forward, at 4 units a second, along the view's -Z.
    key(&mut showcase, &mut cx, Key::KeyW, true);
    run(&mut showcase, &mut cx, 64);
    let walked = transform(cx.world(), walker).translation;
    assert!(
        walked.z < start.z - 3.7 && (walked.x - start.x).abs() < 0.01,
        "{walked}"
    );
    // The camera is 5 behind, along +Z, and 2 above, where the tick left the walker.
    let followed = transform(cx.world(), camera);
    let want = DVec3::new(walked.x, walked.y + 2.0, walked.z + 5.0);
    assert!(followed.translation.distance(want) < 0.1, "{followed:?}");
    // It looks down at the walker, ahead.
    let looks = followed.forward();
    assert!(looks.z < -0.9 && looks.y < -0.2, "{looks}");
    // Half a second right: the walker turns to face right, and walks there, 4 units a second.
    key(&mut showcase, &mut cx, Key::KeyW, false);
    key(&mut showcase, &mut cx, Key::KeyD, true);
    run(&mut showcase, &mut cx, 32);
    key(&mut showcase, &mut cx, Key::KeyD, false);
    let turned = transform(cx.world(), walker);
    let right = Quat::from_rotation_y(-FRAC_PI_2);
    assert!(turned.rotation.angle_between(right) < 1e-3, "{turned:?}");
    let across = turned.translation - walked;
    assert!(across.x > 1.8 && across.z.abs() < 0.05, "{across}");
    // The mouse turns the view a quarter right, round the walker: the camera goes behind it, on
    // its -X side, and forward is now +X.
    let quarter = FRAC_PI_2 / 0.0025;
    showcase.commands.push(Command::Look {
        by: Vec2::new(quarter, 0.0),
    });
    run(&mut showcase, &mut cx, 2);
    let at = transform(cx.world(), walker).translation;
    let followed = transform(cx.world(), camera);
    let want = DVec3::new(at.x - 5.0, at.y + 2.0, at.z);
    assert!(followed.translation.distance(want) < 0.1, "{followed:?}");
    key(&mut showcase, &mut cx, Key::KeyW, true);
    run(&mut showcase, &mut cx, 32);
    key(&mut showcase, &mut cx, Key::KeyW, false);
    let ahead = transform(cx.world(), walker).translation - at;
    assert!(ahead.x > 1.8 && ahead.z.abs() < 0.05, "{ahead}");
    key(&mut showcase, &mut cx, Key::Space, true);
    key(&mut showcase, &mut cx, Key::Space, false);
    run(&mut showcase, &mut cx, 8);
    let jumped = controller(cx.world());
    assert!(!jumped.grounded && jumped.velocity.y > 2.0, "{jumped:?}");
    let jump = cx
        .world()
        .get_field(walker, "Walk", "jump")
        .expect("a field");
    assert_eq!(jump, Value::Bool(false), "taken");
    run(&mut showcase, &mut cx, 96);
    assert!(controller(cx.world()).grounded, "landed");
    // A wall goes 2 behind the walker, on the camera's side. The camera comes in front of the wall.
    let at = transform(cx.world(), walker);
    let behind = DVec3::NEG_X;
    let wall = Transform {
        translation: at.translation + behind * 2.0,
        rotation: Quat::from_rotation_y(FRAC_PI_2),
        scale: Vec3::new(6.0, 8.0, 0.5),
    };
    cx.world_mut()
        .spawn((wall, fixed, BoxCollider3D::default()));
    run(&mut showcase, &mut cx, 2);
    let near = transform(cx.world(), camera).translation;
    let off = near - transform(cx.world(), walker).translation;
    assert!(off.dot(behind) < 1.75, "in front of the wall: {off}");
}

/// The physics scene's joints, played, hold their bodies, and its thin plate stops only what's
/// swept.
///
/// - Its bridge's planks stay on their hinges.
/// - Its rope keeps its ball no further than its length. The rope's tether is drawn from the hook
///   to the ball.
/// - The door swings out one way, then the other. Its swing turns its motor around through the
///   joint's fields.
/// - Balls are fired at the thin plate. The marbles have continuous collision and never pass it.
///   The orange balls don't have it, and some of them pass.
#[test]
fn the_joints_view_holds_its_bodies_and_stops_only_whats_swept() {
    use gg_engine::{Joint3D, Name};

    let (mut cx, mut showcase) = loaded();
    let path = dir().join("scenes").join("physics3d.ron");
    cx.load_scene_file(&path).expect("loaded");
    let named = |world: &World, name: &str| -> Vec<Entity> {
        let found = world.query::<(Entity, &Name)>();
        let found = found.filter(|(_, named)| named.0 == name);
        found.map(|(entity, _)| entity).collect()
    };
    let world = cx.world_mut();
    let [marbles, balls, hinges] =
        ["Marble, continuous", "Ball", "Bridge hinge"].map(|name| named(world, name));
    assert_eq!((marbles.len(), balls.len(), hinges.len()), (3, 3, 10));
    let [rope] = named(world, "Rope")[..] else {
        panic!("one rope");
    };
    let [door] = named(world, "Door")[..] else {
        panic!("one door");
    };
    let transform = |world: &World, entity| *world.get::<Transform>(entity).expect("placed");
    let anchored = |world: &World, body: Option<Entity>, anchor: Vec3| {
        let body = body.expect("a body");
        transform(world, body)
            .matrix()
            .transform_point3(anchor.as_dvec3())
    };
    let door_turned = |world: &World| {
        let x = transform(world, door).rotation * Vec3::X;
        gg_engine::math::libm::atan2f(-x.z, x.x)
    };
    let (mut passed, mut swung) = (0, [0.0f32; 2]);
    for number in 0..320 {
        let world = cx.world_mut();
        showcase.tick(world, Tick { number });
        for &marble in &marbles {
            let x = transform(world, marble).translation.x;
            assert!(x < 5.2, "a marble passed the plate at tick {number}: {x}");
        }
        passed += balls
            .iter()
            .filter(|&&ball| transform(world, ball).translation.x > 5.3)
            .count();
        let roped = *world.get::<Joint3D>(rope).expect("a joint");
        let ends = [
            anchored(world, roped.body_a, roped.anchor_a),
            anchored(world, roped.body_b, roped.anchor_b),
        ];
        assert!(
            ends[0].distance(ends[1]) < 1.73,
            "past the rope's length at tick {number}"
        );
        let drawn = transform(world, rope);
        assert!(drawn.translation.distance((ends[0] + ends[1]) * 0.5) < 1e-4);
        // The swing turns the door's motor around every 2.5 seconds, 160 ticks.
        if number == 150 || number == 310 {
            swung[usize::from(number == 310)] = door_turned(world);
        }
    }
    assert!(passed > 0, "no orange ball passed the plate");
    assert!(swung[0] > 1.0 && swung[1] < -1.0, "{swung:?}");
    let world = cx.world();
    for hinge in hinges {
        let joint = *world.get::<Joint3D>(hinge).expect("a joint");
        let ends = [
            anchored(world, joint.body_a, joint.anchor_a),
            anchored(world, joint.body_b, joint.anchor_b),
        ];
        assert!(
            ends[0].distance(ends[1]) < 0.02,
            "a plank off its hinge: {ends:?}"
        );
    }
}

/// A chime rings once its seconds have passed, and again each time they pass once more.
/// Its tone is placed on its entity. Its circle flashes full and thins back to its ring.
#[test]
fn a_chime_rings_from_its_entity_and_flashes() {
    let (mut cx, mut showcase) = loaded();
    let world = cx.world_mut();
    let ring = gg_engine::Circle {
        thickness: RING,
        ..gg_engine::Circle::default()
    };
    let chime = Chime {
        tone: Tone::Pluck,
        every: 1.0,
        time: 0.0,
    };
    let bell = world.spawn((Transform::IDENTITY, ring, chime));
    let tones = showcase.assets.as_ref().expect("loaded").tones;
    let mut rang = Vec::new();
    for number in 0..192 {
        let world = cx.world_mut();
        showcase.tick(world, Tick { number });
        // The queue grows here. The engine would play and empty it once each tick has run.
        if world.sounds_queued().count() > rang.len() {
            let queued: Vec<_> = world.sounds_queued().skip(rang.len()).collect();
            assert_eq!(queued, [(tones[1], Place::On(bell))]);
            rang.push(number);
        }
        let thickness = world
            .get::<gg_engine::Circle>(bell)
            .expect("its circle")
            .thickness;
        let since = rang.last().map(|rang| number - rang);
        match since {
            Some(0) => assert!(thickness > 0.9, "flashed: {thickness}"),
            Some(since) if since >= 38 => assert_eq!(thickness, RING),
            _ => assert!((RING..=1.0).contains(&thickness)),
        }
    }
    // It rings every second, 64 ticks, the first time at the end of the first second.
    assert_eq!(rang, [63, 127, 191]);
}

/// A burster raises its emitter's count of bursts every so often.
///
/// It raises the count once its seconds have passed after its wait, and again each time they pass
/// once more. The frames after a raise burst the emitter by it, as `night.ron`'s sparks burst.
#[test]
fn a_burster_bursts_its_emitter_every_so_often() {
    let (mut cx, mut showcase) = loaded();
    let world = cx.world_mut();
    let burster = Burster {
        every: 1.0,
        time: 0.5,
    };
    let sparks = world.spawn((Transform::IDENTITY, burster, ParticleEmitter::default()));
    let mut raised = Vec::new();
    let mut counted = 0;
    for number in 0..160 {
        showcase.tick(world, Tick { number });
        let burst_count = world
            .get::<ParticleEmitter>(sparks)
            .expect("its emitter")
            .burst_count;
        if burst_count != counted {
            assert_eq!(burst_count, counted + 1, "once at a time");
            counted = burst_count;
            raised.push(number);
        }
    }
    // Half a second in, then a second apart, at 64 ticks a second: at the ends of ticks 31 and 95.
    assert_eq!(raised, [31, 95, 159]);
}

/// A HUD counts its ticks and the clicks on its button, and the clicks reach it as commands.
/// A plasma's entity gets its draw with the showcase's shader at a tick, and again as its fields
/// change.
#[test]
fn a_hud_counts_ticks_and_clicks_and_a_plasma_draws() {
    let (mut cx, mut showcase) = loaded();
    let world = cx.world_mut();
    let hud = world.spawn(Hud {
        ticks: 0,
        clicks: 0,
    });
    let plasma = Plasma {
        tint: Vec4::ONE,
        cells: 1.0,
        speed: 1.0,
    };
    let square = world.spawn((Transform::IDENTITY, plasma));
    assert!(world.get::<MeshDraw>(square).is_none());
    showcase.commands.push(Command::Click);
    showcase.commands.push(Command::Click);
    for number in 0..3 {
        showcase.tick(world, Tick { number });
    }
    let counted = *world.get::<Hud>(hud).expect("the HUD");
    assert_eq!((counted.ticks, counted.clicks), (3, 2));
    let drawn = *world.get::<MeshDraw>(square).expect("drawn");
    world.get_mut::<Plasma>(square).expect("its plasma").speed = 2.0;
    showcase.tick(world, Tick { number: 3 });
    assert_ne!(world.get::<MeshDraw>(square), Some(&drawn));
}

/// The interface's page takes input only while its [`Themes`] apply.
///
/// - The right arrow steps its slider, and the down arrow and Enter flip its toggle.
/// - In its menu, a key moves the focus past its disabled button and round from its end to its top.
/// - Enter presses the button with the focus, and Escape asks for back.
///
/// Each press and change queues a command that the next tick records on the Themes, which count
/// their ticks too.
#[test]
fn the_interface_pages_presses_and_changes_reach_the_world_as_commands() {
    use crate::components::shown;

    let (mut cx, mut showcase) = loaded();
    let ui = showcase.assets.as_ref().expect("loaded").themes;
    let frame = Duration::from_millis(16);
    let key = |key| Event::Key {
        key,
        pressed: true,
        repeat: false,
    };
    // The arrows also walk the walkers, and that queues commands of their own.
    let changes = |showcase: &Showcase| -> Vec<Command> {
        let changes = queued(&showcase.commands).into_iter();
        let changes = changes.filter(|command| matches!(command, Command::Change { .. }));
        changes.collect()
    };
    showcase.update(&mut cx, frame);
    let _ = showcase.event(&mut cx, &key(Key::ArrowRight));
    assert_eq!(changes(&showcase), [], "no page, no input");

    let scene = dir().join("scenes").join("interface.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    showcase.update(&mut cx, frame);
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("volume"), "the file's");
    for pressed in [Key::ArrowRight, Key::ArrowDown, Key::Enter] {
        let _ = showcase.event(&mut cx, &key(pressed));
    }
    ui.focus(&mut cx, "resume").expect("the menu's first");
    for (way, name) in [
        (Key::ArrowDown, "settings"),
        (Key::ArrowDown, "quit"),
        (Key::ArrowDown, "resume"),
    ] {
        let _ = showcase.event(&mut cx, &key(way));
        assert_eq!(ui.focused(&mut cx).as_deref(), Some(name));
    }
    let _ = showcase.event(&mut cx, &key(Key::Enter));
    let _ = showcase.event(&mut cx, &key(Key::Escape));
    let change = |widget: &str, value: &str| Command::Change {
        widget: widget.to_owned(),
        value: value.to_owned(),
    };
    let expected = [
        change("volume", "0.75"),
        change("subtitles", "off"),
        change("resume", "pressed"),
        change("back", "pressed"),
    ];
    assert_eq!(changes(&showcase), expected);
    showcase.tick(cx.world_mut(), Tick { number: 0 });
    let themes = shown::<Themes>(cx.world()).cloned();
    let themes = themes.expect("the page's");
    assert_eq!(
        (themes.ticks, themes.changes, &*themes.changed),
        (1, 4, "back pressed")
    );
    showcase.update(&mut cx, frame);
    let Ok(UiValue::Number(volume)) = ui.value(&mut cx, "volume") else {
        panic!("the slider's value");
    };
    assert!((volume - 0.75).abs() < 1e-5, "{volume}");
}

/// Page Down and Page Up step through the scenes in the Scenes menu's order, from the start scene,
/// wrapping at either end.
///
/// A step starts from the scene the world's entities came from: the start scene before any change
/// has gone in. Each step queues a command, and the next tick asks for the scene with it. A step
/// whose change hasn't gone in steps from where the world still is.
#[test]
fn the_page_keys_step_through_the_scenes() {
    let (mut cx, mut showcase) = loaded();
    let gallery = crate::gallery::levels()
        .into_iter()
        .map(|level| level.scene);
    let order: Vec<String> = std::iter::once(START.to_owned()).chain(gallery).collect();
    assert_eq!(showcase.scenes, order);
    let key = |key| Event::Key {
        key,
        pressed: true,
        repeat: false,
    };
    let mut step = |cx: &mut Context, page| {
        taken(&showcase.commands);
        let _ = showcase.event(cx, &key(page));
        showcase.tick(cx.world_mut(), Tick { number: 0 });
        cx.world().scene_asked().map(str::to_owned)
    };
    assert_eq!(step(&mut cx, Key::PageDown), Some(order[1].clone()));
    assert_eq!(step(&mut cx, Key::PageUp), order.last().cloned());
}

/// A scene's views go by their keys: each makes its camera primary and the other views' not, and
/// the camera carries its view's Environment. V goes to the next, and from the last to the first.
/// Keys of views the scene hasn't do nothing.
#[test]
fn the_views_keys_pick_their_cameras() {
    use crate::components::View;
    use gg_engine::{Antialiasing, Environment};

    let (mut cx, mut showcase) = loaded();
    cx.load_scene_file(dir().join("scenes/lab.ron"))
        .expect("the scene loads");
    let seen = |world: &World| -> Vec<(u32, Antialiasing)> {
        let primary = world.query::<(Entity, &Camera, &View)>();
        let primary = primary.filter(|(_, camera, _)| camera.primary);
        let environment = |entity| {
            world
                .get::<Environment>(entity)
                .expect("its own")
                .antialiasing
        };
        primary
            .map(|(entity, _, view)| (view.order, environment(entity)))
            .collect()
    };
    assert_eq!(seen(cx.world()), [(1, Antialiasing::Taa)]);
    let mut press = |cx: &mut Context, key| {
        taken(&showcase.commands);
        let event = Event::Key {
            key,
            pressed: true,
            repeat: false,
        };
        let _ = showcase.event(cx, &event);
        let queued = queued(&showcase.commands);
        showcase.tick(cx.world_mut(), Tick { number: 0 });
        queued
    };
    assert_eq!(press(&mut cx, Key::Digit4), [Command::View { order: 4 }]);
    assert_eq!(
        seen(cx.world()),
        [(4, Antialiasing::Smaa)],
        "the antialiasing view's"
    );
    press(&mut cx, Key::KeyV);
    assert_eq!(seen(cx.world())[0].0, 5);
    press(&mut cx, Key::Digit9);
    assert_eq!(press(&mut cx, Key::KeyV), [Command::View { order: 1 }]);
    assert_eq!(seen(cx.world())[0].0, 1);
    assert_eq!(press(&mut cx, Key::Digit0), [], "no tenth view");
    assert_eq!(seen(cx.world())[0].0, 1);
}

/// The lab holds only the set of the view it shows, so what turns in one view's set isn't in the
/// world as another's shows. Anything that moves in the world starts traced paths over, whether the
/// view sees it or not. Each set loads and saves to its own bytes.
#[test]
fn the_labs_still_views_hold_nothing_that_turns() {
    use crate::components::{Scenery, View};
    use gg_engine::PrefabRoot;

    let (mut cx, _showcase) = loaded();
    cx.load_scene_file(dir().join("scenes/lab.ron"))
        .expect("the scene loads");
    let shown = |world: &World| {
        let mut views = world.query::<(&Camera, &View, &Scenery)>();
        let (_, view, scenery) = (views.find(|(camera, ..)| camera.primary)).expect("a view");
        let set = scenery.prefab.expect("its set");
        let held: Vec<_> = world.query::<&PrefabRoot>().map(|root| root.0).collect();
        assert_eq!(held, [set], "view {}'s set alone", view.order);
        let turning = world.entities(Some("Spin")).into_iter().flatten().count();
        (view.order, turning > 0)
    };
    assert_eq!(shown(cx.world()), (1, true), "as the scene opens");
    // Shadows, antialiasing, motion blur and models turn. The first view's set comes back last.
    for order in (1..=9).rev() {
        apply(cx.world_mut(), &Command::View { order });
        let turns = [1, 4, 6, 9].contains(&order);
        assert_eq!(shown(cx.world()), (order, turns));
    }

    let mut sets = 0;
    for file in fs::read_dir(dir().join("scenery")).expect("the folder") {
        let path = file.expect("a file").path();
        let name = path.file_name().expect("named").to_string_lossy();
        if !name.starts_with("lab_") || !name.ends_with(".prefab") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("the prefab");
        cx.world_mut().clear();
        let roots = cx.world_mut().load_scene(&text);
        let roots = roots.unwrap_or_else(|error| panic!("{}: {error:#}", path.display()));
        assert_eq!(roots.len(), 1, "{}", path.display());
        let saved = cx.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{}", path.display());
        sets += 1;
    }
    assert_eq!(sets, 9, "a set a view");
}

/// The views step both ways: E and a pad's right shoulder to the next, Q and its left shoulder to
/// the one before, each wrapping round. The views' bar has an arrow at each end, which shows what
/// steps that way. The lab's nine name only the one seen, so the bar fits a 4:3 view, 1,440 wide.
#[test]
fn q_e_and_the_shoulders_step_through_the_views() {
    use crate::components::View;

    let (mut cx, mut showcase) = loaded();
    let views = showcase.assets.as_ref().expect("loaded").views;
    cx.load_scene_file(dir().join("scenes/lab.ron"))
        .expect("the scene loads");
    showcase.update(&mut cx, Duration::from_millis(16));
    for arrow in ["before", "after"] {
        assert!(views.rect(&mut cx, arrow).is_some(), "{arrow} shows");
    }
    let bar = views.rect(&mut cx, "views").expect("the bar shows");
    assert!(bar.size.x < 1440.0, "{bar:?}");
    let seen = |world: &World| {
        let mut views = world.query::<(&Camera, &View)>();
        (views.find(|(camera, _)| camera.primary)).map(|(_, view)| view.order)
    };
    let mut send = |cx: &mut Context, event: Event<'_>| {
        taken(&showcase.commands);
        let _ = showcase.event(cx, &event);
        showcase.tick(cx.world_mut(), Tick { number: 0 });
        seen(cx.world())
    };
    let key = |key| Event::Key {
        key,
        pressed: true,
        repeat: false,
    };
    let pad = |button| Event::PadButton {
        pad: gg_engine::Pad(0),
        button,
        pressed: true,
    };
    assert_eq!(seen(cx.world()), Some(1));
    // Back from the first goes round to the last, the lab's ninth.
    assert_eq!(send(&mut cx, key(Key::KeyQ)), Some(9));
    assert_eq!(send(&mut cx, key(Key::KeyE)), Some(1));
    assert_eq!(send(&mut cx, pad(PadButton::RightShoulder)), Some(2));
    assert_eq!(send(&mut cx, pad(PadButton::LeftShoulder)), Some(1));
    assert_eq!(send(&mut cx, pad(PadButton::LeftShoulder)), Some(9));
    assert_eq!(send(&mut cx, pad(PadButton::RightShoulder)), Some(1));
}

/// A tab of the views' bar shows a digit only if that key picks its view. The render lab has 12
/// views, so its last two tabs show their names. Its bar fits a 4:3 view with each of them seen.
#[test]
fn a_views_tab_shows_a_key_only_if_it_picks_the_view() {
    use crate::components::View;
    use crate::ui::ViewTab;

    let says = |order, named| {
        let name = "Glass";
        ViewTab { order, name, named }.to_string()
    };
    assert_eq!(says(1, true), "1  Glass");
    assert_eq!(says(9, false), "9");
    assert_eq!(says(10, true), "0  Glass");
    assert_eq!(says(10, false), "0");
    for order in [11, 12] {
        assert_eq!(says(order, true), "Glass");
        assert_eq!(says(order, false), "Glass", "no key picks view {order}");
    }

    let (mut cx, mut showcase) = loaded();
    let views = showcase.assets.as_ref().expect("loaded").views;
    cx.load_scene_file(dir().join("scenes/render_lab.ron"))
        .expect("the scene loads");
    let count = cx.world().query::<&View>().count();
    for order in (1..).take(count) {
        apply(cx.world_mut(), &Command::View { order });
        showcase.update(&mut cx, Duration::from_millis(16));
        let bar = views.rect(&mut cx, "views").expect("the bar shows");
        assert!(bar.size.x < 1440.0, "view {order}: {bar:?}");
    }
}

/// The HUD's caption card says the scene's name and what the view sees: each view's own caption as
/// the views change, and the gallery's sentence in a scene without views. It isn't there in a scene
/// whose own screens say what it is, nor in one the gallery lacks. Each caption and sentence is one
/// line of the card.
#[test]
fn the_caption_card_says_the_scene_and_what_its_view_shows() {
    use crate::components::View;
    use crate::ui::caption;

    let (mut cx, mut showcase) = loaded();
    let hud = showcase.assets.as_ref().expect("loaded").hud;
    let frame = Duration::from_millis(16);
    // As a change of scene puts it in, so that the world knows its scene.
    let open = |cx: &mut Context, stem: &str| {
        let path = format!("scenes/{stem}.ron");
        cx.load_scene_file(dir().join(&path))
            .expect("the scene loads");
        let text = fs::read_to_string(dir().join(&path)).expect("the scene");
        cx.world_mut()
            .change_entities(&path, &text)
            .expect("the scene goes in");
    };
    open(&mut cx, "lab");
    showcase.update(&mut cx, frame);
    let shadows = "A sun's shadows in four cascades fitted to the view.";
    assert_eq!(caption(cx.world()), Some(("Light and lens", shadows)));
    assert!(hud.rect(&mut cx, "card").is_some(), "the card shows");
    let _ = showcase.event(
        &mut cx,
        &Event::Key {
            key: Key::Digit3,
            pressed: true,
            repeat: false,
        },
    );
    showcase.tick(cx.world_mut(), Tick { number: 0 });
    let reflections = "Screen-space reflections in steel, stone and bronze.";
    assert_eq!(caption(cx.world()), Some(("Light and lens", reflections)));
    open(&mut cx, "caves");
    let caves = Some(("Caves", "Endless generated caves. Dig for ore."));
    assert_eq!(caption(cx.world()), caves, "the gallery's");
    for stem in ["interface", "welcome"] {
        open(&mut cx, stem);
        showcase.update(&mut cx, frame);
        assert_eq!(caption(cx.world()), None, "{stem}");
        assert!(hud.rect(&mut cx, "card").is_none(), "{stem}");
    }
    // What the card can say: each view's caption, and the gallery's sentence of a scene without
    // views.
    let mut said = Vec::new();
    let unfetched = unfetched();
    for level in crate::gallery::levels()
        .into_iter()
        .filter(|level| !level.quiet)
    {
        let path = dir().join(&level.scene);
        let text = fs::read_to_string(&path).expect("the scene");
        if !text.contains("View: (") {
            said.push(level.about);
            continue;
        }
        if (unfetched.iter()).any(|name| text.contains(&format!("\"{name}\""))) {
            continue;
        }
        cx.world_mut().clear();
        cx.load_scene_file(&path).expect("the scene loads");
        said.extend((cx.world().query::<&View>()).map(|view| view.caption.clone()));
    }
    // Each is a sentence on one line of the card, at the player's usual text size.
    let height = |cx: &mut Context, said: &str| {
        hud.set(cx, "card", true);
        hud.set(cx, "caption", said);
        hud.draw(cx);
        hud.rect(cx, "said").expect("the caption shows").size.y
    };
    let line = height(&mut cx, "A short sentence.");
    let long = said.concat();
    assert!(height(&mut cx, &long) > 1.5 * line, "a long one wraps");
    for said in &said {
        assert!(said.ends_with('.'), "{said:?}");
        assert!(height(&mut cx, said) < 1.5 * line, "one line: {said:?}");
    }
}

/// The themes' page swaps the run's theme by R, through a command, while [`Themes`] are in the
/// world. The run has the engine's look back once they're gone.
#[test]
fn the_themes_page_swaps_the_theme_by_a_key() {
    let (mut cx, mut showcase) = loaded();
    let frame = Duration::from_millis(16);
    let swap = |cx: &mut Context, showcase: &mut Game| {
        for pressed in [true, false] {
            let event = Event::Key {
                key: Key::KeyR,
                pressed,
                repeat: false,
            };
            let _ = showcase.event(cx, &event);
        }
        showcase.tick(cx.world_mut(), Tick { number: 0 });
        showcase.update(cx, frame);
        showcase.brutal
    };
    showcase.update(&mut cx, frame);
    assert!(!swap(&mut cx, &mut showcase), "no page, no input");
    let scene = dir().join("scenes").join("interface.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    showcase.update(&mut cx, frame);
    assert!(swap(&mut cx, &mut showcase));
    assert!(!swap(&mut cx, &mut showcase));
    assert!(swap(&mut cx, &mut showcase));
    cx.world_mut().clear();
    showcase.update(&mut cx, frame);
    assert!(cx.world().query::<&Themes>().next().is_none() && !showcase.brutal);
}

/// A look turns its camera by the mouse while the cursor is grabbed.
///
/// - A click in the view grabs the cursor while the world has a look, and Escape lets go.
/// - Only while the cursor is grabbed, the mouse's motion queues one turn a tick, adding up. The
///   turn turns the look's camera to its right and up, level, no further up than 89°.
/// - A world without a look lets go.
#[test]
fn a_look_turns_its_camera_by_the_mouse_while_the_cursor_is_grabbed() {
    let (mut cx, mut showcase) = loaded();
    let look = Look {
        sensitivity: 0.0025,
        ..Look::default()
    };
    let camera = cx.world_mut().spawn((Transform::IDENTITY, look));
    let frame = Duration::from_millis(16);
    let motion = |x, y| Event::MouseMotion { x, y };
    let _ = showcase.event(&mut cx, &motion(100.0, 0.0));
    assert_eq!(queued(&showcase.commands), [], "not grabbed: no turn");
    let click = Event::MouseButton {
        button: MouseButton::Left,
        pressed: true,
    };
    let _ = showcase.event(&mut cx, &click);
    showcase.update(&mut cx, frame);
    assert!(cx.cursor_grabbed());
    // A quarter turn to the right, in two moves, and a little up.
    for event in [motion(314.159_27, -40.0), motion(314.159_27, 0.0)] {
        let _ = showcase.event(&mut cx, &event);
    }
    let turns = queued(&showcase.commands);
    assert_eq!(turns.len(), 1, "{turns:?}");
    showcase.tick(cx.world_mut(), Tick { number: 0 });
    let turned = cx
        .world()
        .get::<Transform>(camera)
        .expect("the camera")
        .rotation;
    let forward = turned * Vec3::NEG_Z;
    assert!(
        (forward - Vec3::new(1.0, 0.1, 0.0).normalize()).length() < 1e-3,
        "{forward}"
    );
    let right = turned * Vec3::X;
    assert!(right.y.abs() < 1e-6, "level: {right}");
    // Far up, no further than 89°.
    let _ = showcase.event(&mut cx, &motion(0.0, -10_000.0));
    showcase.tick(cx.world_mut(), Tick { number: 1 });
    let looked = *cx.world().get::<Look>(camera).expect("the look");
    assert_eq!(looked.pitch, Look::MAX_PITCH);
    let escape = Event::Key {
        key: Key::Escape,
        pressed: true,
        repeat: false,
    };
    let _ = showcase.event(&mut cx, &escape);
    showcase.update(&mut cx, frame);
    assert!(!cx.cursor_grabbed(), "let go at Escape");
    let _ = showcase.event(&mut cx, &click);
    showcase.update(&mut cx, frame);
    assert!(cx.cursor_grabbed());
    cx.world_mut().despawn(camera).expect("despawned");
    showcase.update(&mut cx, frame);
    assert!(!cx.cursor_grabbed(), "nothing to look with");
}

/// The music plays while a jukebox is in the world, its bus at the jukebox's volume, and stops once
/// it's gone.
#[test]
fn a_jukebox_plays_the_music_while_its_there() {
    let (mut cx, mut showcase) = loaded();
    let music = showcase.assets.as_ref().expect("loaded").music;
    let frame = Duration::from_millis(16);
    showcase.update(&mut cx, frame);
    assert_eq!(cx.music_playing(), None);
    let jukebox = cx.world_mut().spawn(Jukebox { volume: 0.5 });
    showcase.update(&mut cx, frame);
    assert_eq!(cx.music_playing(), Some(music));
    assert_eq!(cx.volume(Bus::Music), 0.5);
    cx.world_mut().despawn(jukebox).expect("despawned");
    showcase.update(&mut cx, frame);
    assert_eq!(cx.music_playing(), None);
}

/// The engine's tests check this game's brutalist theme by a copy, because they read no game's
/// folder. After a change to the theme, copy it there.
#[test]
fn the_engine_s_tests_have_the_brutalist_theme_as_it_is() {
    let copy = "../../crates/gg-ui/tests/files/poster.theme";
    let [theme, copy] = ["ui/brutal.theme", copy].map(|file| {
        let read = fs::read_to_string(dir().join(file));
        read.unwrap_or_else(|error| panic!("{file}: {error}"))
    });
    assert_eq!(theme, copy);
    for sound in ["sounds/tick.wav", "sounds/click.wav"] {
        assert!(dir().join(sound).is_file(), "missing theme sound {sound}");
    }
}

/// The title's music decodes whole, 16 bars at 50 beats a minute, and its loop has no jump.
///
/// It plays from its last sample into its first. That step is no greater than its steps are, most
/// of the time. Neither is the kink, the change from a step to the next.
#[cfg(feature = "dev")]
#[test]
fn the_title_s_music_loops_without_a_jump() {
    let path = dir().join("music/title.ogg");
    let bytes = fs::read(&path).expect("the music");
    assert!(bytes.len() < 1_500_000, "{} bytes", bytes.len());
    let music = gg_engine::DecodedSound::decode(&path, bytes).expect("it decodes");
    assert_eq!((music.rate(), music.seconds()), (48_000, 76.8));
    // Past a WAV's header, 16-bit samples, left and right in turn.
    let wav = music.wav();
    let samples: Vec<i32> = (wav[44..].as_chunks::<2>().0.iter())
        .map(|&bytes| i32::from(i16::from_le_bytes(bytes)))
        .collect();
    for side in 0..2 {
        let side: Vec<i32> = samples.iter().skip(side).step_by(2).copied().collect();
        let loudest = side.iter().map(|sample| sample.abs()).max();
        assert!(
            loudest.is_some_and(|loudest| (3_000..30_000).contains(&loudest)),
            "it peaks at {loudest:?}"
        );
        let count = side.len();
        // Frames counted round the loop.
        let at = |frame: usize| side[frame % count];
        let step = |frame: usize| (at(frame + 1) - at(frame)).abs();
        let kink = |frame: usize| (at(frame + 2) - 2 * at(frame + 1) + at(frame)).abs();
        // What 19 in 20 are within, of every 16th.
        let usual = |of: &dyn Fn(usize) -> i32| {
            let mut some: Vec<i32> = (0..count).step_by(16).map(of).collect();
            some.sort_unstable();
            some[some.len() / 20 * 19]
        };
        let (steps, kinks) = (usual(&step), usual(&kink));
        assert!(step(count - 1) <= steps, "{}", step(count - 1));
        for frame in [count - 2, count - 1] {
            assert!(kink(frame) <= kinks, "{} past {kinks}", kink(frame));
        }
    }
}

/// The fox scene's state machine walks its fox through its states, and its label says each state
/// and speed.
///
/// - The fox stands surveying, then walks round on only Walk at a walking speed. Pace sets the
///   speed through `gg.set_param`.
/// - It jogs on Walk and Run blended in step.
/// - At its look it stands and plays Look once, before it walks on.
#[test]
fn the_state_machine_walks_its_fox_through_its_states() {
    use gg_engine::{AnimationPlayer, AnimationStates, Text};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("fox.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let fox = world
        .query::<(gg_engine::Entity, &AnimationStates)>()
        .next();
    let fox = fox.expect("a fox with a state machine").0;
    let label = world.query::<(gg_engine::Entity, &StateLabel)>().next();
    let label = label.expect("a label").0;
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, world: &mut World, seconds: f32| {
        for _ in 0..(seconds * 64.0) as usize {
            showcase.tick(world, ticks.next().expect("ticks without end"));
        }
    };
    let state = |world: &World| {
        let machine = world.get::<AnimationStates>(fox).expect("its machine");
        machine.state.clone()
    };
    let plays = |world: &World| -> Vec<(String, f32)> {
        let AnimationPlayer(plays) = world.get::<AnimationPlayer>(fox).expect("playing");
        plays
            .iter()
            .map(|play| (play.clip.clone(), play.weight))
            .collect()
    };
    let said = |world: &World| world.get::<Text>(label).expect("a text").text.clone();
    run(&mut showcase, world, 1.0);
    assert_eq!(state(world), "Idle");
    assert_eq!(plays(world), [("Survey".to_owned(), 1.0)]);
    assert_eq!(said(world), "Idle  ·  speed 0.0");
    let start = world.get::<Transform>(fox).expect("placed").translation;
    // Walking, three and a half seconds in.
    run(&mut showcase, world, 2.5);
    assert_eq!(state(world), "Move");
    assert_eq!(plays(world), [("Walk".to_owned(), 1.0)]);
    assert_eq!(said(world), "Move  ·  speed 1.6");
    let moved = world.get::<Transform>(fox).expect("placed").translation;
    assert!(moved.distance(start) > 1.0, "{start} to {moved}");
    // Looking, from four and a half seconds in, until its share of Look has played.
    run(&mut showcase, world, 1.25);
    assert_eq!(state(world), "Look");
    assert_eq!(said(world), "Look  ·  speed 0.0");
    run(&mut showcase, world, 2.0);
    assert_eq!(state(world), "Move");
    // Jogging, Walk and Run blended in step, eight and a half seconds in, the round's seven.
    run(&mut showcase, world, 1.75);
    let jogging = plays(world);
    let weights: Vec<f32> = jogging.iter().map(|(_, weight)| *weight).collect();
    assert_eq!(jogging.len(), 2, "{jogging:?}");
    assert!((weights[0] + weights[1] - 1.0).abs() < 1e-6, "{jogging:?}");
    let AnimationPlayer(played) = world.get::<AnimationPlayer>(fox).expect("playing");
    let lengths = |clip: &str| {
        if clip == "Walk" {
            0.708_333_3
        } else {
            1.158_333_3
        }
    };
    let phases: Vec<f32> = (played.iter())
        .map(|play| play.time / lengths(&play.clip))
        .collect();
    assert!((phases[0] - phases[1]).abs() < 1e-4, "in step: {phases:?}");
}

/// Moods cross-fades its fox to its model's next clip every so often, through `gg.play`.
///
/// It fades from Survey to Walk once its three seconds have passed. Walk's weight eases in over
/// half a second as Survey's eases out and leaves. The fox's joints move as its clips play.
#[test]
fn a_mood_cross_fades_its_fox_to_its_next_clip() {
    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("fox.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let moody = cx.world().entities(Some("Moods")).expect("declared").next();
    let fox = moody.expect("a fox with moods");
    let plays = |cx: &Context| -> Vec<(String, f32)> {
        let gg_engine::AnimationPlayer(plays) = cx
            .world()
            .get::<gg_engine::AnimationPlayer>(fox)
            .expect("playing");
        plays
            .iter()
            .map(|play| (play.clip.clone(), play.weight))
            .collect()
    };
    // Through the context, so the events sent reach the scripts at their ticks.
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        for _ in 0..count {
            cx.tick_with(
                &mut showcase.ticks,
                ticks.next().expect("ticks without end"),
            );
        }
    };
    let joints = |cx: &Context| -> Vec<Transform> {
        let nodes = cx.world().query::<(&gg_engine::ModelNode, &Transform)>();
        nodes.map(|(_, transform)| *transform).collect()
    };
    let before = joints(&cx);
    run(&mut showcase, &mut cx, 192);
    assert_eq!(plays(&cx), [("Survey".to_owned(), 1.0)]);
    assert_ne!(joints(&cx), before, "the joints move");
    run(&mut showcase, &mut cx, 1);
    run(&mut showcase, &mut cx, 1);
    let fading = plays(&cx);
    assert_eq!(fading[0].0, "Survey");
    assert_eq!(fading[1], ("Walk".to_owned(), 2.0 / 32.0), "{fading:?}");
    run(&mut showcase, &mut cx, 31);
    assert_eq!(plays(&cx), [("Walk".to_owned(), 1.0)]);
}

/// The paths scene bakes a 2D navmesh from its walls' tile map, and its slimes find their way
/// round the walls to the hero, standing still, never inside a wall.
#[test]
fn the_paths_scenes_slimes_reach_the_hero_round_the_walls() {
    use gg_engine::{Name, NavAgent, Navigation, TileMap};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("paths.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let slimes: Vec<gg_engine::Entity> = world.entities(Some("Chase")).expect("declared").collect();
    assert_eq!(slimes.len(), 5);
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let hero = named(world, "Hero");
    let walls = named(world, "Walls");
    let map = world.get::<TileMap>(walls).expect("a map").clone();
    let in_wall = |at: gg_engine::math::DVec3| {
        let tile = TileMap::tile_at(at.as_vec3().truncate()).expect("on the map");
        map.is_solid(tile.x, tile.y)
    };
    for number in 0..1920 {
        showcase.tick(world, Tick { number });
        for &slime in &slimes {
            let at = world.get::<Transform>(slime).expect("placed").translation;
            assert!(!in_wall(at), "tick {number}: {at}");
        }
    }
    assert!(world.resource::<Navigation>().is_some(), "baked");
    let hero_at = world.get::<Transform>(hero).expect("placed").translation;
    for &slime in &slimes {
        let at = world.get::<Transform>(slime).expect("placed").translation;
        let agent = world.get::<NavAgent>(slime).expect("an agent");
        assert!(agent.destination.is_some(), "chasing");
        assert!(
            at.truncate().distance(hero_at.truncate()) < 1.6,
            "{at} by {hero_at}"
        );
    }
}

/// The swarm scene's rally spawns 400 flowing agents, and they follow one flow field round the
/// walls to the flag, never inside a wall, and settle round it. Sent on by the flag moving, they
/// follow a new one.
#[test]
fn the_swarm_scenes_units_follow_one_field_to_the_flag() {
    use gg_engine::math::Vec2;
    use gg_engine::{Name, NavAgent, Navigation, TileMap};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("swarm.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let flag = named(world, "Flag");
    let walls = named(world, "Walls");
    let map = world.get::<TileMap>(walls).expect("a map").clone();
    // Strictly inside: a wall's corner is on the navmesh where its cells meet only diagonally.
    let in_wall = |at: DVec3| {
        let nudges = [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)];
        nudges.iter().all(|&(x, y)| {
            let at = at.as_vec3().truncate() + Vec2::new(x, y) * 1e-4;
            let tile = TileMap::tile_at(at).expect("on the map");
            map.is_solid(tile.x, tile.y)
        })
    };
    // Those arrived within `within` of `to`, across.
    let settled = |world: &World, to: DVec3, within: f64| {
        let agents = world.query::<(&Transform, &NavAgent)>();
        let near = agents.filter(|(placed, agent)| {
            agent.arrived && placed.translation.truncate().distance(to.truncate()) < within
        });
        near.count()
    };
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |world: &mut World, count: usize, to: DVec3| {
        for tick in ticks.by_ref().take(count) {
            showcase.tick(world, tick);
            let mut agents = world.query::<(&Transform, &NavAgent)>();
            let inside = agents.find(|(placed, _)| in_wall(placed.translation));
            assert!(inside.is_none(), "{tick:?}: {inside:?}");
            if settled(world, to, 14.0) == 400 {
                break;
            }
        }
    };

    // From the hall at the left, through two doors to the room at the bottom right.
    let at = world.get::<Transform>(flag).expect("placed").translation;
    run(world, 2400, at);
    assert_eq!(world.query::<&NavAgent>().count(), 400);
    let navigation = world.resource::<Navigation>().expect("baked");
    assert_eq!(navigation.flow_fields(), 1, "one field for all");
    assert_eq!(settled(world, at, 14.0), 400);

    let to = DVec3::new(27.5, -16.5, 0.2);
    world
        .get_mut::<Transform>(flag)
        .expect("placed")
        .translation = to;
    run(world, 2400, to);
    assert_eq!(settled(world, to, 14.0), 400);
}

/// The factory scene's machines craft the recipes of the game's own mod: ore and plates ride the
/// lines, turning corners and side-loading, to the mod's sink. The smelter sleeps between crafts,
/// the machines draw power only as they craft, and the pipes fill. A copy, which looks at the
/// lines, sleepers and networks afresh, goes on alike.
#[test]
fn the_factory_scenes_items_ride_the_lines_to_the_sink() {
    use std::collections::BTreeSet;

    use gg_engine::{Belt, Machine, Name, PipeNetwork, PowerNetwork};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("factory.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let (smelter, sink) = (named(world, "Smelter"), named(world, "Line D"));
    let made = |world: &World| world.get::<Machine>(smelter).expect("a machine").made;
    // What the mod's sink took from the last line.
    let sunk = |world: &World, field| match world.get_field(sink, "Sink", field) {
        Ok(Value::F64(count)) => count as u32,
        other => panic!("{other:?}"),
    };
    let mut ticks = (0..).map(|number| Tick { number });
    let (mut slept, mut drawn) = (0, BTreeSet::new());
    for tick in ticks.by_ref().take(1200) {
        world.start_tick(tick);
        showcase.tick(world, tick);
        let rest = world.get::<Machine>(smelter).expect("a machine").asleep;
        slept += usize::from(rest.is_some());
        let grid = world.query::<&PowerNetwork>().next().expect("a grid");
        drawn.insert(grid.consume);
    }
    assert!(made(world) >= 15, "{}", made(world));
    let (plates, ore) = (sunk(world, "plates"), sunk(world, "ore"));
    assert!(
        plates >= 8 && ore >= 6,
        "the sink took {plates} plates and {ore} ore"
    );
    assert!(slept > 1000, "the smelter slept {slept} of 1,200 ticks");
    let lines = world.query::<&Belt>();
    assert!(
        lines.map(Belt::len).sum::<usize>() > 5,
        "items on the lines"
    );
    let power: Vec<&PowerNetwork> = world.query::<&PowerNetwork>().collect();
    assert_eq!(power.len(), 1, "one grid");
    assert_eq!((power[0].produce, power[0].pieces), (120, 8));
    // The miners draw 40 and the smelter 60 as they craft, so all three at once ask more than the
    // generator makes. Each draws nothing between crafts.
    assert!(
        drawn.contains(&140) && drawn.first() < Some(&140),
        "drawn: {drawn:?}"
    );
    let pipes: Vec<&PipeNetwork> = world.query::<&PipeNetwork>().collect();
    assert_eq!(pipes.len(), 1, "one row of pipes");
    assert_eq!(
        (pipes[0].capacity, pipes[0].contents),
        (1300, 1200),
        "2 in and 1 out a tick"
    );

    let mut copy = world.clone();
    for tick in ticks.take(600) {
        world.start_tick(tick);
        showcase.tick(world, tick);
        copy.start_tick(tick);
        showcase.tick(&mut copy, tick);
        assert_eq!(world.hash(), copy.hash(), "{tick:?}");
    }
    assert!(sunk(world, "plates") > plates, "the sink goes on taking");
}

/// The colony scene's colonists mine the quarry, eat at the table and sleep in the beds, each job
/// held by one at a time, in rooms the doors part. A copy, which makes its regions and the jobs'
/// index afresh, goes on alike.
#[test]
fn the_colony_scenes_colonists_mine_eat_and_sleep() {
    use std::collections::BTreeSet;

    use gg_engine::{Entity, Gait, Job, JobClip, Name, RoomAt, SheetClip, TileMap, Worker};

    use crate::components::Quarry;

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("colony.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let grounds = {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found
            .find(|(_, named)| named.0 == "Grounds")
            .expect("named")
            .0
    };
    let rooms = [[2, 2], [14, 2], [3, 10], [9, 5]].map(|tile| world.room_at(grounds, tile));
    let tiles = |at: Option<RoomAt>| match at {
        Some(RoomAt::Room { tiles, .. }) => tiles,
        _ => 0,
    };
    // What's free of furniture.
    assert_eq!((tiles(rooms[0]), tiles(rooms[1])), (33, 31), "{rooms:?}");
    assert_eq!(rooms[2], Some(RoomAt::Outdoors));
    assert_eq!(rooms[3], Some(RoomAt::Door));
    let ore = |world: &World| {
        let map = world.get::<TileMap>(grounds).expect("a map");
        map.tiles
            .iter()
            .map(|row| row.matches('%').count())
            .sum::<usize>()
    };
    let whole = ore(world);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut fewest = whole;
    let mut shown = BTreeSet::new();
    for tick in ticks.by_ref().take(4800) {
        showcase.tick(world, tick);
        fewest = fewest.min(ore(world));
        let mut held: Vec<_> = (world.query::<&Worker>())
            .filter_map(|worker| worker.job)
            .collect();
        let count = held.len();
        held.sort_unstable();
        held.dedup();
        assert_eq!(held.len(), count, "two colonists hold a job at {tick:?}");
        // What each works at, their characters show.
        for (entity, worker, _) in world.query::<(Entity, &Worker, &Gait)>() {
            let mut children = world.children(entity).expect("alive");
            let clip = children.find_map(|child| world.get::<SheetClip>(child));
            let (_, clip) = (clip.expect("a character").name.split_once('/')).expect("a clip");
            let clip = clip.to_owned();
            let job = worker.job.and_then(|job| world.get::<JobClip>(job));
            let works = job.is_some_and(|job| clip == job.name);
            shown.extend((works || worker.job.is_none()).then_some(clip));
        }
    }
    for clip in ["dig", "sit", "eat", "lie", "sleep"] {
        assert!(shown.contains(clip), "{shown:?}");
    }
    assert!(
        fewest + 5 < whole,
        "{whole} ore tiles, at least {fewest} left"
    );
    let times = |kind| -> u32 {
        (world.query::<&Job>())
            .filter(|job| job.kind == kind)
            .map(|job| job.times)
            .sum()
    };
    assert!(times(2) >= 3, "meals: {}", times(2));
    assert!(times(3) >= 2, "sleeps: {}", times(3));
    let quarry = world.get::<Quarry>(grounds).expect("a quarry");
    assert!(!quarry.mined.is_empty() || ore(world) < whole);

    let mut copy = world.clone();
    for tick in ticks.take(600) {
        showcase.tick(world, tick);
        showcase.tick(&mut copy, tick);
        assert_eq!(world.hash(), copy.hash(), "{tick:?}");
    }
}

/// The rewind scene's cannon fires balls for ten seconds; holding R plays them back into the cannon
/// a tick at a time, each world as it was, and letting go runs forward again from there.
#[test]
fn the_rewind_scenes_balls_fly_back_while_r_is_held() {
    use gg_engine::{Circle, Rewind};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("rewind.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let frame = Duration::from_millis(16);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        for tick in ticks.by_ref().take(count) {
            cx.tick_with(&mut showcase.ticks, tick);
            showcase.update(cx, frame);
        }
    };
    let hold = |showcase: &mut Game, cx: &mut Context, pressed: bool| {
        let event = Event::Key {
            key: Key::KeyR,
            pressed,
            repeat: false,
        };
        let _ = showcase.event(cx, &event);
    };
    let balls = |cx: &Context| cx.world().query::<&Circle>().count();
    let rewind = |cx: &Context| {
        cx.world()
            .query::<&Rewind>()
            .next()
            .expect("a rewind")
            .clone()
    };

    run(&mut showcase, &mut cx, 320);
    let halfway = cx.world().clone();
    let at_halfway = balls(&cx);
    run(&mut showcase, &mut cx, 320);
    assert_eq!(balls(&cx), 20, "a ball every half second");
    assert_eq!(rewind(&cx).kept, 10.0);
    hold(&mut showcase, &mut cx, true);
    run(&mut showcase, &mut cx, 320);
    let back = rewind(&cx);
    assert!(back.rewinding);
    assert_eq!(back.kept, 5.0);
    assert_eq!(
        balls(&cx),
        at_halfway,
        "the balls fired since are back in the cannon"
    );
    let places = |world: &World| {
        let mut places: Vec<_> = world
            .query::<(&Circle, &Transform)>()
            .map(|(_, at)| at.translation.to_array())
            .collect();
        places.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        places
    };
    assert_eq!(
        places(cx.world()),
        places(&halfway),
        "each ball where it was"
    );
    run(&mut showcase, &mut cx, 400);
    assert_eq!(balls(&cx), 0, "back to the start and held still there");
    assert!(!rewind(&cx).rewinding);
    hold(&mut showcase, &mut cx, false);
    run(&mut showcase, &mut cx, 64);
    assert_eq!(balls(&cx), 2, "forward again from the start");
}

/// The artillery scene's shells carve craters out of its hills as they land, none piling up, and
/// crates fall into the holes.
#[test]
fn the_artillery_scenes_shells_carve_craters() {
    use gg_engine::{Circle, Entity, Name, TileMap};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("artillery.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let solid = |map: &TileMap| {
        map.tiles
            .iter()
            .map(|row| row.chars().filter(|&tile| tile != ' ').count())
            .sum::<usize>()
    };
    let maps: Vec<_> = cx
        .world()
        .query::<(Entity, &TileMap)>()
        .map(|(entity, map)| (entity, solid(map)))
        .collect();
    let crates: Vec<_> = cx
        .world()
        .query::<(Entity, &Name, &Transform)>()
        .filter(|(_, name, _)| name.0.starts_with("Crate"))
        .map(|(entity, _, at)| (entity, at.translation.y))
        .collect();
    let frame = Duration::from_millis(16);
    for number in 0..64 * 30 {
        cx.tick_with(&mut showcase.ticks, Tick { number });
        showcase.update(&mut cx, frame);
    }
    let world = cx.world();
    let mut carved = 0;
    for (entity, before) in maps {
        let after = solid(world.get::<TileMap>(entity).expect("the map remains"));
        carved += before.checked_sub(after).expect("no tiles added");
    }
    assert!(carved > 500, "{carved} tiles carved");
    let shells = world.query::<&Circle>().count();
    assert!(
        shells <= 8,
        "{shells} shells and flashes: each goes as it lands"
    );
    let mut fell = false;
    for (entity, before) in crates {
        let after = world.get::<Transform>(entity).expect("the crate remains");
        fell |= after.translation.y < before - 0.5;
    }
    assert!(fell, "no crate fell by half a unit");
}

/// The fortress scene's tile rules burn the fort's wood to char and that to ash, and the dam's water
/// cools the lava to obsidian, the same way in every run.
#[test]
fn the_fortress_scenes_rules_burn_and_cool() {
    use gg_engine::TileMap;

    let run = || {
        let (mut cx, mut showcase) = loaded();
        let scene = dir().join("scenes").join("fortress.ron");
        cx.load_scene_file(&scene).expect("the scene loads");
        let count = |cx: &Context, tile: char| {
            let mut maps = cx.world().query::<&TileMap>();
            let map = maps.next().expect("a map");
            map.tiles
                .iter()
                .map(|row| row.matches(tile).count())
                .sum::<usize>()
        };
        let wood = count(&cx, 'w');
        let frame = Duration::from_millis(16);
        let (mut burning, mut charred) = (0, 0);
        for number in 0..64 * 20 {
            cx.tick_with(&mut showcase.ticks, Tick { number });
            showcase.update(&mut cx, frame);
            burning = burning.max(count(&cx, '^'));
            charred = charred.max(count(&cx, '&'));
        }
        assert!(burning > 50, "{burning} tiles burned at once at most");
        assert!(
            charred > 50,
            "{charred} tiles stood charred at once at most"
        );
        let left = count(&cx, 'w');
        assert!(left * 2 < wood, "{left} of {wood} wooden tiles left");
        assert!(count(&cx, 'o') > 5, "lava cooled to obsidian");
        assert!(count(&cx, '.') > 100, "ash");
        let mut maps = cx.world().query::<&TileMap>();
        maps.next().expect("a map").tiles.clone()
    };
    assert_eq!(run(), run(), "the same in every run");
}

/// The scout scene's scouts walk their routes under the fog, exploring the tiles round them as they
/// go and none past their sight, and the foes they pass are on explored tiles.
#[test]
fn the_scout_scenes_scouts_explore_their_routes() {
    use gg_engine::{FogOfWar, Name, Sight, TileMap};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("scout.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let ground = named(world, "Ground");
    let explored = |world: &World| {
        let fog = world.get::<FogOfWar>(ground).expect("fogged");
        let rows = fog.explored.iter();
        rows.map(|row| row.chars().filter(|&c| c == gg_engine::EXPLORED).count())
            .sum::<usize>()
    };
    assert_eq!(explored(world), 0, "nothing explored before the first tick");
    let scouts = ["Scout 1", "Scout 2", "Scout 3"].map(|name| named(world, name));
    let starts = scouts.map(|scout| world.get::<Transform>(scout).expect("placed").translation);
    for number in 0..1800 {
        showcase.tick(world, Tick { number });
    }
    let fog = world.get::<FogOfWar>(ground).expect("fogged").clone();
    assert_eq!(fog.explored.len(), 30);
    assert!(fog.explored.iter().all(|row| row.len() == 48));
    let count = explored(world);
    assert!((400..48 * 30).contains(&count), "{count} tiles explored");
    for (scout, start) in scouts.into_iter().zip(starts) {
        let at = world.get::<Transform>(scout).expect("placed").translation;
        assert!(
            at.distance(start) > 4.0,
            "{scout:?} walked from {start} to {at}"
        );
        let tile = TileMap::tile_at(at.as_vec3().truncate()).expect("on the map");
        assert!(
            fog.is_explored(tile.x, tile.y),
            "a scout's tile is explored"
        );
        let radius = world.get::<Sight>(scout).expect("sees").radius;
        assert!(radius > 0.0);
    }
    for foe in ["Foe 1", "Foe 9"] {
        let at = world
            .get::<Transform>(named(world, foe))
            .expect("placed")
            .translation;
        let tile = TileMap::tile_at(at.as_vec3().truncate()).expect("on the map");
        assert!(fog.is_explored(tile.x, tile.y), "{foe} at {at} was seen");
    }
}

/// The talk scene's hero talks to Mira by keys: the line types out, a press shows it whole, the
/// next goes on, and her shop's choices sell a potion and refuse a sword the purse can't pay for.
///
/// The line and its choices show in `ui/dialogue.ui`, and the first choice takes the focus.
#[test]
fn the_talk_scenes_hero_shops_at_miras_stall_by_keys() {
    use gg_engine::Name;

    let (mut cx, mut showcase) = loaded();
    let ui = showcase.assets.as_ref().expect("loaded").dialogue;
    let scene = dir().join("scenes").join("talk.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let mut found = world.query::<(gg_engine::Entity, &Name)>();
    let hero = found
        .find(|(_, named)| named.0 == "Hero")
        .expect("a hero")
        .0;
    // Beside the stall, Mira across it.
    let beside = &mut world
        .get_mut::<Transform>(hero)
        .expect("placed")
        .translation;
    *beside = DVec3::new(18.0, -5.35, 0.2);
    let frame = Duration::from_millis(16);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        for tick in ticks.by_ref().take(count) {
            cx.tick_with(&mut showcase.ticks, tick);
            showcase.update(cx, frame);
        }
    };
    let press = |showcase: &mut Game, cx: &mut Context, key: Key| {
        for pressed in [true, false] {
            let event = Event::Key {
                key,
                pressed,
                repeat: false,
            };
            let _ = showcase.event(cx, &event);
        }
    };
    let field = |cx: &Context, name: &str| {
        let value = cx.world().get_field(hero, "Talker", name);
        value.unwrap_or_else(|error| panic!("Talker.{name}: {error:#}"))
    };
    let text = |value: Value| match value {
        Value::String(text) => text,
        other => panic!("{other:?}"),
    };

    run(&mut showcase, &mut cx, 4);
    press(&mut showcase, &mut cx, Key::KeyE);
    run(&mut showcase, &mut cx, 9);
    assert_eq!(text(field(&cx, "line")), "start");
    assert_eq!(
        field(&cx, "shown"),
        Value::F64(5.0),
        "40 a second, for 8 ticks"
    );
    assert_eq!(
        ui.rect(&mut cx, "choice_prompts"),
        None,
        "choice prompts wait for choices"
    );
    press(&mut showcase, &mut cx, Key::Space);
    run(&mut showcase, &mut cx, 1);
    let whole = "Welcome to my stall, traveller! Everything here came in on this morning's cart, \
                 fresh from the coast.";
    assert_eq!(
        field(&cx, "shown"),
        Value::F64(whole.len() as f64),
        "shown whole"
    );
    press(&mut showcase, &mut cx, Key::Space);
    run(&mut showcase, &mut cx, 96);
    assert_eq!(text(field(&cx, "line")), "menu");
    assert_eq!(field(&cx, "choosing"), Value::Bool(true));
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("choice:potion"));
    for name in ["prompt_move", "prompt_confirm"] {
        let shown = ui.rect(&mut cx, name);
        assert!(
            shown.is_some_and(|rect| rect.size.x > 0.0 && rect.size.y > 0.0),
            "{name} shows while choosing: {shown:?}"
        );
    }
    press(&mut showcase, &mut cx, Key::KeyS);
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("choice:sword"));
    press(&mut showcase, &mut cx, Key::KeyW);
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("choice:potion"));

    press(&mut showcase, &mut cx, Key::Enter);
    run(&mut showcase, &mut cx, 2);
    assert_eq!(text(field(&cx, "line")), "potion");
    assert_eq!(field(&cx, "gold"), Value::F64(20.0));
    assert_eq!(field(&cx, "potions"), Value::F64(1.0));
    for _ in 0..2 {
        press(&mut showcase, &mut cx, Key::Space);
        run(&mut showcase, &mut cx, 2);
    }
    run(&mut showcase, &mut cx, 96);
    assert_eq!(field(&cx, "choosing"), Value::Bool(true), "the menu again");
    press(&mut showcase, &mut cx, Key::ArrowDown);
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("choice:sword"));
    press(&mut showcase, &mut cx, Key::Enter);
    run(&mut showcase, &mut cx, 2);
    assert_eq!(text(field(&cx, "line")), "poor", "25 gold for a sword");
    assert_eq!(field(&cx, "gold"), Value::F64(20.0));
    assert_eq!(field(&cx, "sword"), Value::Bool(false));
}

/// Only the maze draws its navmesh: the chase and the swarm play without its lines.
#[test]
fn only_the_maze_draws_its_navmesh() {
    let (mut cx, mut showcase) = loaded();
    for (stem, drawn) in [("navigation", true), ("paths", false), ("swarm", false)] {
        cx.world_mut().clear();
        let scene = dir().join("scenes").join(format!("{stem}.ron"));
        cx.load_scene_file(&scene).expect("the scene loads");
        showcase.update(&mut cx, Duration::from_millis(16));
        assert_eq!(cx.navmesh_shown(), drawn, "{stem}");
    }
}

/// The navigation scene bakes its navmesh, and its agents walk their tours round each other.
///
/// Tour sends each agent on to its stops in turn, as it arrives at each. The platform up the ramp
/// is among the stops.
#[test]
fn the_navigation_scenes_agents_walk_their_tours() {
    use gg_engine::{NavAgent, Navigation};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("navigation.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let world = cx.world_mut();
    let touring: Vec<gg_engine::Entity> = world.entities(Some("Tour")).expect("declared").collect();
    assert_eq!(touring.len(), 12);
    let next = |world: &World, agent| match world.get_field(agent, "Tour", "next") {
        Ok(Value::F64(next)) => next,
        other => panic!("{other:?}"),
    };
    let mut stops = vec![0; touring.len()];
    let mut was: Vec<f64> = touring.iter().map(|&agent| next(world, agent)).collect();
    let mut highest = f32::NEG_INFINITY;
    for number in 0..1920 {
        showcase.tick(world, Tick { number });
        for (i, &agent) in touring.iter().enumerate() {
            let now = next(world, agent);
            if now != was[i] {
                stops[i] += 1;
                was[i] = now;
            }
            let at = world.get::<Transform>(agent).expect("placed").translation;
            highest = highest.max(at.y as f32);
        }
    }
    assert!(world.resource::<Navigation>().is_some(), "baked");
    let walked = touring.iter().filter(|&&agent| {
        let agent = world.get::<NavAgent>(agent).expect("an agent");
        !agent.corners.is_empty()
    });
    assert_eq!(walked.count(), touring.len(), "each has a path");
    // Each agent set off for its first stop, then reached at least two more in thirty seconds.
    assert!(stops.iter().all(|&set| set >= 3), "{stops:?}");
    assert!(highest > 1.9, "up on the platform: {highest}");
}

/// The platforms scene's hero runs by keys up a slope, over the hilltop and down, and stops at a
/// slope too steep to climb. It jumps up through a one-way ledge and lands on it, and drops back
/// through it with down and jump. The crates rest on the ledges they fell onto. The hero rides the
/// lift down to the ground and up again, its picture standing on the plate all the way.
#[test]
fn the_platforms_scenes_hero_climbs_slopes_and_jumps_through_ledges() {
    use gg_engine::{CharacterController2D, Name};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("platforms.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let hero = named(cx.world(), "Hero");
    let frame = Duration::from_millis(16);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        let mut highest = f64::MIN;
        for tick in ticks.by_ref().take(count) {
            cx.tick_with(&mut showcase.ticks, tick);
            showcase.update(cx, frame);
            let at = cx
                .world()
                .get::<Transform>(hero)
                .expect("placed")
                .translation;
            highest = highest.max(at.y);
        }
        highest
    };
    let key = |showcase: &mut Game, cx: &mut Context, key: Key, pressed: bool| {
        let event = Event::Key {
            key,
            pressed,
            repeat: false,
        };
        let _ = showcase.event(cx, &event);
    };
    let at = |cx: &Context| {
        cx.world()
            .get::<Transform>(hero)
            .expect("placed")
            .translation
    };
    let grounded = |cx: &Context| {
        let controller = cx.world().get::<CharacterController2D>(hero);
        controller.expect("a character").grounded
    };
    // Its middle stands 0.6 above what it's on, and a hundredth of its height more.
    let stands = 0.612;

    run(&mut showcase, &mut cx, 16);
    assert!(
        grounded(&cx) && (at(&cx).y - stands).abs() < 0.01,
        "{}",
        at(&cx)
    );
    key(&mut showcase, &mut cx, Key::ArrowRight, true);
    let highest = run(&mut showcase, &mut cx, 320);
    key(&mut showcase, &mut cx, Key::ArrowRight, false);
    run(&mut showcase, &mut cx, 4);
    // A little above where it stands at the crest, where its corner leaves the slope of 45 degrees.
    assert!(
        (highest - (2.0 + stands)).abs() < 0.06,
        "over the hilltop: {highest}"
    );
    let stopped = at(&cx);
    assert!(
        stopped.x > 6.0 && stopped.x < 7.6,
        "at the steep slope: {stopped}"
    );
    assert!(grounded(&cx) && stopped.y < 1.0, "{stopped}");

    let under = &mut cx
        .world_mut()
        .get_mut::<Transform>(hero)
        .expect("placed")
        .translation;
    // Under the ledge, clear of its crates.
    *under = DVec3::new(16.0, stands, 0.2);
    run(&mut showcase, &mut cx, 4);
    key(&mut showcase, &mut cx, Key::Space, true);
    run(&mut showcase, &mut cx, 96);
    key(&mut showcase, &mut cx, Key::Space, false);
    run(&mut showcase, &mut cx, 4);
    let on_ledge = at(&cx);
    assert!(
        grounded(&cx) && (on_ledge.y - (2.2 + stands)).abs() < 0.02,
        "{on_ledge}"
    );

    key(&mut showcase, &mut cx, Key::ArrowDown, true);
    key(&mut showcase, &mut cx, Key::Space, true);
    run(&mut showcase, &mut cx, 2);
    key(&mut showcase, &mut cx, Key::Space, false);
    key(&mut showcase, &mut cx, Key::ArrowDown, false);
    run(&mut showcase, &mut cx, 64);
    let dropped = at(&cx);
    assert!(
        grounded(&cx) && (dropped.y - stands).abs() < 0.02,
        "{dropped}"
    );

    // A crate a tile across rests with its middle half of one above the ledge's top.
    for (name, top) in [("Crate 1", 2.2), ("Crate 2", 2.2), ("Crate 3", 4.4)] {
        let crate_ = named(cx.world(), name);
        let y = cx
            .world()
            .get::<Transform>(crate_)
            .expect("placed")
            .translation
            .y;
        assert!((y - (top + 0.5)).abs() < 0.05, "{name}: {y}");
    }

    let [lift, art] = ["Lift", "Hero art"].map(|name| named(cx.world(), name));
    let place = |cx: &Context, entity| {
        let placed = cx.world().get::<Transform>(entity).expect("placed");
        placed.translation
    };
    // Half the plate's height, then where the hero's middle stands over it.
    let over = 0.15 + stands;
    let on = place(&cx, lift) + DVec3::new(0.0, over, 0.15);
    (cx.world_mut().get_mut::<Transform>(hero))
        .expect("placed")
        .translation = on;
    run(&mut showcase, &mut cx, 16);
    let pictured = place(&cx, art).y;
    let mut lowest = f64::MAX;
    for _ in 0..64 * 7 {
        run(&mut showcase, &mut cx, 1);
        let plate = place(&cx, lift).y;
        lowest = lowest.min(plate);
        let (stood, picture) = (at(&cx).y - plate, place(&cx, art).y);
        assert!((stood - over).abs() < 0.05, "{stood} over the plate");
        assert!(
            (picture - pictured).abs() < 0.01,
            "its picture sank by {} with the plate at {plate}",
            pictured - picture
        );
    }
    assert!(lowest < 0.31, "the lift went down to {lowest}");
}

/// The bullets scene's boss fills the arena with hundreds of bullets, and its aimed fans hit the
/// ship. The ship, firing by Space, hits the boss. Each count shows on its label.
#[test]
fn the_bullets_scenes_boss_and_ship_trade_hits() {
    use gg_engine::{Bullet2D, Name};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("bullets.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let ship = named(cx.world(), "Ship");
    let boss = named(cx.world(), "Boss");
    let frame = Duration::from_millis(16);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        let mut most = 0;
        for tick in ticks.by_ref().take(count) {
            cx.tick_with(&mut showcase.ticks, tick);
            showcase.update(cx, frame);
            most = most.max(cx.world().query::<&Bullet2D>().count());
        }
        most
    };
    let hits = |cx: &Context, entity| match cx.world().get_field(entity, "Tally", "hits") {
        Ok(Value::F64(hits)) => hits,
        other => panic!("{other:?}"),
    };

    let most = run(&mut showcase, &mut cx, 640);
    assert!(most > 500, "{most} bullets at most");
    let taken = hits(&cx, ship);
    assert!(taken > 0.0, "the aimed fans hit the ship");
    assert_eq!(hits(&cx, boss), 0.0);
    let event = Event::Key {
        key: Key::Space,
        pressed: true,
        repeat: false,
    };
    let _ = showcase.event(&mut cx, &event);
    // A whole sweep of the boss across the ship's line of fire.
    run(&mut showcase, &mut cx, 576);
    let struck = hits(&cx, boss);
    assert!(struck > 50.0, "the ship's shots hit the boss: {struck}");
    let label = |cx: &Context, text: &str| {
        let mut texts = cx.world().query::<&gg_engine::Text>();
        texts.any(|label| label.text.starts_with(text))
    };
    assert!(label(&cx, &format!("HITS {struck}")));
    // The census counts them partway through a tick, so it may be a volley behind.
    let mut texts = cx.world().query::<&gg_engine::Text>();
    let flying = texts.find_map(|label| label.text.parse::<usize>().ok());
    assert!(
        flying.is_some_and(|flying| flying > 100),
        "{flying:?} bullets"
    );
}

/// The platforms scene's parallax legend gives each layer's scroll as its `Parallax` has it.
#[test]
fn the_parallax_layers_scroll_as_their_legend_says() {
    use gg_engine::{Name, Parallax, Text};

    let (mut cx, _showcase) = loaded();
    let scene = dir().join("scenes").join("platforms.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let legend: Vec<String> = (cx.world().query::<&Text>())
        .map(|text| text.text.clone())
        .collect();
    for (layer, shown) in [
        ("Sky", "Sky  0"),
        ("Mountains", "Mountains  0.1"),
        ("Clouds", "Clouds  0.25"),
        ("Hills", "Hills  0.4"),
        ("Trees", "Trees  0.7"),
        ("Foreground", "Foreground  1.4"),
    ] {
        let parallax = cx.world().get::<Parallax>(named(cx.world(), layer));
        let scroll = parallax.expect("a layer").scroll.x;
        assert_eq!(format!("{layer}  {scroll}"), shown);
        assert!(legend.iter().any(|text| text == shown), "{shown}");
    }
}

/// The hitboxes scene's rival walks in and swings. A punch by Space lands once, takes 6 from the
/// rival's health, and holds both fighters in hit-stop.
#[test]
fn the_hitboxes_scenes_fighters_trade_blows() {
    use gg_engine::{Hitboxes, Name};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("hitboxes.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let (player, rival) = (named(cx.world(), "Player"), named(cx.world(), "Rival"));
    let frame = Duration::from_millis(16);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        for tick in ticks.by_ref().take(count) {
            cx.tick_with(&mut showcase.ticks, tick);
            showcase.update(cx, frame);
        }
    };
    let health = |cx: &Context, entity| match cx.world().get_field(entity, "Fighter", "health") {
        Ok(Value::F64(health)) => health,
        other => panic!("{other:?}"),
    };
    let space = |showcase: &mut Game, cx: &mut Context, pressed: bool| {
        let event = Event::Key {
            key: Key::Space,
            pressed,
            repeat: false,
        };
        let _ = showcase.event(cx, &event);
    };

    run(&mut showcase, &mut cx, 100);
    let x = |cx: &Context, entity| {
        let at = cx.world().get::<Transform>(entity).expect("placed");
        at.translation.x
    };
    let apart = x(&cx, rival) - x(&cx, player);
    assert!(apart < 2.0, "the rival walked in: {apart}");
    space(&mut showcase, &mut cx, true);
    run(&mut showcase, &mut cx, 1);
    space(&mut showcase, &mut cx, false);
    let mut stopped = false;
    for _ in 0..30 {
        run(&mut showcase, &mut cx, 1);
        let stop = |entity| cx.world().get::<Hitboxes>(entity).expect("a fighter").stop;
        stopped |= stop(player) > 0 && stop(rival) > 0;
    }
    assert!(stopped, "both held in hit-stop");
    assert_eq!(health(&cx, rival), 94.0, "one hit for one punch");
    let label = |cx: &Context, text: &str| {
        let mut texts = cx.world().query::<&gg_engine::Text>();
        texts.any(|label| label.text == text)
    };
    assert!(label(&cx, "CPU  94"));
    run(&mut showcase, &mut cx, 320);
    assert!(health(&cx, player) < 100.0, "the rival hits back");
}

/// The isometric scene's camera sees the ground as the cooker bakes its sprites, everything that
/// stands is a billboard of its sheets, lit but for the fire, and the walkers walk their rounds,
/// facing the way they go, as the lamp circles.
#[test]
fn the_iso_scenes_islanders_walk_and_its_props_stand_lit_as_they_were_baked() {
    use gg_engine::cook::Bake;
    use gg_engine::{Billboard, Name, SheetClip, Sprite};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("iso.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let camera = named(cx.world(), "Camera");
    let seen = cx
        .world()
        .get::<Transform>(camera)
        .expect("placed")
        .rotation;
    assert!(
        seen.abs_diff_eq(Bake::default().camera(), 1e-6),
        "{seen} isn't the bake's camera"
    );
    let stands: Vec<(String, Sprite, Billboard)> =
        (cx.world().query::<(&Name, &Sprite, &Billboard)>())
            .map(|(name, sprite, billboard)| (name.0.clone(), *sprite, *billboard))
            .collect();
    assert!(stands.len() > 25, "{}", stands.len());
    for (name, sprite, billboard) in &stands {
        let fire = name == "Campfire";
        let mapped = sprite.normal_map.is_some() && sprite.surface_map.is_some();
        assert!(sprite.lit != fire && mapped != fire, "{name}");
        assert!(billboard.pivot.y <= 0.0, "{name}: {}", billboard.pivot);
    }
    let (farmer, orbit) = (named(cx.world(), "Farmer"), named(cx.world(), "Orbit"));
    let at = |cx: &Context| {
        let placed = cx.world().get::<Transform>(farmer).expect("placed");
        placed.translation
    };
    let turn = |cx: &Context| cx.world().get::<Transform>(orbit).expect("placed").rotation;
    let (from, turn_before) = (at(&cx), turn(&cx));
    let frame = Duration::from_millis(16);
    for number in 0..60 {
        cx.tick_with(&mut showcase.ticks, Tick { number });
        showcase.update(&mut cx, frame);
    }
    assert!(at(&cx).distance(from) > 0.4, "the farmer walks");
    let clip = cx.world().get::<SheetClip>(farmer).expect("a clip");
    assert_eq!(clip.name, "farmer/walk");
    assert!(
        !turn(&cx).abs_diff_eq(turn_before, 1e-3),
        "the lamp circled"
    );
}

/// The diorama's people are cut, lit pixel art that casts shadows, under a low sun's shadows and a tilt-shift, and its
/// traveler walks the road smoothly, seen from the side.
#[test]
fn the_dioramas_pixel_art_stands_cut_and_lit_under_a_tilt_shift() {
    use gg_engine::{Billboard, Environment, Light, LightKind, Name, Sampler, SheetClip, Sprite};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("diorama.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let environment = (cx.world().query::<&Environment>().next()).expect("an environment");
    let field = environment.depth_of_field.expect("a depth of field");
    assert!(field.tilt_shift.is_some(), "a tilt-shift");
    let lights: Vec<Light> = cx.world().query::<&Light>().copied().collect();
    let sun = (lights.iter()).find(|light| light.kind == LightKind::Directional);
    assert!(sun.is_some_and(|sun| sun.shadows), "a sun casting shadows");
    let people: Vec<(String, Sprite)> = (cx.world().query::<(&Name, &Sprite, &Billboard)>())
        .map(|(name, sprite, _)| (name.0.clone(), *sprite))
        .collect();
    // Three who stand, and three who walk.
    assert_eq!(people.len(), 6, "{people:?}");
    for (name, sprite) in &people {
        assert!(sprite.lit && !sprite.snap, "{name}");
        assert_eq!(sprite.cutoff, Some(0.5), "{name}");
        assert_eq!(sprite.sampler, Sampler::NearestClamp, "{name}");
    }
    let named = |cx: &Context, wanted: &str| {
        let mut found = cx.world().query::<(gg_engine::Entity, &Name)>();
        (found.find(|(_, name)| name.0 == wanted))
            .expect("one of that name")
            .0
    };
    let traveler = named(&cx, "Traveler");
    let at = |cx: &Context| {
        let placed = cx.world().get::<Transform>(traveler).expect("placed");
        let sprite = cx.world().get::<Sprite>(traveler).expect("a sprite");
        (placed.translation, sprite.rect[0].x)
    };
    let (start, _) = at(&cx);
    let frame = Duration::from_millis(16);
    let mut cells = HashSet::new();
    for number in 0..60 {
        cx.tick_with(&mut showcase.ticks, Tick { number });
        showcase.update(&mut cx, frame);
        cells.insert(at(&cx).1.to_bits());
    }
    let (end, _) = at(&cx);
    assert!(end.x > start.x + 0.5, "{start} to {end}: it walked east");
    let off_the_road = (end - start).with_x(0.0).length();
    assert!(off_the_road < 1e-5, "{start} to {end}: along the road");
    assert!(cells.len() >= 3, "it stepped");
    // He walks to the right, and the innkeeper toward the viewer.
    let shown = [traveler, named(&cx, "Innkeeper")].map(|walker| {
        let clip = cx.world().get::<SheetClip>(walker).expect("a clip");
        (clip.name.clone(), clip.direction)
    });
    let walks = [("traveler/walk", 0), ("maid/walk", 3)];
    assert_eq!(shown, walks.map(|(clip, row)| (clip.to_owned(), row)));
}

/// The caves scene's miner, a billion tiles out, digs a hole under its feet and falls into it,
/// then places a torch that lights the hole. It goes off until the hole's chunk is dropped, and
/// finds the hole and the torch still there as it comes back. The chunks made stay bounded, and two
/// runs end alike.
#[test]
fn the_caves_scenes_holes_stay_dug_as_their_chunks_go_and_come() {
    use gg_engine::{CharacterController2D, Name, TileChunks, TileWorld, world_tile};

    let run = || {
        let (mut cx, mut showcase) = loaded();
        let scene = dir().join("scenes").join("caves.ron");
        cx.load_scene_file(&scene).expect("the scene loads");
        let named = |world: &World, name: &str| {
            let mut found = world.query::<(gg_engine::Entity, &Name)>();
            found.find(|(_, named)| named.0 == name).expect("named").0
        };
        let miner = named(cx.world(), "Miner");
        let frame = Duration::from_millis(16);
        let mut ticks = (0..).map(|number| Tick { number });
        let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
            for tick in ticks.by_ref().take(count) {
                cx.tick_with(&mut showcase.ticks, tick);
                showcase.update(cx, frame);
            }
        };
        let button = |showcase: &mut Game, cx: &mut Context, button, pressed| {
            let _ = showcase.event(cx, &Event::MouseButton { button, pressed });
        };
        let at = |cx: &Context| {
            let at = cx
                .world()
                .get::<Transform>(miner)
                .expect("placed")
                .translation;
            Vec2::new(at.x as f32, at.y as f32)
        };
        let put = |cx: &mut Context, at: Vec2| {
            let placed = cx.world_mut().get_mut::<Transform>(miner).expect("placed");
            placed.translation.x = f64::from(at.x);
            placed.translation.y = f64::from(at.y);
        };
        let field = |cx: &Context, name| cx.world().get_field(miner, "Digger", name).ok();

        run(&mut showcase, &mut cx, 90);
        assert_eq!(
            cx.world().query::<&TileWorld>().count(),
            1,
            "a world of tiles"
        );
        let controller = cx.world().get::<CharacterController2D>(miner);
        assert!(controller.expect("a character").grounded, "landed");
        // Its feet are 0.8 under its middle: dig the two tiles below them.
        let stood = at(&cx);
        let below = [1.3, 2.3].map(|down| stood - Vec2::Y * down);
        let open = |tile| matches!(world_tile(cx.world(), tile), Some(' ' | '.'));
        assert!(!below.iter().any(|&tile| open(tile)));
        button(&mut showcase, &mut cx, MouseButton::Left, true);
        for tile in below {
            let _ = showcase.event(&mut cx, &Event::Pointed { at: tile });
            run(&mut showcase, &mut cx, 20);
        }
        button(&mut showcase, &mut cx, MouseButton::Left, false);
        assert_eq!(field(&cx, "dug"), Some(Value::F64(2.0)));
        assert!(
            below
                .iter()
                .all(|&tile| world_tile(cx.world(), tile) == Some('.'))
        );
        let fell = stood.y - at(&cx).y;
        assert!((fell - 2.0).abs() < 0.1, "fell {fell} into the hole");
        // A torch in the hole, where the miner stands.
        let torch = at(&cx);
        let _ = showcase.event(&mut cx, &Event::Pointed { at: torch });
        button(&mut showcase, &mut cx, MouseButton::Right, true);
        run(&mut showcase, &mut cx, 2);
        button(&mut showcase, &mut cx, MouseButton::Right, false);
        assert_eq!(field(&cx, "placed"), Some(Value::F64(1.0)));
        assert_eq!(world_tile(cx.world(), torch), Some('*'));
        run(&mut showcase, &mut cx, 30);
        let chunks = |cx: &Context| {
            let chunks = cx.world().resource::<TileChunks>().expect("made");
            (chunks.len(), chunks.counts())
        };
        let (near, [made, _]) = chunks(&cx);
        assert!(near > 20 && made >= near as u64, "{near} made of {made}");
        // Far off, in the air: the hole's chunk goes, and as many are made there.
        let back = at(&cx);
        put(&mut cx, Vec2::new(100_000.5, back.y + 40.0));
        run(&mut showcase, &mut cx, 4);
        let (far, [_, dropped]) = chunks(&cx);
        assert!(
            far <= near + 20 && dropped >= near as u64,
            "{far}, {dropped} dropped"
        );
        put(&mut cx, back);
        run(&mut showcase, &mut cx, 4);
        // The torch took the hole's lower tile.
        assert_eq!(world_tile(cx.world(), below[0]), Some('.'), "still dug");
        assert_eq!(
            world_tile(cx.world(), torch),
            Some('*'),
            "the torch still there"
        );
        cx.world().hash()
    };
    assert_eq!(run(), run(), "the same in every run");
}

/// The caves' miner aims by a pad's right stick while the player plays by pad: it digs the first
/// tile that's neither open nor a torch the way the stick points from its middle, and a ring shows
/// that tile. A torch goes in the last open tile before it. The way stays as the stick comes to
/// rest. Once the player uses the mouse, the pointer aims again and the ring hides.
#[test]
fn the_caves_miner_digs_where_a_pads_right_stick_points() {
    use gg_engine::{CharacterController2D, Circle, Name, Stick, world_tile};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("caves.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let (miner, ring) = (named(cx.world(), "Miner"), named(cx.world(), "Dig ring"));
    let frame = Duration::from_millis(16);
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
        for tick in ticks.by_ref().take(count) {
            cx.tick_with(&mut showcase.ticks, tick);
            showcase.update(cx, frame);
        }
    };
    // The pad's input reaches the actions alone: this context's player is on the keyboard and
    // mouse, which the layer would give the aim back to.
    let pad = gg_engine::Pad(0);
    let press = |showcase: &mut Game, cx: &mut Context, event: Event<'_>| {
        showcase.actions.event_shared(cx, &event, |_| {});
    };
    let stick = |value| Event::PadStick {
        pad,
        stick: Stick::Right,
        value,
    };
    let trigger = |button, pressed| Event::PadButton {
        pad,
        button,
        pressed,
    };
    let field = |cx: &Context, name| cx.world().get_field(miner, "Digger", name).ok();
    // Where the ring is, while it shows.
    let ringed = |cx: &Context| {
        let shows = cx.world().get::<Circle>(ring).expect("a ring").color.w > 0.5;
        let at = cx
            .world()
            .get::<Transform>(ring)
            .expect("placed")
            .translation;
        shows.then(|| Vec2::new(at.x as f32, at.y as f32))
    };
    let middle = |at: Vec2| at.floor() + Vec2::splat(0.5);

    run(&mut showcase, &mut cx, 90);
    let controller = cx.world().get::<CharacterController2D>(miner);
    assert!(controller.expect("a character").grounded, "landed");
    assert_eq!(ringed(&cx), None, "the pointer aims");
    showcase.commands.push(Command::Aim { stick: true });
    // Down: the tile under its feet, 0.8 under its middle, is the first that isn't open.
    press(&mut showcase, &mut cx, stick(Vec2::new(0.0, -1.0)));
    run(&mut showcase, &mut cx, 1);
    assert_eq!(field(&cx, "stick"), Some(Value::Bool(true)));
    let placed = cx
        .world()
        .get::<Transform>(miner)
        .expect("placed")
        .translation;
    let stood = Vec2::new(placed.x as f32, placed.y as f32);
    let under = middle(stood - Vec2::Y * 1.3);
    assert_eq!(ringed(&cx), Some(under));
    // At rest, the way stays.
    press(&mut showcase, &mut cx, stick(Vec2::ZERO));
    run(&mut showcase, &mut cx, 1);
    assert_eq!(ringed(&cx), Some(under));
    // A torch in the open tile above it, where the miner's feet are, then a dig.
    let feet = under + Vec2::Y;
    for (button, pressed) in [
        (PadButton::LeftTrigger, true),
        (PadButton::LeftTrigger, false),
    ] {
        press(&mut showcase, &mut cx, trigger(button, pressed));
        run(&mut showcase, &mut cx, 1);
    }
    assert_eq!(field(&cx, "placed"), Some(Value::F64(1.0)));
    assert_eq!(world_tile(cx.world(), feet), Some('*'));
    for (button, pressed) in [
        (PadButton::RightTrigger, true),
        (PadButton::RightTrigger, false),
    ] {
        press(&mut showcase, &mut cx, trigger(button, pressed));
        run(&mut showcase, &mut cx, 1);
    }
    assert_eq!(field(&cx, "dug"), Some(Value::F64(1.0)));
    assert_eq!(world_tile(cx.world(), under), Some('.'));
    // The mouse, through the layer.
    let _ = showcase.event(&mut cx, &Event::Pointed { at: stood });
    assert_eq!(queued(&showcase.commands), [Command::Aim { stick: false }]);
    run(&mut showcase, &mut cx, 1);
    assert_eq!(field(&cx, "stick"), Some(Value::Bool(false)));
    assert_eq!(ringed(&cx), None, "the pointer aims again");
}

/// The building scene's builder plans the tool `Talk` picks where the pointer is, colonists build
/// it, and `Place` takes down what a drag covers.
///
/// - Walls are planned along a line as `Dig` is released, the way the pointer went farther. Ghosts
///   show the line: green where a wall fits and red over one already planned.
/// - A door goes between two walls, and turns to them, as it's pressed. Planned on a wall's
///   blueprint, it takes the wall's place.
/// - Floors are planned over a rectangle, under the walls too.
/// - A bed turned a quarter is planned whole, two tiles across, on open ground. Its ghost is red
///   over the cabin's bed and green where it fits, and the other ghosts hide.
/// - Colonists haul each blueprint's materials from the piles and build it. What's built is what
///   the builder once placed at once, and the piles are short by what it cost.
/// - A dragged `Place` takes down a layer of each tile: the bed once, the door and walls, and the
///   floors with no wall over them. Each comes back as its materials, piled on its tile.
/// - A frame taken down gives back what was brought to it.
#[test]
fn the_building_scenes_blueprints_are_built_and_take_downs_refund() {
    use gg_engine::{
        Entity, Name, Sprite, Stock, Text, Worker, footprints_on, world_floor, world_tile,
    };

    const STONE: u32 = 1;
    const WOOD: u32 = 2;
    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("building.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    clear_site(cx.world_mut());
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let [ground, bed_ghost, turned_ghost, builder, hint] =
        ["Ground", "Ghost bed", "Ghost bed_1", "Builder", "Hint"]
            .map(|name| named(cx.world(), name));
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context| {
        let tick = ticks.next().expect("ticks without end");
        cx.tick_with(&mut showcase.ticks, tick);
    };
    let hand = |showcase: &mut Game, cx: &mut Context, event: Event| {
        let _ = showcase.event(cx, &event);
    };
    let left = |pressed| Event::MouseButton {
        button: MouseButton::Left,
        pressed,
    };
    let right = |pressed| Event::MouseButton {
        button: MouseButton::Right,
        pressed,
    };
    let key = |key, pressed| Event::Key {
        key,
        pressed,
        repeat: false,
    };
    let middle = |[column, row]: [i32; 2]| Vec2::new(column as f32 + 0.5, -row as f32 - 0.5);
    let point = |showcase: &mut Game, cx: &mut Context, at| {
        let _ = showcase.event(cx, &Event::Pointed { at: middle(at) });
    };
    let tile = |cx: &Context, at| world_tile(cx.world(), middle(at));
    let floor = |cx: &Context, at| world_floor(cx.world(), middle(at).as_dvec2());
    let color = |cx: &Context, ghost| cx.world().get::<Sprite>(ghost).expect("a sprite").color;
    let field = |cx: &Context, name| cx.world().get_field(builder, "Builder", name).ok();
    let [fits, misfits] = [[0.55, 1.0, 0.55, 0.6], [1.0, 0.35, 0.3, 0.6]].map(Vec4::from_array);
    let tile_of = |world: &World, entity| {
        let at = world.get::<Transform>(entity).expect("placed").translation;
        [at.x.floor() as i32, (-at.y).floor() as i32]
    };
    // The run's ghosts shown, by tile, and their colors.
    let ghosts = |cx: &Context| -> Vec<([i32; 2], Vec4)> {
        let world = cx.world();
        let mut shown: Vec<([i32; 2], Vec4)> = (world.entities(Some("BuildGhost")))
            .expect("a type")
            .filter_map(|ghost| {
                let color = world.get::<Sprite>(ghost)?.color;
                (color.w > 0.0).then_some((tile_of(world, ghost), color))
            })
            .collect();
        shown.sort_by_key(|&(tile, _)| tile);
        shown
    };
    // The blueprints: each one's tile, what it plans and its entity, by tile.
    let plans = |cx: &Context| -> Vec<([i32; 2], String, Entity)> {
        let world = cx.world();
        let found = world.entities(Some("Blueprint")).expect("a type");
        let mut plans: Vec<_> = found
            .map(|plan| {
                let text = |name| match world.get_field(plan, "Blueprint", name) {
                    Ok(Value::String(text)) => text,
                    other => panic!("{other:?}"),
                };
                let planned = match text("layer").as_str() {
                    "building" => text("prefab"),
                    _ => text("symbol"),
                };
                (tile_of(world, plan), planned, plan)
            })
            .collect();
        plans.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        plans
    };
    let planned = |cx: &Context| -> Vec<([i32; 2], String)> {
        plans(cx)
            .into_iter()
            .map(|(at, what, _)| (at, what))
            .collect()
    };
    // The piles, by tile and kind: each its count.
    let piles = |cx: &Context| -> Vec<([i32; 2], u32, u32)> {
        let world = cx.world();
        let plans: Vec<Entity> = plans(cx).into_iter().map(|(.., plan)| plan).collect();
        let mut piles: Vec<_> = (world.query::<(Entity, &Stock)>())
            .filter(|(entity, _)| !plans.contains(entity))
            .map(|(entity, stock)| (tile_of(world, entity), stock.kind, stock.count))
            .collect();
        piles.sort_unstable();
        piles
    };
    let piled = |cx: &Context, kind: u32| -> u32 {
        let piles = piles(cx).into_iter().filter(|&(_, of, _)| of == kind);
        piles.map(|(.., count)| count).sum()
    };
    let pile_at = |cx: &Context, at: [i32; 2], kind: u32| -> u32 {
        let found = piles(cx)
            .into_iter()
            .find(|&(on, of, _)| on == at && of == kind);
        found.map_or(0, |(.., count)| count)
    };
    let next_tool =
        |showcase: &mut Game, cx: &mut Context, run: &mut dyn FnMut(&mut Game, &mut Context)| {
            hand(showcase, cx, key(Key::KeyE, true));
            run(showcase, cx);
            hand(showcase, cx, key(Key::KeyE, false));
        };
    // A drag of `button` from tile `from` to tile `to`, held a tick at each.
    let drag = |showcase: &mut Game,
                cx: &mut Context,
                run: &mut dyn FnMut(&mut Game, &mut Context),
                button: fn(bool) -> Event<'static>,
                from,
                to| {
        point(showcase, cx, from);
        hand(showcase, cx, button(true));
        run(showcase, cx);
        point(showcase, cx, to);
        run(showcase, cx);
        let shown = ghosts(cx);
        hand(showcase, cx, button(false));
        run(showcase, cx);
        shown
    };
    // Ticks until `until` holds, at most `most` ticks.
    let wait = |showcase: &mut Game,
                cx: &mut Context,
                run: &mut dyn FnMut(&mut Game, &mut Context),
                most,
                until: &dyn Fn(&Context) -> bool| {
        for _ in 0..most {
            run(showcase, cx);
            if until(cx) {
                return;
            }
        }
        panic!("not so after {most} ticks");
    };

    run(&mut showcase, &mut cx);
    let said = &cx.world().get::<Text>(hint).expect("a text").text;
    assert!(said.starts_with("Building: stone wall, 2 stone."), "{said}");
    assert_eq!([piled(&cx, STONE), piled(&cx, WOOD)], [40, 40]);
    // A line of walls, across because the pointer went farther across than down.
    let line = drag(&mut showcase, &mut cx, &mut run, left, [10, 14], [12, 15]);
    let row = |cx: &Context| [10, 11, 12].map(|column| tile(cx, [column, 14]));
    assert_eq!(line, [([10, 14], fits), ([11, 14], fits), ([12, 14], fits)]);
    assert_eq!(row(&cx), [Some(' '); 3], "planned, not built");
    let wall = |at| (at, "#".to_owned());
    assert_eq!(
        planned(&cx),
        [wall([10, 14]), wall([11, 14]), wall([12, 14])]
    );
    // Down column 14, and over the line's first two walls, whose blueprints stay as they are.
    let down = drag(&mut showcase, &mut cx, &mut run, left, [14, 14], [15, 16]);
    assert_eq!(down.len(), 3);
    assert!(
        down.iter()
            .all(|&([column, _], color)| column == 14 && color == fits)
    );
    let over = drag(&mut showcase, &mut cx, &mut run, left, [9, 14], [11, 14]);
    assert_eq!(
        over,
        [([9, 14], fits), ([10, 14], misfits), ([11, 14], misfits)]
    );
    assert_eq!(field(&cx, "placed"), Some(Value::F64(7.0)));
    // A door in place of the middle wall's blueprint, turned to the walls either side.
    next_tool(&mut showcase, &mut cx, &mut run);
    point(&mut showcase, &mut cx, [11, 14]);
    hand(&mut showcase, &mut cx, left(true));
    run(&mut showcase, &mut cx);
    hand(&mut showcase, &mut cx, left(false));
    run(&mut showcase, &mut cx);
    let middles = planned(&cx).into_iter().filter(|(at, _)| *at == [11, 14]);
    assert_eq!(middles.collect::<Vec<_>>(), [([11, 14], "D".to_owned())]);
    // Plank floors over a rectangle, under the walls too.
    next_tool(&mut showcase, &mut cx, &mut run);
    let rectangle = drag(&mut showcase, &mut cx, &mut run, left, [12, 16], [10, 14]);
    assert_eq!(rectangle.len(), 9);
    let floors = planned(&cx).into_iter().filter(|(_, what)| what == "p");
    assert_eq!(floors.count(), 9);
    assert_eq!(field(&cx, "placed"), Some(Value::F64(17.0)));
    // Paving, then the bed, turned a quarter.
    for _ in 0..2 {
        next_tool(&mut showcase, &mut cx, &mut run);
    }
    hand(&mut showcase, &mut cx, key(Key::KeyQ, true));
    run(&mut showcase, &mut cx);
    hand(&mut showcase, &mut cx, key(Key::KeyQ, false));
    let said = &cx.world().get::<Text>(hint).expect("a text").text;
    assert!(
        said.starts_with("Building: bed, turned a quarter, 4 wood."),
        "{said}"
    );
    point(&mut showcase, &mut cx, [3, 4]);
    run(&mut showcase, &mut cx);
    assert_eq!(color(&cx, turned_ghost), misfits, "on the cabin's bed");
    assert_eq!(color(&cx, bed_ghost).w, 0.0, "the others hide");
    assert!(ghosts(&cx).is_empty());
    point(&mut showcase, &mut cx, [15, 15]);
    run(&mut showcase, &mut cx);
    assert_eq!(color(&cx, turned_ghost), fits);
    hand(&mut showcase, &mut cx, left(true));
    run(&mut showcase, &mut cx);
    hand(&mut showcase, &mut cx, left(false));
    run(&mut showcase, &mut cx);
    let standing = |cx: &Context| -> Vec<([i64; 2], [u32; 2], bool)> {
        let standing = footprints_on(cx.world(), ground);
        let each = |(_, at, footprint): (_, _, gg_engine::Footprint)| {
            (at, [footprint.columns, footprint.rows], footprint.solid)
        };
        standing.map(each).collect()
    };
    assert_eq!(
        standing(&cx).len(),
        4,
        "the scene's three and the bed's blueprint"
    );
    assert!(
        standing(&cx).contains(&([15, 15], [2, 1], false)),
        "two tiles across, walked through until it's built"
    );
    assert_eq!(color(&cx, turned_ghost), misfits, "on the bed it planned");
    // The colonists haul and build: what's built is what was planned, and the piles are short by
    // its cost: 6 walls of 2 stone, and a door of 2 wood, 9 floors of 1 and a bed of 4.
    let carried = |cx: &Context| cx.world().query::<&Worker>().any(|worker| worker.load > 0);
    wait(&mut showcase, &mut cx, &mut run, 2000, &carried);
    wait(&mut showcase, &mut cx, &mut run, 12_000, &|cx| {
        plans(cx).is_empty()
    });
    assert_eq!(row(&cx), [Some('#'), Some('D'), Some('#')]);
    assert_eq!([14, 15, 16].map(|row| tile(&cx, [14, row])), [Some('#'); 3]);
    assert_eq!(tile(&cx, [9, 14]), Some('#'));
    let floors = [10, 11, 12].map(|column| [14, 15, 16].map(|row| floor(&cx, [column, row])));
    assert_eq!(floors, [[Some('p'); 3]; 3]);
    assert!(
        standing(&cx).contains(&([15, 15], [2, 1], true)),
        "the bed, solid once built"
    );
    assert_eq!(standing(&cx).len(), 4);
    assert_eq!([piled(&cx, STONE), piled(&cx, WOOD)], [40 - 12, 40 - 15]);
    let busy = cx
        .world()
        .query::<&Worker>()
        .filter(|worker| worker.job.is_some());
    assert_eq!(busy.count(), 0, "nothing left to do");
    // A drag takes down a layer of each tile: the bed once, the door, five walls and the floors
    // under no wall. The wall left of the drag stays, and so do the floors under the walls. Each
    // comes back as its materials on its tile: a wall's 2 stone, the door's 2 wood, a floor's 1
    // and the bed's 4, on its front left tile.
    let taken = drag(&mut showcase, &mut cx, &mut run, right, [10, 14], [16, 16]);
    assert_eq!(taken.len(), 14, "{taken:?}");
    assert!(taken.iter().all(|&(_, color)| color == misfits));
    assert_eq!(standing(&cx).len(), 3);
    assert_eq!(row(&cx), [Some(' '); 3]);
    assert_eq!(
        [floor(&cx, [10, 14]), floor(&cx, [10, 15])],
        [Some('p'), None]
    );
    assert_eq!(tile(&cx, [14, 16]), Some(' '));
    assert_eq!(tile(&cx, [9, 14]), Some('#'), "left of the drag");
    assert_eq!(field(&cx, "placed"), Some(Value::F64(18.0)));
    assert_eq!(field(&cx, "taken"), Some(Value::F64(13.0)));
    assert_eq!(pile_at(&cx, [14, 15], STONE), 2);
    assert_eq!(pile_at(&cx, [11, 16], WOOD), 1);
    assert_eq!(pile_at(&cx, [15, 15], WOOD), 4);
    assert!(pile_at(&cx, [11, 14], WOOD) >= 2, "the door's");
    assert_eq!([piled(&cx, STONE), piled(&cx, WOOD)], [40 - 2, 40 - 3]);
    run(&mut showcase, &mut cx);
    assert!(ghosts(&cx).is_empty(), "the ghosts hide");
    // A wall's frame, its stone brought, taken down before it's built gives its stone back.
    for _ in 0..3 {
        next_tool(&mut showcase, &mut cx, &mut run);
    }
    drag(&mut showcase, &mut cx, &mut run, left, [16, 12], [16, 12]);
    let framed = |cx: &Context| {
        let plans = plans(cx);
        let job = |plan| cx.world().get_field(plan, "Blueprint", "job").ok();
        plans
            .iter()
            .any(|&(.., plan)| matches!(job(plan), Some(Value::Option(Some(_)))))
    };
    wait(&mut showcase, &mut cx, &mut run, 2000, &framed);
    assert_eq!(tile(&cx, [16, 12]), Some(' '), "not yet built");
    drag(&mut showcase, &mut cx, &mut run, right, [16, 12], [16, 12]);
    assert!(plans(&cx).is_empty());
    assert_eq!(pile_at(&cx, [16, 12], STONE), 2, "the stone brought to it");
    assert_eq!(
        piled(&cx, STONE),
        40 - 2,
        "the wall left of the first drag's"
    );
    let jobs = cx.world().query::<&gg_engine::Job>().count();
    assert_eq!(jobs, 0, "its haul and job cancelled");
    wait(&mut showcase, &mut cx, &mut run, 200, &|cx| {
        cx.world()
            .query::<&Worker>()
            .all(|worker| worker.job.is_none())
    });
}

/// In the building scene, four walls and a door the builder plans and colonists build enclose a
/// room, which the tile world roofs. A colonist bringing planks in for a floor passes the door, so
/// it draws open, and once all is built the door is shut.
#[test]
fn the_building_scenes_walls_enclose_a_roofed_room_whose_door_colonists_pass() {
    use gg_engine::{Name, RoomAt, TileWorld, Worker, WorldColony, world_tile};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("building.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    clear_site(cx.world_mut());
    let ground = {
        let mut named = cx.world().query::<(gg_engine::Entity, &Name)>();
        named.find(|(_, name)| name.0 == "Ground").expect("named").0
    };
    let roof = cx.world().get::<TileWorld>(ground).expect("tiles");
    assert!(
        roof.room_roof.is_some() && roof.roofs.is_empty(),
        "rooms roofed, not floors"
    );
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context| {
        cx.tick_with(
            &mut showcase.ticks,
            ticks.next().expect("ticks without end"),
        );
    };
    let middle = |[column, row]: [i32; 2]| Vec2::new(column as f32 + 0.5, -row as f32 - 0.5);
    let point = |showcase: &mut Game, cx: &mut Context, at| {
        let _ = showcase.event(cx, &Event::Pointed { at: middle(at) });
    };
    let left = |pressed| Event::MouseButton {
        button: MouseButton::Left,
        pressed,
    };
    let press = |showcase: &mut Game,
                 cx: &mut Context,
                 run: &mut dyn FnMut(&mut Game, &mut Context),
                 event| {
        let _ = showcase.event(cx, &event);
        run(showcase, cx);
    };
    // A drag with the left button from tile `from` to tile `to`.
    let drag = |showcase: &mut Game,
                cx: &mut Context,
                run: &mut dyn FnMut(&mut Game, &mut Context),
                from,
                to| {
        point(showcase, cx, from);
        press(showcase, cx, run, left(true));
        point(showcase, cx, to);
        run(showcase, cx);
        press(showcase, cx, run, left(false));
    };
    let next_tool =
        |showcase: &mut Game, cx: &mut Context, run: &mut dyn FnMut(&mut Game, &mut Context)| {
            let key = |pressed| Event::Key {
                key: Key::KeyE,
                pressed,
                repeat: false,
            };
            press(showcase, cx, run, key(true));
            press(showcase, cx, run, key(false));
        };
    let planned = |cx: &Context| {
        cx.world()
            .entities(Some("Blueprint"))
            .expect("a type")
            .count()
    };
    run(&mut showcase, &mut cx);
    // Stone walls round columns 10 to 14 of rows 12 to 16, then a door in the front wall.
    for (from, to) in [
        ([10, 12], [14, 12]),
        ([10, 16], [14, 16]),
        ([10, 13], [10, 15]),
        ([14, 13], [14, 15]),
    ] {
        drag(&mut showcase, &mut cx, &mut run, from, to);
    }
    next_tool(&mut showcase, &mut cx, &mut run);
    point(&mut showcase, &mut cx, [12, 16]);
    press(&mut showcase, &mut cx, &mut run, left(true));
    press(&mut showcase, &mut cx, &mut run, left(false));
    assert_eq!(planned(&cx), 16, "15 walls and the door");
    let inside: [i32; 2] = [12, 14];
    let tile = inside.map(i64::from);
    for _ in 0..20_000 {
        run(&mut showcase, &mut cx);
        if planned(&cx) == 0 {
            break;
        }
    }
    assert_eq!(planned(&cx), 0, "all built");
    assert_eq!(world_tile(cx.world(), middle([12, 16])), Some('D'));
    let room = cx.world_mut().room_at(ground, tile);
    assert!(
        matches!(room, Some(RoomAt::Room { tiles: 9, .. })),
        "{room:?}"
    );
    // A plank floor inside: a colonist brings its wood in through the door.
    next_tool(&mut showcase, &mut cx, &mut run);
    drag(&mut showcase, &mut cx, &mut run, inside, inside);
    assert_eq!(planned(&cx), 1);
    let mut passed = Vec::new();
    let mut opened = false;
    for _ in 0..6_000 {
        run(&mut showcase, &mut cx);
        cx.world().doors_passed(ground, &mut passed);
        opened |= passed == [[12, 16]];
        if planned(&cx) == 0 {
            break;
        }
    }
    assert_eq!(planned(&cx), 0, "the floor built");
    assert!(opened, "a colonist passed the door");
    let world = cx.world_mut();
    assert_eq!(
        world.room_at(ground, tile),
        room,
        "the floor leaves the room as it was"
    );
    let busy = world
        .query::<&Worker>()
        .filter(|worker| worker.job.is_some());
    assert_eq!(busy.count(), 0);
    world.doors_passed(ground, &mut passed);
    let standing: Vec<_> = world
        .query::<&gg_engine::Walker>()
        .map(|walker| walker.tile)
        .collect();
    assert!(
        passed.is_empty() || standing.contains(&[12, 16]),
        "shut unless one stands in it: {passed:?}"
    );
}

/// The fields scene: the stove warms the stone room and fills it with smoke, the colonist's
/// errands open the door, which lets the warmth out, and a wall taken down vents the room.
#[test]
fn the_fields_scenes_stove_warms_its_room_and_an_opening_lets_it_out() {
    use gg_engine::{FieldKind, Name, RoomAt, Text, WorldColony, WorldFields};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("fields.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |cx: &Context, name: &str| {
        let mut named = cx.world().query::<(gg_engine::Entity, &Name)>();
        named.find(|(_, named)| named.0 == name).expect("named").0
    };
    let (ground, hint) = (named(&cx, "Ground"), named(&cx, "Hint"));
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context| {
        cx.tick_with(
            &mut showcase.ticks,
            ticks.next().expect("ticks without end"),
        );
    };
    let field = |cx: &Context, field, at| cx.world().tile_field(ground, field, at).expect("fields");
    let room = [9, 6];
    let (door, outside) = ([14, 7], [15, 7]);
    let mut passed = Vec::new();
    let (mut opened, mut leaked) = (0, 0.0f64);
    for _ in 0..2560 {
        run(&mut showcase, &mut cx);
        cx.world().doors_passed(ground, &mut passed);
        if passed.contains(&door) {
            opened += 1;
            leaked = leaked.max(field(&cx, FieldKind::Temperature, outside) - 5.0);
        }
    }
    let world = cx.world_mut();
    let (warm, tiles) = (world.room_field(ground, FieldKind::Temperature, room)).expect("a room");
    let (smoke, _) = (world.room_field(ground, FieldKind::Gas, room)).expect("a room");
    assert_eq!(tiles, 66, "the room's 70 tiles but the stove's 4");
    assert!(warm > 12.0, "warmed from 5°: {warm}");
    assert!(smoke > 0.3, "smoky: {smoke}");
    assert!(opened > 0, "the colonist passed the door");
    assert!(leaked > 0.5, "warmth out of the open door: {leaked}");
    let text = &world.get::<Text>(hint).expect("a hint").text;
    assert!(text.starts_with("Room "), "{text}");
    // The left button takes the top wall's tile at (9, 3) down: the room is outdoors, and vents.
    let middle = Vec2::new(9.5, -3.5);
    let _ = showcase.event(&mut cx, &Event::Pointed { at: middle });
    for pressed in [true, false] {
        let click = Event::MouseButton {
            button: MouseButton::Left,
            pressed,
        };
        let _ = showcase.event(&mut cx, &click);
        run(&mut showcase, &mut cx);
    }
    assert_eq!(gg_engine::world_tile(cx.world(), middle), Some(' '));
    for _ in 0..1280 {
        run(&mut showcase, &mut cx);
    }
    let world = cx.world_mut();
    assert_eq!(world.room_at(ground, room), Some(RoomAt::Outdoors));
    let inside = (4..14).flat_map(|column| (4..11).map(move |row| [column, row]));
    let inside: Vec<[i64; 2]> = inside.collect();
    let mean = |field| {
        let sum: f64 = inside
            .iter()
            .map(|&at| world.tile_field(ground, field, at).expect("fields"))
            .sum();
        sum / inside.len() as f64
    };
    let (vented, cleared) = (mean(FieldKind::Temperature), mean(FieldKind::Gas));
    assert!(vented - 5.0 < (warm - 5.0) / 2.0, "{vented}° of {warm}°");
    assert!(cleared < smoke / 4.0, "{cleared} of {smoke}");
    let text = &world.get::<Text>(hint).expect("a hint").text;
    assert!(text.starts_with("The room is open"), "{text}");
}

/// The fields scene's basin and grove: the water poured at one end levels out between the walls,
/// and the pump takes it down to its prototype's floor as it crafts. The lighter lights the near
/// grove, which burns tree by tree to dirt, smoking, with flames spawning on burning tiles and
/// going out once their fire does, and not across the paved path. The right button lights the far
/// grove.
#[test]
fn the_fields_scenes_basin_levels_and_drains_and_its_grove_burns_to_the_path() {
    use gg_engine::{
        DespawnWhenDone, FieldKind, Light, Machine, Name, Text, TileGen, TileWorld, WorldFields,
    };

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("fields.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |cx: &Context, name: &str| {
        let mut named = cx.world().query::<(gg_engine::Entity, &Name)>();
        named.find(|(_, named)| named.0 == name).expect("named").0
    };
    let ground = named(&cx, "Ground");
    let pump = named(&cx, "Pump");
    let gauges = [named(&cx, "Basin gauge"), named(&cx, "Grove gauge")];
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context, count: u32| {
        for _ in 0..count {
            cx.tick_with(
                &mut showcase.ticks,
                ticks.next().expect("ticks without end"),
            );
        }
    };
    let field = |cx: &Context, field, at| cx.world().tile_field(ground, field, at).expect("fields");
    let tiles = |cx: &Context, columns: std::ops::RangeInclusive<i64>| -> String {
        let tiles = cx.world().get::<TileWorld>(ground).expect("tiles");
        let rows = (9..=12).flat_map(|row| columns.clone().map(move |column| [column, row]));
        rows.map(|at| tiles.tile(None::<&TileGen>, at)).collect()
    };
    let texts = |cx: &Context| {
        gauges.map(|gauge| cx.world().get::<Text>(gauge).expect("a text").text.clone())
    };
    let flames = |cx: &Context| -> Vec<([i64; 2], bool)> {
        let mut found = Vec::new();
        for (at, emitter, light, _) in
            cx.world()
                .query::<(&Transform, &ParticleEmitter, &Light, &DespawnWhenDone)>()
        {
            let tile = TileWorld::tile_at(at.translation.truncate()).expect("on a tile");
            let active = emitter.rate > 0.0;
            assert_eq!(
                active,
                light.intensity > 0.0,
                "flame emitter and light stop together at {tile:?}"
            );
            found.push((tile, active));
        }
        found
    };
    assert!(flames(&cx).is_empty(), "no flames before fire");
    let basin: Vec<[i64; 2]> = (2..4)
        .flat_map(|row| (18..24).map(move |column| [column, row]))
        .collect();
    let depths = |cx: &Context| -> Vec<f64> {
        basin
            .iter()
            .map(|&at| field(cx, FieldKind::Liquid, at))
            .collect()
    };
    assert_eq!(
        depths(&cx).iter().sum::<f64>(),
        6.0,
        "a level deep over 6 of its 12 tiles"
    );
    let near: Vec<[i64; 2]> = (17..19)
        .flat_map(|column| (9..13).map(move |row| [column, row]))
        .collect();
    let (mut burning, mut hottest, mut smoke, mut beyond) = (0, 0.0f64, 0.0f64, 0.0f64);
    let (mut lit_ticks, mut stale_ticks) = ([0u32; 8], [0u32; 8]);
    let mut max_flames = 0usize;
    for _ in 0..64 * 30 {
        run(&mut showcase, &mut cx, 1);
        let now = near
            .iter()
            .filter(|&&at| field(&cx, FieldKind::Fire, at) > 0.0);
        burning = burning.max(now.count());
        hottest = hottest.max(field(&cx, FieldKind::Temperature, [17, 10]));
        smoke = smoke.max(field(&cx, FieldKind::Gas, [18, 10]));
        beyond = beyond.max(field(&cx, FieldKind::Temperature, [22, 10]));
        let now_flames = flames(&cx);
        let active_tiles: Vec<[i64; 2]> = now_flames
            .iter()
            .filter(|&&(_, active)| active)
            .map(|&(tile, _)| tile)
            .collect();
        max_flames = max_flames.max(active_tiles.len());
        let unique: HashSet<[i64; 2]> = active_tiles.iter().copied().collect();
        assert_eq!(
            unique.len(),
            active_tiles.len(),
            "at most one active flame a tile: {active_tiles:?}"
        );
        for (index, &at) in near.iter().enumerate() {
            let on_fire = field(&cx, FieldKind::Fire, at) > 0.0;
            let active = unique.contains(&at);
            if on_fire {
                lit_ticks[index] += 1;
                stale_ticks[index] = 0;
                assert!(
                    lit_ticks[index] <= 8 || active,
                    "burning tile {at:?} without an active flame after {} ticks",
                    lit_ticks[index]
                );
            } else {
                lit_ticks[index] = 0;
                if active {
                    stale_ticks[index] += 1;
                    assert!(
                        stale_ticks[index] <= 8,
                        "active flame at {at:?} outlived its fire by {} ticks",
                        stale_ticks[index]
                    );
                } else {
                    stale_ticks[index] = 0;
                }
            }
        }
    }
    // Levelled, and taken down to the pump's floor of a quarter as it crafts, never past it.
    let depths = depths(&cx);
    let least = depths.iter().copied().fold(f64::INFINITY, f64::min);
    let most = depths.iter().copied().fold(0.0, f64::max);
    assert!(least >= 0.25 && most - least < 0.002, "{depths:?}");
    let made = cx.world().get::<Machine>(pump).expect("a machine").made;
    assert!(made >= 10, "crafted {made} times");
    for at in [[16, 2], [17, 2], [24, 3], [20, 0], [20, 5]] {
        assert_eq!(field(&cx, FieldKind::Liquid, at), 0.0, "held: {at:?}");
    }
    // The near grove burnt out, several trees at once, and the far one stands.
    assert!(burning >= 4, "{burning} at once");
    assert!(max_flames >= 4, "{max_flames} flames at once");
    assert!(
        hottest > 250.0 && smoke > 0.05,
        "{hottest} degrees, {smoke} smoke"
    );
    assert!(beyond < 100.0, "across the path: {beyond} degrees");
    assert_eq!(tiles(&cx, 17..=18), "x".repeat(8));
    assert_eq!(tiles(&cx, 22..=24), "T".repeat(12));
    assert!(
        near.iter()
            .all(|&at| field(&cx, FieldKind::Fire, at) == 0.0),
        "out"
    );
    assert!(
        flames(&cx).is_empty(),
        "no flames left once the near grove is out"
    );
    let [basin, grove] = texts(&cx);
    assert!(basin.starts_with("Basin 0.250 to 0.25"), "{basin}");
    assert_eq!(
        grove,
        "Grove: 0 burning, 8 burnt  ·  12 trees stand across the path"
    );
    // The right button lights a tree of the far grove, and it burns.
    let _ = showcase.event(
        &mut cx,
        &Event::Pointed {
            at: Vec2::new(23.5, -10.5),
        },
    );
    for pressed in [true, false] {
        let click = Event::MouseButton {
            button: MouseButton::Right,
            pressed,
        };
        let _ = showcase.event(&mut cx, &click);
        run(&mut showcase, &mut cx, 1);
    }
    assert!(field(&cx, FieldKind::Fire, [23, 10]) > 0.0, "lit");
    let burnt = "x".repeat(12);
    let mut far_flames = 0usize;
    for _ in 0..64 * 30 {
        run(&mut showcase, &mut cx, 1);
        far_flames = far_flames.max(flames(&cx).iter().filter(|&&(_, active)| active).count());
        if tiles(&cx, 22..=24) == burnt {
            break;
        }
    }
    assert_eq!(tiles(&cx, 22..=24), burnt);
    assert!(far_flames > 0, "flames spawned in the far grove");
    run(&mut showcase, &mut cx, 64);
    assert!(
        flames(&cx).is_empty(),
        "no flames left once the far grove is out"
    );
}

/// The sand scene: sand pours through the hourglass, oil rises through the water to float on it,
/// the torch sets the wood burning to smoke, acid eats the shelf, and the crates rest on the cells.
/// The mouse paints the brush and changes it. Two runs end alike.
#[test]
fn the_sand_scenes_cells_pour_float_burn_and_eat() {
    use gg_engine::{Name, Sand, Text, world_sand};

    let run = || {
        let (mut cx, mut showcase) = loaded();
        let scene = dir().join("scenes").join("sand.ron");
        cx.load_scene_file(&scene).expect("the scene loads");
        let named = |world: &World, name: &str| {
            let mut found = world.query::<(gg_engine::Entity, &Name)>();
            found.find(|(_, named)| named.0 == name).expect("named").0
        };
        let (cave, painter) = (named(cx.world(), "Cave"), named(cx.world(), "Painter"));
        let crates = ["Crate 1", "Crate 2", "Crate 3"].map(|name| named(cx.world(), name));
        let frame = Duration::from_millis(16);
        let mut ticks = (0..).map(|number| Tick { number });
        let mut run = |showcase: &mut Game, cx: &mut Context, count: usize| {
            for tick in ticks.by_ref().take(count) {
                cx.tick_with(&mut showcase.ticks, tick);
                showcase.update(cx, frame);
            }
        };
        // Cells of `name` in columns `x` and rows `y`.
        let count = |cx: &Context, name: &str, x: [u32; 2], y: [u32; 2]| {
            let sand = cx.world().get::<Sand>(cave).expect("a grid");
            let index = sand.material(name).expect("a material");
            let cells = (x[0]..x[1]).flat_map(|x| (y[0]..y[1]).map(move |y| (x, y)));
            cells
                .filter(|&(x, y)| sand.cells.material(x, y) == Some(index))
                .count()
        };
        run(&mut showcase, &mut cx, 1);
        let wood = count(&cx, "wood", [270, 370], [100, 200]);
        let shelf = count(&cx, "rock", [240, 360], [52, 60]);
        assert_eq!(count(&cx, "sand", [40, 124], [84, 200]), 0);
        run(&mut showcase, &mut cx, 600);
        let poured = count(&cx, "sand", [40, 124], [84, 200]);
        assert!(poured > 500, "{poured} grains poured through the hourglass");
        // Down each column of the basin, the first liquid is oil.
        let sand = cx.world().get::<Sand>(cave).expect("a grid");
        let oil = sand.material("oil").expect("oil");
        let floated = (156..244)
            .filter(|&x| {
                let first = (132..196).find_map(|y| sand.cells.material(x, y).filter(|&m| m != 0));
                first == Some(oil)
            })
            .count();
        assert!(
            floated > 80,
            "oil floats on {floated} of the basin's 88 columns"
        );
        let burnt = count(&cx, "wood", [270, 370], [100, 200]);
        assert!(burnt < wood, "the wood burns: {burnt} of {wood} cells left");
        assert!(count(&cx, "smoke", [0, 384], [0, 216]) > 0, "smoke rises");
        let eaten = count(&cx, "rock", [240, 360], [52, 60]);
        assert!(
            eaten < shelf,
            "acid eats the shelf: {eaten} of {shelf} cells left"
        );
        for entity in crates {
            let y = cx
                .world()
                .get::<Transform>(entity)
                .expect("placed")
                .translation
                .y;
            assert!(y > -9.2, "a crate rests on the cells: {y}");
        }
        // Paints sand in the open air, then takes the next brush, water.
        let at = Vec2::new(0.0, 8.0);
        assert_eq!(world_sand(cx.world(), at), Some("air"));
        let _ = showcase.event(&mut cx, &Event::Pointed { at });
        let button = |showcase: &mut Game, cx: &mut Context, button, pressed| {
            let _ = showcase.event(cx, &Event::MouseButton { button, pressed });
        };
        button(&mut showcase, &mut cx, MouseButton::Left, true);
        run(&mut showcase, &mut cx, 1);
        button(&mut showcase, &mut cx, MouseButton::Left, false);
        assert_eq!(world_sand(cx.world(), at), Some("sand"));
        button(&mut showcase, &mut cx, MouseButton::Right, true);
        run(&mut showcase, &mut cx, 2);
        button(&mut showcase, &mut cx, MouseButton::Right, false);
        let label = &cx.world().get::<Text>(painter).expect("a label").text;
        assert!(label.contains("WATER"), "{label}");
        run(&mut showcase, &mut cx, 30);
        cx.world().hash()
    };
    assert_eq!(run(), run(), "the same in every run");
}

/// The village scene's villagers keep their schedules: at chosen hours of a Monday, a Saturday and
/// a winter's Monday, each is at the place of an entry that began two or more hours before, and the
/// script on it heard it arrive. Two runs hash alike.
#[test]
fn the_village_scenes_villagers_keep_their_schedules() {
    use gg_engine::{Clock, Name, Schedule, Spot};

    let open = || {
        let (mut cx, showcase) = loaded();
        let scene = dir().join("scenes").join("village.ron");
        cx.load_scene_file(&scene).expect("the scene loads");
        (cx, showcase, 0)
    };
    let frame = Duration::from_millis(16);
    // Runs ticks until the clock is at `hour` of `day`.
    let until = |(cx, showcase, number): &mut (Context, Game, u64), day: u32, hour: f64| {
        let at = |cx: &Context| {
            let clock = cx.world().clock().expect("a clock");
            (clock.day, clock.hours())
        };
        while at(cx).0 < day || (at(cx).0 == day && at(cx).1 < hour) {
            cx.tick_with(&mut showcase.ticks, Tick { number: *number });
            showcase.update(cx, frame);
            *number += 1;
        }
    };
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    // Each villager whose entry began two hours or more ago stands at its place, arrived, and
    // its script heard where. Returns how many it checked.
    let kept = |world: &World| {
        let clock = world.clock().expect("a clock").clone();
        let mut checked = 0;
        for (entity, schedule, name) in world.query::<(gg_engine::Entity, &Schedule, &Name)>() {
            let current = schedule.current(&clock);
            assert_eq!(schedule.entry, current.map(|at| at as u32), "{}", name.0);
            let entry = &schedule.entries[current.expect("an entry holds")];
            let began = (clock.hours() - f64::from(entry.at)).rem_euclid(24.0);
            if began < 2.0 {
                continue;
            }
            let (place, heard) = match &entry.place {
                Spot::Point(at) => (*at, String::new()),
                Spot::Named(place) => {
                    let at = world.get::<Transform>(named(world, place)).expect("placed");
                    (at.translation.as_vec3().truncate(), place.clone())
                }
            };
            let at = world.get::<Transform>(entity).expect("placed").translation;
            let off = at.as_vec3().truncate().distance(place);
            assert!(
                schedule.arrived && off < 0.3,
                "{} is {off} off {place}",
                name.0
            );
            let field = world.get_field(entity, "Villager", "place");
            assert_eq!(field.ok(), Some(Value::String(heard)), "{}", name.0);
            checked += 1;
        }
        checked
    };
    let heard =
        |world: &World, name: &str| world.get_field(named(world, name), "Villager", "place");
    let shop = Value::String("Shop Counter".to_owned());

    // Their pictures walk as they do: whoever's on the way plays its walk.
    let walking = |world: &World| {
        let agents = world.query::<(gg_engine::Entity, &gg_engine::NavAgent)>();
        let goes = agents.filter(|(_, agent)| agent.velocity.length() > 0.5);
        let shown = goes.map(|(entity, _)| {
            let mut children = world.children(entity).expect("alive");
            children.find_map(|child| world.get::<gg_engine::SheetClip>(child))
        });
        let names = shown.map(|clip| clip.expect("a picture").name.clone());
        names.collect::<Vec<_>>()
    };

    let mut run = open();
    until(&mut run, 1, 7.4);
    let names = walking(run.0.world());
    assert!(names.len() >= 2, "on the way to work: {names:?}");
    assert!(
        names.iter().all(|name| name.ends_with("/walk")),
        "{names:?}"
    );
    until(&mut run, 1, 11.5);
    assert!(kept(run.0.world()) >= 3);
    assert_eq!(heard(run.0.world(), "Ada").ok(), Some(shop.clone()));
    until(&mut run, 1, 22.5);
    assert_eq!(kept(run.0.world()), 5, "everyone home or on watch");
    // Saturday's own entries: Cleo goes to the field and then the square, Dov plays by the field.
    run.0.world_mut().clock_mut().expect("a clock").set(6, 8.0);
    until(&mut run, 6, 16.5);
    assert_eq!(kept(run.0.world()), 5);
    let saturday = |world: &World, name: &str| {
        let schedule = world
            .get::<Schedule>(named(world, name))
            .expect("scheduled");
        let entry = schedule.entry.expect("an entry") as usize;
        schedule.entries[entry].weekdays.clone()
    };
    assert_eq!(saturday(run.0.world(), "Cleo"), ["Saturday", "Sunday"]);
    assert_eq!(saturday(run.0.world(), "Dov"), ["Saturday", "Sunday"]);
    // A winter's Monday: Bram shops in the morning instead of working the field.
    run.0.world_mut().clock_mut().expect("a clock").set(85, 7.0);
    until(&mut run, 85, 10.9);
    let clock: &Clock = run.0.world().clock().expect("a clock");
    assert_eq!((clock.weekday(), clock.season()), ("Monday", "Winter"));
    kept(run.0.world());
    let shop_floor = Value::String("Shop Floor".to_owned());
    assert_eq!(heard(run.0.world(), "Bram").ok(), Some(shop_floor));

    let hashed = || {
        let mut run = open();
        until(&mut run, 1, 8.0);
        run.0.world().hash()
    };
    assert_eq!(hashed(), hashed(), "the same in every run");
}

/// The climb scene's climber, driven by keys as a player would, climbs the course to the goal:
/// up the step and a one-way ledge, a jump and dash over the gap, wall jumps up the shaft, and a
/// dash up through the ceiling's hole whose corner it clips. The goal starts the run again, and
/// the HUD shows the best time. Two runs hash alike.
#[test]
fn the_climb_scenes_climber_climbs_to_the_goal_by_keys() {
    use gg_engine::{CharacterController2D, Name, PlatformerMotor};

    let run = || {
        let (mut cx, mut showcase) = loaded();
        let scene = dir().join("scenes").join("climb.ron");
        cx.load_scene_file(&scene).expect("the scene loads");
        let climber = {
            let mut found = cx.world().query::<(gg_engine::Entity, &Name)>();
            found
                .find(|(_, named)| named.0 == "Climber")
                .expect("named")
                .0
        };
        let frame = Duration::from_millis(16);
        let key = |showcase: &mut Game, cx: &mut Context, key: Key, pressed: bool| {
            let event = Event::Key {
                key,
                pressed,
                repeat: false,
            };
            let _ = showcase.event(cx, &event);
        };
        let field = |cx: &Context, name: &str| match cx.world().get_field(climber, "Climb", name) {
            Ok(Value::F64(value)) => value,
            other => panic!("{other:?}"),
        };
        // What the bot holds, and the tick it lets go of jump.
        let (mut left, mut right, mut jump_until) = (false, false, 0);
        let mut phase = 0;
        let mut dashed = false;
        let mut clipping = false;
        let mut highest = 0.0_f64;
        for number in 0..64 * 40 {
            let (at, controller, motor) = {
                let world = cx.world();
                let at = world.get::<Transform>(climber).expect("placed").translation;
                let controller = *world.get::<CharacterController2D>(climber).expect("one");
                let motor = world.get::<PlatformerMotor>(climber).expect("one").clone();
                (at, controller, motor)
            };
            highest = highest.max(at.y);
            let grounded = controller.grounded;
            let rising = controller.velocity.y;
            let (mut want_left, mut want_right) = (left, right);
            let mut jump = 0;
            let mut dash = false;
            let mut up = false;
            match phase {
                // Right, up the step, and up through the one-way ledge.
                0 => {
                    want_right = true;
                    if grounded && (4.3..5.5).contains(&at.x) {
                        jump = 10;
                    }
                    if grounded && at.x >= 8.3 && (2.4..3.0).contains(&at.y) {
                        jump = 30;
                    }
                    if grounded && at.y > 4.4 && at.x >= 11.0 {
                        want_right = false;
                        phase = 1;
                    }
                }
                // Left, up onto the first ledge.
                1 => {
                    want_left = true;
                    if grounded && (4.4..5.0).contains(&at.y) && at.x <= 9.8 {
                        jump = 30;
                    }
                    if grounded && at.y > 6.4 && at.x <= 2.2 {
                        want_left = false;
                        phase = 2;
                    }
                }
                // Right, a jump and a dash over the gap.
                2 => {
                    want_right = true;
                    if grounded && at.y > 6.4 && at.x >= 5.3 && !dashed {
                        jump = 30;
                    }
                    if !grounded && rising < 2.0 && !dashed && at.y > 6.4 {
                        dash = true;
                        dashed = true;
                    }
                    if grounded && dashed {
                        assert!(at.y > 6.4, "fell into the gap at {at}");
                        phase = 3;
                    }
                }
                // Up the shaft, a wall jump off each wall in turn.
                3 => {
                    if grounded && at.y < 7.0 {
                        want_right = true;
                        want_left = false;
                        if at.x > 17.5 {
                            jump = 30;
                        }
                    } else if motor.wall != 0 && !grounded && rising < 4.0 && number > jump_until {
                        jump = 30;
                        want_right = motor.wall < 0;
                        want_left = motor.wall > 0;
                    }
                    if grounded && at.y > 18.4 {
                        want_right = false;
                        want_left = false;
                        phase = 4;
                    }
                }
                // Left, up onto the third ledge, to under the ceiling's hole.
                4 => {
                    want_left = true;
                    if grounded && at.y > 18.4 && at.y < 19.0 && at.x <= 10.8 {
                        jump = 30;
                    }
                    if grounded && at.y > 20.4 && at.x <= 4.1 {
                        want_left = false;
                        phase = 5;
                    }
                }
                // Stopped, it clips the hole's right corner. A jump and a dash up get it through.
                5 => {
                    if grounded && controller.velocity.x == 0.0 {
                        clipping = at.x + 0.375 > 4.0;
                        jump = 30;
                        phase = 6;
                    }
                }
                6 => {
                    if rising < 9.0 {
                        up = true;
                        dash = true;
                        phase = 7;
                    }
                }
                // Right, along the ceiling to the goal.
                _ => {
                    want_right = motor.dashing == 0 && at.y > 24.0;
                }
            }
            for (held, want, which) in [
                (&mut left, want_left, Key::ArrowLeft),
                (&mut right, want_right, Key::ArrowRight),
            ] {
                if *held != want {
                    key(&mut showcase, &mut cx, which, want);
                    *held = want;
                }
            }
            if jump > 0 {
                key(&mut showcase, &mut cx, Key::Space, true);
                jump_until = number + jump;
            } else if number == jump_until {
                key(&mut showcase, &mut cx, Key::Space, false);
            }
            if up {
                key(&mut showcase, &mut cx, Key::ArrowUp, true);
            }
            if dash {
                key(&mut showcase, &mut cx, Key::KeyX, true);
            }
            cx.tick_with(&mut showcase.ticks, Tick { number });
            showcase.update(&mut cx, frame);
            if dash {
                key(&mut showcase, &mut cx, Key::KeyX, false);
            }
            if up {
                key(&mut showcase, &mut cx, Key::ArrowUp, false);
            }
            if field(&cx, "climbs") >= 1.0 {
                break;
            }
        }
        assert_eq!(
            field(&cx, "climbs"),
            1.0,
            "phase {phase}, highest {highest}"
        );
        assert!(clipping, "it stood clipping the hole's corner");
        let best = field(&cx, "best");
        assert!(best > 64.0 * 5.0 && best < 64.0 * 30.0, "{best} ticks");
        // The HUD shows the best climb once there is one.
        showcase.update(&mut cx, Duration::from_millis(16));
        let hud = showcase.assets.as_ref().expect("loaded").hud;
        assert!(hud.rect(&mut cx, "best").is_some(), "the best shows");
        let start = cx
            .world()
            .get::<Transform>(climber)
            .expect("placed")
            .translation;
        assert!(start.y < 2.0, "back at the start: {start}");
        (cx.world().hash(), best)
    };
    assert_eq!(run(), run(), "the same in every run");
}

/// The horde scene's waves rise to their cap round the hero, its aura, blades and gun kill foes,
/// and the gems they drop fly to the hero. The test caps the waves at 300 foes over 2 seconds.
#[test]
fn the_horde_scenes_hero_kills_foes_and_collects_their_gems() {
    use gg_engine::{Bullet2D, Collector2D, Horde2D, Name, Swarmer2D};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("horde.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(gg_engine::Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let (hero, waves) = (named(cx.world(), "Hero"), named(cx.world(), "Waves"));
    for (field, value) in [("peak", 300.0), ("seconds", 2.0)] {
        let set = cx
            .world_mut()
            .set_field(waves, "Waves", field, &Value::F64(value));
        set.unwrap_or_else(|error| panic!("{error:#}"));
    }
    let frame = Duration::from_millis(16);
    let (mut killed, mut fired) = (0, false);
    for number in 0..640 {
        cx.tick_with(&mut showcase.ticks, Tick { number });
        showcase.update(&mut cx, frame);
        let world = cx.world();
        killed += world.resource::<Horde2D>().map_or(0, Horde2D::killed);
        fired |= world.query::<&Bullet2D>().next().is_some();
        let foes = world.resource::<Horde2D>().map_or(0, Horde2D::swarmers);
        let collected = world
            .get::<Collector2D>(hero)
            .expect("collecting")
            .collected;
        if number >= 320 && (250..=300).contains(&foes) && fired && killed > 20 && collected > 10 {
            break;
        }
    }
    let world = cx.world();
    let foes = world.resource::<Horde2D>().map_or(0, Horde2D::swarmers);
    assert!((250..=300).contains(&foes), "{foes} foes");
    assert_eq!(world.query::<&Swarmer2D>().count() as u32, foes);
    assert!(fired, "the gun fired at the nearest foe");
    assert!(killed > 20, "{killed} killed");
    let collected = world
        .get::<Collector2D>(hero)
        .expect("collecting")
        .collected;
    assert!(collected > 10, "{collected} gems collected of {killed}");
}

/// Indoor piles spawn their `Stands` look as a direct child of `Ground` (hidden by `RoomRoof`),
/// hide their count label until a `Peeks` entity enters the room or its door, clean up their look
/// when emptied or despawned, and keep wall/floor blueprints without `Stands` while cancelled
/// supplied blueprints refund as `Stands` piles under `Ground`.
#[test]
fn indoor_piles_stand_under_roofs_and_blueprints_stay_over() {
    use gg_engine::{Entity, Name, RoomAt, Stands, Stock, Text, WorldColony};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("building.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    clear_site(cx.world_mut());
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let ground = named(cx.world(), "Ground");
    let explorer = named(cx.world(), "Explorer");
    let figure = named(cx.world(), "Figure");
    let outdoor_pile = named(cx.world(), "Stone pile");

    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context| {
        cx.tick_with(
            &mut showcase.ticks,
            ticks.next().expect("ticks without end"),
        );
    };
    let middle = |[column, row]: [i32; 2]| Vec2::new(column as f32 + 0.5, -row as f32 - 0.5);
    let place_peeker = |cx: &mut Context, tile: [i32; 2]| {
        let m = middle(tile);
        for entity in [explorer, figure] {
            let t = cx.world_mut().get_mut::<Transform>(entity).expect("placed");
            t.translation.x = f64::from(m.x);
            t.translation.y = f64::from(m.y);
        }
    };
    let pile_entity_field = |world: &World, pile: Entity, field: &str| -> Entity {
        match world.get_field(pile, "Pile", field) {
            Ok(Value::Option(Some(inner))) => match *inner {
                Value::Entity(entity) => entity,
                other => panic!("unexpected {field}: {other:?}"),
            },
            Ok(Value::Entity(entity)) => entity,
            other => panic!("unexpected {field}: {other:?}"),
        }
    };
    let label_text = |world: &World, pile: Entity| -> String {
        let label = pile_entity_field(world, pile, "label");
        world.get::<Text>(label).expect("label text").text.clone()
    };

    // Confirm both scene rooms exist: cabin [5, 4] (door 'D' at [5, 7]) and workshop [15, 5]
    // (door 'E' at [13, 5], clear of the furnace at [16, 4]).
    assert!(matches!(
        cx.world_mut().room_at(ground, [15, 5]),
        Some(RoomAt::Room { .. })
    ));
    assert!(matches!(
        cx.world_mut().room_at(ground, [5, 4]),
        Some(RoomAt::Room { .. })
    ));
    assert_eq!(cx.world_mut().room_at(ground, [13, 5]), Some(RoomAt::Door));
    assert_eq!(cx.world_mut().room_at(ground, [5, 7]), Some(RoomAt::Door));

    // Spawn an indoor stone pile in the workshop and an indoor wood pile in the cabin.
    let spawn_pile = |world: &mut World, tile: [i32; 2], kind: u32, count: u32| {
        let m = middle(tile);
        let pile = world.spawn((
            Transform::from_xyz(f64::from(m.x), f64::from(m.y), 0.0),
            Stock {
                kind,
                count,
                reserved: 0,
            },
        ));
        world.set_parent(pile, Some(ground)).expect("parented");
        pile
    };
    let workshop_pile = spawn_pile(cx.world_mut(), [15, 5], 1, 7);
    let cabin_pile = spawn_pile(cx.world_mut(), [5, 4], 2, 5);
    run(&mut showcase, &mut cx);
    run(&mut showcase, &mut cx);

    // Both indoor looks stand directly under Ground with `Stands`; labels are hidden outdoors.
    let workshop_look = pile_entity_field(cx.world(), workshop_pile, "look");
    let cabin_look = pile_entity_field(cx.world(), cabin_pile, "look");
    let outdoor_look = pile_entity_field(cx.world(), outdoor_pile, "look");
    for (look, expected_tile) in [
        (workshop_look, [15, 5]),
        (cabin_look, [5, 4]),
        (outdoor_look, [20, 15]),
    ] {
        assert!(cx.world().contains(look), "look alive");
        assert!(cx.world().get::<Stands>(look).is_some(), "look has Stands");
        assert_eq!(
            cx.world().parent(look).expect("alive"),
            Some(ground),
            "look is a direct child of Ground"
        );
        let pos = cx
            .world()
            .get::<Transform>(look)
            .expect("placed")
            .translation;
        let m = middle(expected_tile);
        assert!(
            (pos.x - f64::from(m.x)).abs() < 1e-4
                && (pos.y - f64::from(m.y)).abs() < 1e-4
                && pos.z.abs() < 1e-4,
            "look placed on tile: {pos}"
        );
    }
    assert_eq!(label_text(cx.world(), workshop_pile), "");
    assert_eq!(label_text(cx.world(), cabin_pile), "");
    assert_eq!(label_text(cx.world(), outdoor_pile), "40");

    // Standing on the workshop's 'E' door lifts only the workshop's label.
    place_peeker(&mut cx, [13, 5]);
    run(&mut showcase, &mut cx);
    run(&mut showcase, &mut cx);
    assert_eq!(label_text(cx.world(), workshop_pile), "7");
    assert_eq!(label_text(cx.world(), cabin_pile), "");

    // Walking inside the workshop keeps its label visible.
    place_peeker(&mut cx, [16, 5]);
    run(&mut showcase, &mut cx);
    assert_eq!(label_text(cx.world(), workshop_pile), "7");

    // Moving to the cabin's 'D' door reveals the cabin's label and hides the workshop's again.
    place_peeker(&mut cx, [5, 7]);
    run(&mut showcase, &mut cx);
    run(&mut showcase, &mut cx);
    assert_eq!(label_text(cx.world(), cabin_pile), "5");
    assert_eq!(label_text(cx.world(), workshop_pile), "");

    // Moving a pile updates its Ground-parented look's translation.
    let moved = middle([14, 5]);
    let wt = cx
        .world_mut()
        .get_mut::<Transform>(workshop_pile)
        .expect("placed");
    wt.translation.x = f64::from(moved.x);
    wt.translation.y = f64::from(moved.y);
    run(&mut showcase, &mut cx);
    let look_pos = cx
        .world()
        .get::<Transform>(workshop_look)
        .expect("placed")
        .translation;
    assert!((look_pos.x - f64::from(moved.x)).abs() < 1e-4);
    assert!((look_pos.y - f64::from(moved.y)).abs() < 1e-4);

    // Emptying a pile cleans up its Ground-parented look.
    cx.world_mut()
        .get_mut::<Stock>(workshop_pile)
        .expect("stock")
        .count = 0;
    run(&mut showcase, &mut cx);
    assert!(!cx.world().contains(workshop_pile), "empty pile despawned");
    assert!(
        !cx.world().contains(workshop_look),
        "empty pile cleaned up its Ground-parented look"
    );

    // Directly despawning a pile cleans up its look via `Pile.removed`.
    cx.world_mut().despawn(cabin_pile).expect("despawned");
    run(&mut showcase, &mut cx);
    assert!(
        !cx.world().contains(cabin_look),
        "despawned pile cleaned up its Ground-parented look"
    );

    // Wall and floor blueprints omit `Stands` (staying over roofs), while cancelling a supplied
    // blueprint refunds a pile whose `Stands` look sits directly under `Ground`.
    let hand = |showcase: &mut Game, cx: &mut Context, event: Event| {
        let _ = showcase.event(cx, &event);
    };
    let left = |pressed| Event::MouseButton {
        button: MouseButton::Left,
        pressed,
    };
    let right = |pressed| Event::MouseButton {
        button: MouseButton::Right,
        pressed,
    };
    let drag = |showcase: &mut Game,
                cx: &mut Context,
                run: &mut dyn FnMut(&mut Game, &mut Context),
                button: fn(bool) -> Event<'static>,
                tile: [i32; 2]| {
        hand(showcase, cx, Event::Pointed { at: middle(tile) });
        hand(showcase, cx, button(true));
        run(showcase, cx);
        hand(showcase, cx, button(false));
        run(showcase, cx);
    };
    // Place a wall blueprint at [16, 12], then switch twice (door -> plank floor) and place a
    // floor blueprint at [17, 12].
    drag(&mut showcase, &mut cx, &mut run, left, [16, 12]);
    for _ in 0..2 {
        hand(
            &mut showcase,
            &mut cx,
            Event::Key {
                key: Key::KeyE,
                pressed: true,
                repeat: false,
            },
        );
        run(&mut showcase, &mut cx);
        hand(
            &mut showcase,
            &mut cx,
            Event::Key {
                key: Key::KeyE,
                pressed: false,
                repeat: false,
            },
        );
    }
    drag(&mut showcase, &mut cx, &mut run, left, [17, 12]);
    let blueprints: Vec<Entity> = cx
        .world()
        .entities(Some("Blueprint"))
        .expect("Blueprint type")
        .collect();
    assert_eq!(blueprints.len(), 2, "wall and floor blueprints");
    for &plan in &blueprints {
        assert!(
            cx.world().get::<Stands>(plan).is_none(),
            "wall/floor blueprints omit Stands so they draw over roofs"
        );
    }

    // Supply the wall blueprint and right-drag cancel it; the refunded pile gets a `Stands` look
    // directly under `Ground`.
    let wall_plan = blueprints
        .iter()
        .copied()
        .find(|&plan| {
            let t = cx
                .world()
                .get::<Transform>(plan)
                .expect("placed")
                .translation;
            [t.x.floor() as i32, (-t.y).floor() as i32] == [16, 12]
        })
        .expect("wall blueprint");
    cx.world_mut()
        .get_mut::<Stock>(wall_plan)
        .expect("blueprint stock")
        .count = 2;
    drag(&mut showcase, &mut cx, &mut run, right, [16, 12]);
    run(&mut showcase, &mut cx);
    let refund_pile = cx
        .world()
        .query::<(Entity, &Stock, &Transform)>()
        .find(|&(entity, stock, transform)| {
            let tile = [
                transform.translation.x.floor() as i32,
                (-transform.translation.y).floor() as i32,
            ];
            tile == [16, 12]
                && stock.kind == 1
                && stock.count == 2
                && !cx
                    .world()
                    .entities(Some("Blueprint"))
                    .expect("Blueprint")
                    .any(|bp| bp == entity)
        })
        .expect("refunded stone pile")
        .0;
    let refund_look = pile_entity_field(cx.world(), refund_pile, "look");
    assert!(cx.world().contains(refund_look));
    assert!(cx.world().get::<Stands>(refund_look).is_some());
    assert_eq!(cx.world().parent(refund_look).expect("alive"), Some(ground));
}

/// Carried piles strip `Stands` so they draw over colonists outdoors, hide while the colonist
/// stands under a closed roof, and reappear once a `Peeks` entity opens that roof.
#[test]
fn carried_piles_draw_without_stands_and_hide_under_roofs() {
    use gg_engine::{Entity, Name, Stands, Worker};

    let (mut cx, mut showcase) = loaded();
    let scene = dir().join("scenes").join("building.ron");
    cx.load_scene_file(&scene).expect("the scene loads");
    clear_site(cx.world_mut());
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let ground = named(cx.world(), "Ground");
    let explorer = named(cx.world(), "Explorer");
    let figure = named(cx.world(), "Figure");

    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context| {
        cx.tick_with(
            &mut showcase.ticks,
            ticks.next().expect("ticks without end"),
        );
    };
    let middle = |[column, row]: [i32; 2]| Vec2::new(column as f32 + 0.5, -row as f32 - 0.5);
    let place = |cx: &mut Context, entity: Entity, tile: [i32; 2]| {
        let m = middle(tile);
        let t = cx.world_mut().get_mut::<Transform>(entity).expect("placed");
        t.translation.x = f64::from(m.x);
        t.translation.y = f64::from(m.y);
    };
    // Spawn a stationary carrier (no Walker so colony does not walk or drop its load).
    let outdoor = middle([12, 11]);
    let colonist = cx.world_mut().spawn((
        Transform::from_xyz(f64::from(outdoor.x), f64::from(outdoor.y), 0.3),
        Worker {
            kinds: 0,
            load: 2,
            load_kind: 1,
            ..Worker::default()
        },
    ));
    cx.world_mut()
        .set_parent(colonist, Some(ground))
        .expect("parented");
    let carrier_look = |world: &World| -> Option<Entity> {
        match world.get_field(colonist, "Carrier", "look") {
            Ok(Value::Option(Some(inner))) => match *inner {
                Value::Entity(entity) => Some(entity),
                other => panic!("unexpected Carrier.look: {other:?}"),
            },
            Ok(Value::Option(None)) => None,
            Ok(Value::Entity(entity)) => Some(entity),
            other => panic!("unexpected Carrier.look: {other:?}"),
        }
    };

    // Outdoors: carried look spawns parented to the carrier without Stands.
    run(&mut showcase, &mut cx);
    assert_eq!(cx.world().get::<Worker>(colonist).expect("worker").load, 2);
    let outdoor_look = carrier_look(cx.world()).expect("carried look spawned outdoors");
    assert!(cx.world().contains(outdoor_look));
    assert_eq!(
        cx.world().parent(outdoor_look).expect("alive"),
        Some(colonist)
    );
    assert!(
        cx.world().get::<Stands>(outdoor_look).is_none(),
        "carried look strips Stands so the plain sprite pass renders it"
    );

    // Move the carrier inside the unpeeked workshop [15, 5]: carried look hides under the roof.
    place(&mut cx, colonist, [15, 5]);
    run(&mut showcase, &mut cx);
    assert_eq!(cx.world().get::<Worker>(colonist).expect("worker").load, 2);
    assert!(
        carrier_look(cx.world()).is_none(),
        "carried look despawns while the colonist is under a closed roof"
    );
    assert!(!cx.world().contains(outdoor_look));

    // Move the Peeks figure into the workshop door [13, 5]: roof lifts and carried look returns.
    place(&mut cx, explorer, [13, 5]);
    place(&mut cx, figure, [13, 5]);
    run(&mut showcase, &mut cx);
    run(&mut showcase, &mut cx);
    assert_eq!(cx.world().get::<Worker>(colonist).expect("worker").load, 2);
    let indoor_look = carrier_look(cx.world()).expect("carried look reappears when roof opens");
    assert!(cx.world().contains(indoor_look));
    assert!(cx.world().get::<Stands>(indoor_look).is_none());
}

/// Unroofed rooms (`TileWorld.room_roof == None` in `building.ron`/`fields.ron`, or `TileMap` in
/// `colony.ron`) keep indoor pile labels and carried loads visible, and a `Peeks` entity only
/// lifts a roofed room when it matches `standing_on` (`Stands` + `Sprite` + direct child of
/// `Ground`).
#[test]
fn unroofed_rooms_and_non_standing_peekers_match_room_roof() {
    use gg_engine::{Entity, Name, Peeks, Sprite, Stands, Stock, Text, TileWorld, Worker};

    let middle = |[column, row]: [i32; 2]| Vec2::new(column as f32 + 0.5, -row as f32 - 0.5);
    let named = |world: &World, name: &str| {
        let mut found = world.query::<(Entity, &Name)>();
        found.find(|(_, named)| named.0 == name).expect("named").0
    };
    let entity_field = |world: &World, entity: Entity, comp: &str, field: &str| -> Option<Entity> {
        match world.get_field(entity, comp, field) {
            Ok(Value::Option(Some(inner))) => match *inner {
                Value::Entity(found) => Some(found),
                other => panic!("unexpected {comp}.{field}: {other:?}"),
            },
            Ok(Value::Option(None)) => None,
            Ok(Value::Entity(found)) => Some(found),
            other => panic!("unexpected {comp}.{field}: {other:?}"),
        }
    };
    let label_text = |world: &World, pile: Entity| -> String {
        let label = entity_field(world, pile, "Pile", "label").expect("pile label");
        world.get::<Text>(label).expect("label text").text.clone()
    };

    // 1. In `building.ron`, a `Peeks` entity inside the workshop without `Stands`, without
    // `Sprite`, or unparented from `Ground` does NOT lift the roof; clearing `room_roof = None`
    // reveals both the indoor pile label and indoor carried load immediately.
    let (mut cx, mut showcase) = loaded();
    cx.load_scene_file(dir().join("scenes").join("building.ron"))
        .expect("building loads");
    clear_site(cx.world_mut());
    let ground = named(cx.world(), "Ground");
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context| {
        cx.tick_with(
            &mut showcase.ticks,
            ticks.next().expect("ticks without end"),
        );
    };
    let inside = middle([15, 5]);
    let pile = cx.world_mut().spawn((
        Transform::from_xyz(f64::from(inside.x), f64::from(inside.y), 0.0),
        Stock {
            kind: 1,
            count: 9,
            reserved: 0,
        },
    ));
    cx.world_mut()
        .set_parent(pile, Some(ground))
        .expect("parented");
    let carrier = cx.world_mut().spawn((
        Transform::from_xyz(f64::from(inside.x), f64::from(inside.y), 0.3),
        Worker {
            kinds: 0,
            load: 3,
            load_kind: 2,
            ..Worker::default()
        },
    ));
    cx.world_mut()
        .set_parent(carrier, Some(ground))
        .expect("parented");

    // Three invalid peekers inside the workshop: missing Stands, missing Sprite, and unparented.
    let no_stands = cx.world_mut().spawn((
        Transform::from_xyz(f64::from(inside.x), f64::from(inside.y), 0.3),
        Peeks,
        Sprite::default(),
    ));
    cx.world_mut()
        .set_parent(no_stands, Some(ground))
        .expect("parented");
    let no_sprite = cx.world_mut().spawn((
        Transform::from_xyz(f64::from(inside.x), f64::from(inside.y), 0.3),
        Peeks,
        Stands,
    ));
    cx.world_mut()
        .set_parent(no_sprite, Some(ground))
        .expect("parented");
    let _unparented = cx.world_mut().spawn((
        Transform::from_xyz(f64::from(inside.x), f64::from(inside.y), 0.3),
        Peeks,
        Stands,
        Sprite::default(),
    ));
    run(&mut showcase, &mut cx);
    run(&mut showcase, &mut cx);
    assert_eq!(
        label_text(cx.world(), pile),
        "",
        "non-standing peekers must not lift roofed pile label"
    );
    assert!(
        entity_field(cx.world(), carrier, "Carrier", "look").is_none(),
        "non-standing peekers must not lift roofed carried load"
    );

    // Clearing `TileWorld.room_roof` makes indoor pile label and carried load visible.
    cx.world_mut()
        .get_mut::<TileWorld>(ground)
        .expect("ground")
        .room_roof = None;
    run(&mut showcase, &mut cx);
    assert_eq!(label_text(cx.world(), pile), "9");
    let shown_carry =
        entity_field(cx.world(), carrier, "Carrier", "look").expect("carried load visible");
    assert!(cx.world().contains(shown_carry));

    // 2. `fields.ron` (`TileWorld` with `room_roof: None`) and `colony.ron` (`TileMap`) keep
    // indoor pile labels and carried loads visible.
    for (scene_name, room_tile) in [("fields.ron", [9, 6]), ("colony.ron", [2, 2])] {
        let (mut cx, mut showcase) = loaded();
        cx.load_scene_file(dir().join("scenes").join(scene_name))
            .unwrap_or_else(|e| panic!("{scene_name}: {e:#}"));
        let at = middle(room_tile);
        let pile = cx.world_mut().spawn((
            Transform::from_xyz(f64::from(at.x), f64::from(at.y), 0.0),
            Stock {
                kind: 1,
                count: 6,
                reserved: 0,
            },
        ));
        let carrier = cx.world_mut().spawn((
            Transform::from_xyz(f64::from(at.x), f64::from(at.y), 0.3),
            Worker {
                kinds: 0,
                load: 2,
                load_kind: 1,
                ..Worker::default()
            },
        ));
        let mut ticks = (0..).map(|number| Tick { number });
        for _ in 0..2 {
            cx.tick_with(
                &mut showcase.ticks,
                ticks.next().expect("ticks without end"),
            );
        }
        assert_eq!(
            label_text(cx.world(), pile),
            "6",
            "{scene_name}: unroofed room keeps indoor pile label visible"
        );
        let carry_look = entity_field(cx.world(), carrier, "Carrier", "look")
            .unwrap_or_else(|| panic!("{scene_name}: unroofed room keeps carried load visible"));
        assert!(cx.world().contains(carry_look));
    }
}

/// Piles without a `TileWorld` `Ground` parent their look under the pile without `Stands`, and
/// changing `Stock.kind` or externally despawning `Pile.look` replaces/respawns the look cleanly.
#[test]
fn piles_without_tile_world_and_kind_or_look_changes_recover_cleanly() {
    use gg_engine::{Entity, Name, Stands, Stock, TileMap};

    let entity_field = |world: &World, entity: Entity, field: &str| -> Option<Entity> {
        match world.get_field(entity, "Pile", field) {
            Ok(Value::Option(Some(inner))) => match *inner {
                Value::Entity(found) => Some(found),
                other => panic!("unexpected Pile.{field}: {other:?}"),
            },
            Ok(Value::Option(None)) => None,
            Ok(Value::Entity(found)) => Some(found),
            other => panic!("unexpected Pile.{field}: {other:?}"),
        }
    };

    // 1. Missing `Ground` and non-`TileWorld` `Ground` (a `TileMap` named "Ground"): look spawns
    // under the pile entity WITHOUT `Stands`, keeping its local offset when the pile moves.
    for with_tile_map_ground in [false, true] {
        let (mut cx, mut showcase) = loaded();
        if with_tile_map_ground {
            cx.world_mut().spawn((
                Name("Ground".to_owned()),
                Transform::IDENTITY,
                TileMap::default(),
            ));
        }
        let pile = cx.world_mut().spawn((
            Transform::from_xyz(4.5, -3.5, 0.0),
            Stock {
                kind: 1,
                count: 5,
                reserved: 0,
            },
        ));
        let mut ticks = (0..).map(|number| Tick { number });
        let mut run = |showcase: &mut Game, cx: &mut Context| {
            cx.tick_with(
                &mut showcase.ticks,
                ticks.next().expect("ticks without end"),
            );
        };
        run(&mut showcase, &mut cx);
        let look = entity_field(cx.world(), pile, "look").expect("look spawned");
        assert!(cx.world().contains(look));
        assert_eq!(
            cx.world().parent(look).expect("alive"),
            Some(pile),
            "non-TileWorld look parents under the pile entity"
        );
        assert!(
            cx.world().get::<Stands>(look).is_none(),
            "non-TileWorld look removes Stands"
        );
        let local_before = cx
            .world()
            .get::<Transform>(look)
            .expect("placed")
            .translation;
        assert!(local_before.x.abs() < 1e-4 && local_before.y.abs() < 1e-4);

        // Moving the pile does not overwrite the local offset of a non-standing look.
        cx.world_mut()
            .get_mut::<Transform>(pile)
            .expect("placed")
            .translation
            .x = 12.5;
        run(&mut showcase, &mut cx);
        let local_after = cx
            .world()
            .get::<Transform>(look)
            .expect("placed")
            .translation;
        assert_eq!(local_after, local_before);
    }

    // 2. Changing `Stock.kind` replaces `Pile.look`, unknown kind clears it, and externally
    // despawning `Pile.look` respawns it on the next tick even while `Pile.label` stays alive.
    let (mut cx, mut showcase) = loaded();
    cx.load_scene_file(dir().join("scenes").join("building.ron"))
        .expect("building loads");
    clear_site(cx.world_mut());
    let ground = cx
        .world()
        .query::<(Entity, &Name)>()
        .find(|(_, n)| n.0 == "Ground")
        .expect("Ground")
        .0;
    let pile = cx.world_mut().spawn((
        Transform::from_xyz(20.5, -14.5, 0.0),
        Stock {
            kind: 1,
            count: 4,
            reserved: 0,
        },
    ));
    cx.world_mut()
        .set_parent(pile, Some(ground))
        .expect("parented");
    let mut ticks = (0..).map(|number| Tick { number });
    let mut run = |showcase: &mut Game, cx: &mut Context| {
        cx.tick_with(
            &mut showcase.ticks,
            ticks.next().expect("ticks without end"),
        );
    };
    run(&mut showcase, &mut cx);
    let stone_look = entity_field(cx.world(), pile, "look").expect("stone look");
    let label = entity_field(cx.world(), pile, "label").expect("label");
    assert_eq!(
        cx.world().get::<Name>(stone_look).expect("named").0,
        "Stone"
    );

    // Switch Stock.kind from stone (1) to wood (2).
    cx.world_mut().get_mut::<Stock>(pile).expect("stock").kind = 2;
    run(&mut showcase, &mut cx);
    assert!(
        !cx.world().contains(stone_look),
        "old stone look despawned on kind change"
    );
    let wood_look = entity_field(cx.world(), pile, "look").expect("wood look");
    assert_eq!(cx.world().get::<Name>(wood_look).expect("named").0, "Wood");
    assert_eq!(cx.world().parent(wood_look).expect("alive"), Some(ground));
    assert!(cx.world().get::<Stands>(wood_look).is_some());
    assert_eq!(
        entity_field(cx.world(), pile, "label"),
        Some(label),
        "label stays alive across look replacement"
    );

    // Externally despawn Pile.look while Pile.label stays alive -> respawns cleanly.
    cx.world_mut().despawn(wood_look).expect("despawned");
    run(&mut showcase, &mut cx);
    let respawned = entity_field(cx.world(), pile, "look").expect("respawned wood look");
    assert!(cx.world().contains(respawned));
    assert_eq!(cx.world().get::<Name>(respawned).expect("named").0, "Wood");
    assert_eq!(cx.world().parent(respawned).expect("alive"), Some(ground));
    assert!(cx.world().get::<Stands>(respawned).is_some());

    // Unknown Stock.kind despawns Pile.look and clears it to nil.
    cx.world_mut().get_mut::<Stock>(pile).expect("stock").kind = 99;
    run(&mut showcase, &mut cx);
    assert!(!cx.world().contains(respawned));
    assert_eq!(entity_field(cx.world(), pile, "look"), None);
}
