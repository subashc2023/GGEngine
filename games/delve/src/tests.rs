//! The game's tests: its floors load, and its scripts play as `scripts/` says.

use std::fs;
use std::path::{Path, PathBuf};

use gg_engine::reflect::Value;
use gg_engine::{Owner, SessionPhase, SessionStatus};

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

    /// Has the keys pressed next be player `player`'s, as that player's run would feed them.
    fn as_player(&mut self, player: u8) {
        let status = SessionStatus::new("TEST", player, SessionPhase::Playing);
        self.cx.set_session(Some(status));
    }

    /// Player `player`'s hero, if it has one.
    fn hero_of(&self, player: u8) -> Option<Entity> {
        let world = self.world();
        let mut heroes = world.query::<(Entity, &Name)>();
        let owner = |hero: Entity| world.get::<Owner>(hero).map_or(0, |owner| owner.player);
        let found = heroes.find(|&(hero, name)| name.0 == "Hero" && owner(hero) == player);
        found.map(|(hero, _)| hero)
    }

    /// Hero `hero`'s `field`.
    fn field(&self, hero: Entity, field: &str) -> Value {
        self.world()
            .get_field(hero, "Hero", field)
            .expect("a field")
    }

    /// Whether `hero` is downed.
    fn downed(&self, hero: Entity) -> bool {
        self.world().get_field(hero, "Downed", "revive").is_ok()
    }

    /// Player 1 joins by pressing Attack, and the keys go back to player 0.
    fn join(&mut self) -> Entity {
        self.as_player(1);
        self.tap(Key::Space);
        self.run(0.1);
        self.as_player(0);
        self.hero_of(1).expect("player 1's hero")
    }

    /// Spawns a slime at `x`, `y`.
    fn slime(&mut self, x: f64, y: f64) -> Entity {
        let prefab = (self.cx.add_prefab("slime", "prefabs/slime.prefab")).expect("the prefab");
        let at = Transform::from_xyz(x, y, 0.2);
        prefab.spawn(self.cx.world_mut(), at).expect("a slime")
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

/// In a session, player 1 joins by pressing Attack: its hero comes in beside player 0's, with a
/// camera player 1 owns that follows it, and walks by player 1's keys alone.
#[test]
fn a_second_player_joins_and_walks_its_own_hero() {
    let mut play = Play::floor(1);
    play.without_foes();
    assert_eq!(play.hero_of(1), None, "no one has joined");
    let first = play.hero_of(0).expect("player 0's hero");
    let second = play.join();
    let world = play.world();
    let mut cameras = world.query::<(Entity, &CameraFollow, &Camera)>();
    let theirs = cameras.find(|(_, follow, _)| follow.target == Some(second));
    let (camera, _, seen) = theirs.expect("a camera follows player 1's hero");
    assert_eq!(
        world.get::<Owner>(camera).map(|owner| owner.player),
        Some(1)
    );
    assert!(!seen.primary, "player 0's camera stays the primary one");
    // Player 1 walks right; player 0's hero stays.
    let (was_first, was_second) = (play.at(first), play.at(second));
    play.as_player(1);
    play.key(Key::KeyD, true);
    play.as_player(0);
    play.run(0.25);
    assert!(
        play.at(second).x > was_second.x + 0.5,
        "player 1's hero walked"
    );
    assert_eq!(play.at(first), was_first, "player 0's hero stayed");
}

/// A hero at no health is downed while its partner is up. Its partner standing beside it gets it
/// back up with two hearts.
#[test]
fn a_partner_gets_a_downed_hero_up() {
    let mut play = Play::floor(1);
    play.without_foes();
    let first = play.hero_of(0).expect("player 0's hero");
    let second = play.join();
    play.put(first, 5.5, -8.5);
    play.put(second, 9.5, -3.5);
    let world = play.cx.world_mut();
    world
        .set_field(second, "Hero", "health", &Value::F64(1.0))
        .expect("set");
    let slime = play.slime(9.9, -3.5);
    play.run(0.3);
    assert!(play.downed(second), "player 1's hero is down");
    assert!(!play.downed(first));
    assert_eq!(play.world().scene_asked(), None, "player 0's hero is up");
    play.cx.world_mut().despawn(slime).expect("alive");
    play.put(first, 9.0, -3.5);
    play.run(1.0);
    assert!(play.downed(second), "not yet");
    play.run(1.2);
    assert!(!play.downed(second), "back up");
    assert_eq!(play.field(second, "health"), Value::F64(4.0));
}

/// Once both heroes are down, the run starts over at floor 1.
#[test]
fn both_heroes_down_start_over() {
    let mut play = Play::floor(1);
    play.without_foes();
    let first = play.hero_of(0).expect("player 0's hero");
    let second = play.join();
    for hero in [first, second] {
        play.put(hero, 9.5, -3.5);
        let world = play.cx.world_mut();
        world
            .set_field(hero, "Hero", "health", &Value::F64(1.0))
            .expect("set");
    }
    play.slime(9.9, -3.5);
    play.run(0.5);
    assert!(play.downed(first) && play.downed(second));
    play.run(2.6);
    assert_eq!(play.world().scene_asked(), Some("scenes/floor1.ron"));
}

/// The stairs take both heroes down, each with its own coins, and player 1's comes in again on
/// the next floor.
#[test]
fn the_stairs_take_both_heroes_down() {
    let mut play = Play::floor(1);
    play.without_foes();
    let first = play.hero_of(0).expect("player 0's hero");
    let second = play.join();
    for (hero, coins) in [(first, 2.0), (second, 5.0)] {
        let world = play.cx.world_mut();
        world
            .set_field(hero, "Hero", "coins", &Value::F64(coins))
            .expect("set");
    }
    let stairs = play.named("Stairs");
    let at = play.at(stairs);
    play.put(second, at.x.into(), at.y.into());
    play.run(0.1);
    assert_eq!(play.world().scene_asked(), Some("scenes/floor2.ron"));
    let world = play.cx.world_mut();
    world.clear();
    play.cx
        .load_scene_file(dir().join("scenes/floor2.ron"))
        .expect("floor 2 loads");
    play.run(0.1);
    let first = play.hero_of(0).expect("player 0's hero");
    let second = play.hero_of(1).expect("player 1's hero, come in again");
    assert_eq!(play.field(first, "coins"), Value::F64(2.0));
    assert_eq!(play.field(second, "coins"), Value::F64(5.0));
    assert_eq!(play.field(second, "floor"), Value::F64(2.0));
}

/// Escape opens the menu, which takes the keys while the hero stands. Join's page takes a code,
/// and one that isn't a code starts no session. Escape goes back, then closes the menu.
#[test]
fn the_menu_joins_by_a_code_and_takes_the_keys_while_open() {
    let mut play = Play::floor(1);
    play.without_foes();
    let hero = play.named("Hero");
    let was = play.at(hero);
    play.tap(Key::Escape);
    assert!(play.game.menu.open());
    let ui = play.game.menu.ui();
    let focused = |play: &mut Play| ui.focused(&mut play.cx).as_deref().map(str::to_owned);
    assert_eq!(focused(&mut play).as_deref(), Some("resume"));
    // Down moves the focus, not the hero.
    play.tap(Key::ArrowDown);
    play.tap(Key::ArrowDown);
    play.run(0.25);
    assert_eq!(play.at(hero), was, "the hero stood");
    assert_eq!(focused(&mut play).as_deref(), Some("join"));
    play.tap(Key::Enter);
    assert_eq!(focused(&mut play).as_deref(), Some("code"));
    let _ = play.game.event(&mut play.cx, &Event::Paste("not a code"));
    play.tap(Key::Enter);
    assert!(play.cx.session().is_none(), "no session for a bad code");
    assert_eq!(
        focused(&mut play).as_deref(),
        Some("code"),
        "still on Join's page"
    );
    play.tap(Key::Escape);
    assert_eq!(focused(&mut play).as_deref(), Some("resume"));
    play.tap(Key::Escape);
    assert!(!play.game.menu.open());
    // The hero walks again.
    play.key(Key::KeyD, true);
    play.run(0.25);
    assert!(play.at(hero).x > was.x, "the hero walked");
}
