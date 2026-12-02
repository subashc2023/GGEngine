//! The game's tests: its floors load, and its scripts play as `scripts/` says.

use std::fs;
use std::path::{Path, PathBuf};

use gg_engine::reflect::Value;

use super::*;

/// The game's project's directory.
fn dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The floors, by name.
fn floors() -> Vec<PathBuf> {
    let listed = fs::read_dir(dir().join("scenes")).expect("the scenes folder");
    let mut floors: Vec<PathBuf> = (listed.map(|entry| entry.expect("an entry").path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "ron"))
        .collect();
    floors.sort();
    floors
}

/// A run of the layer's ticks on a context the game loaded, as its `load` loads it.
struct Play {
    cx: Context,
    game: Game,
    ticks: u64,
}

impl Play {
    /// The game with floor `number` loaded.
    fn floor(number: u32) -> Self {
        let mut cx = Context::seeded(1).root(dir());
        let mut game = Game::new();
        game.load(&mut cx).expect("loaded");
        let path = dir().join(format!("scenes/floor{number}.ron"));
        cx.load_scene_file(path).expect("the floor loads");
        Self { cx, game, ticks: 0 }
    }

    /// Runs `seconds` of ticks on the input queued.
    fn run(&mut self, seconds: f32) {
        for _ in 0..(seconds * 64.0).round() as u64 {
            let tick = Tick { number: self.ticks };
            self.cx.tick_layer(&mut self.game, tick);
            self.ticks += 1;
        }
    }

    /// Presses or lets go of `key`, as the window would.
    fn key(&mut self, key: Key, pressed: bool) {
        let event = Event::Key {
            key,
            pressed,
            repeat: false,
        };
        let _ = self.game.event(&mut self.cx, &event);
    }

    /// Presses `key` and lets go of it before the next tick.
    fn tap(&mut self, key: Key) {
        self.key(key, true);
        self.key(key, false);
    }

    fn world(&self) -> &World {
        self.cx.world()
    }

    /// The entity named `name`.
    fn named(&self, name: &str) -> Entity {
        let world = self.world();
        let mut named = world.query::<(Entity, &Name)>();
        let found = named.find(|(_, named)| named.0 == name);
        found.map(|(entity, _)| entity).expect("named")
    }

    /// Where `entity` is, across and up.
    fn at(&self, entity: Entity) -> Vec2 {
        let at = self.world().get::<Transform>(entity).expect("placed");
        at.translation.truncate().as_vec2()
    }

    /// The hero's `field`.
    fn hero(&self, field: &str) -> Value {
        let hero = self.named("Hero");
        self.world()
            .get_field(hero, "Hero", field)
            .expect("a field")
    }

    /// Puts `entity` at `x`, `y`, keeping its z.
    fn put(&mut self, entity: Entity, x: f64, y: f64) {
        let world = self.cx.world_mut();
        let at = world.get_mut::<Transform>(entity).expect("placed");
        at.translation.x = x;
        at.translation.y = y;
    }

    /// Takes every foe out, so a test meets only those it puts back.
    fn without_foes(&mut self) {
        let world = self.cx.world_mut();
        let foes: Vec<Entity> = (world.query::<(Entity, &Name)>())
            .filter(|(_, name)| ["Slime", "Bat", "Skeleton"].contains(&name.0.as_str()))
            .map(|(entity, _)| entity)
            .collect();
        for foe in foes {
            world.despawn(foe).expect("alive");
        }
    }
}

/// Every floor loads, with the textures, prefabs and scripts' components it names, and saves to
/// its own bytes.
#[test]
fn every_floor_loads_and_saves_as_it_is() {
    let floors = floors();
    assert_eq!(floors.len(), 2, "{floors:?}");
    for (number, path) in (1..).zip(floors) {
        let text = fs::read_to_string(&path).expect("the floor");
        let play = Play::floor(number);
        let roots: Vec<Entity> = play.world().roots().collect();
        let saved = play.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{}", path.display());
    }
}

/// The hero walks until the room's wall stops it, its body's edge at the wall's face.
#[test]
fn walls_stop_the_hero() {
    let mut play = Play::floor(1);
    play.without_foes();
    play.key(Key::KeyA, true);
    play.run(3.0);
    let hero = play.named("Hero");
    let x = play.at(hero).x;
    // The start room's inside starts at x 2, and the hero's body is 0.3 across from its middle.
    assert!((2.28..2.35).contains(&x), "{x}");
}

/// Swings beside a slime kill it in its two hits, and it leaves a puff of smoke.
#[test]
fn swings_kill_a_slime() {
    let mut play = Play::floor(1);
    play.without_foes();
    let hero = play.named("Hero");
    play.put(hero, 5.5, -3.5);
    let prefab = (play.cx.add_prefab("slime", "prefabs/slime.prefab")).expect("the prefab");
    let at = Transform::from_xyz(6.4, -3.5, 0.2);
    let slime = prefab.spawn(play.cx.world_mut(), at).expect("a slime");
    // Faces right, then swings each time the last is done.
    play.key(Key::KeyD, true);
    play.run(0.05);
    play.key(Key::KeyD, false);
    for _ in 0..12 {
        if !play.world().contains(slime) {
            break;
        }
        play.tap(Key::Space);
        play.run(0.35);
    }
    assert!(!play.world().contains(slime), "the slime still lives");
}

/// A key from a chest opens the locked door, and the stairs ask for the next floor, which takes
/// the hero's coins.
#[test]
fn a_key_opens_the_door_and_the_stairs_go_down() {
    let mut play = Play::floor(1);
    play.without_foes();
    let hero = play.named("Hero");
    // The key's chest, in the bats' room. A swing beside it opens it, and the key drops below.
    play.put(hero, 12.5, -20.5);
    play.key(Key::KeyD, true);
    play.run(0.05);
    play.key(Key::KeyD, false);
    play.tap(Key::Space);
    play.run(0.5);
    play.put(hero, 13.5, -21.4);
    play.run(0.5);
    assert_eq!(play.hero("keys"), Value::F64(1.0));
    // The locked door, from the corridor above it.
    play.put(hero, 26.5, -12.5);
    play.key(Key::KeyS, true);
    play.run(1.0);
    play.key(Key::KeyS, false);
    assert_eq!(play.hero("keys"), Value::F64(0.0));
    assert!(
        play.at(hero).y < -14.0,
        "through the door: {}",
        play.at(hero).y
    );
    // The stairs.
    let world = play.cx.world_mut();
    world
        .set_field(hero, "Hero", "coins", &Value::F64(3.0))
        .expect("set");
    let stairs = play.named("Stairs");
    let at = play.at(stairs);
    play.put(hero, at.x.into(), at.y.into());
    play.run(0.1);
    assert_eq!(play.world().scene_asked(), Some("scenes/floor2.ron"));
    // The next floor, as a scene change brings it: the world's saves stay.
    let world = play.cx.world_mut();
    world.clear();
    play.cx
        .load_scene_file(dir().join("scenes/floor2.ron"))
        .expect("floor 2 loads");
    play.run(0.1);
    assert_eq!(play.hero("floor"), Value::F64(2.0));
    assert_eq!(play.hero("coins"), Value::F64(3.0));
}
