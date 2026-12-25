//! platformer, a game made with GGEngine: a side-scrolling platformer skeleton.
//!
//! The player runs with A and D, the arrows or a pad's left stick, and jumps with Space or a pad's
//! south button. It runs at full speed at once and stops dead. A held jump floats near its top. A
//! jump let go of early is cut short. One more press in the air jumps again. The player's
//! `PlatformerMotor` moves it so and has the values, and the camera follows it along the level
//! (`CameraFollow`).
//!
//! The level is in `scenes/main.ron`:
//!
//! - Coins (`Coin`) count on the HUD (`ui/hud.ui`) and go as the player touches them. The HUD shows
//!   the controls too.
//! - A platform with a `Mover` goes back and forth between two points and carries the player.
//! - Spikes (`Spikes`) and falls send the player back to the last checkpoint (`Checkpoint`) it
//!   touched, or to the start.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::CharacterController2D;
use gg_engine::prelude::*;

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game, with the engine's debug overlays. `main` runs it, its recordings replay it, and a
/// restart in place builds it again (`App::hot`).
fn app() -> App {
    let app = gg_engine::game!("platformer").hot(app);
    app.layer(Game::new()).debug_overlays()
}

/// Downward pull, in units a second squared.
const GRAVITY: f32 = -25.0;

/// The player's way through the level. Its `PlatformerMotor` moves it by the keys.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Player {
    /// Where it respawns.
    start: Vec2,
    /// The height below which it has fallen out of the level.
    fall_limit: f32,
    /// How many times it has reached the goal.
    levels_done: u32,
    /// The coins it has collected.
    coins: u32,
    /// Where a fall or spikes send it back to: the last checkpoint it touched, or else `start`.
    checkpoint: Vec2,
}

/// A hazard: a sensor box that sends a player touching it back to its checkpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
struct Spikes;

/// A sensor box that makes its own place the checkpoint of a player touching it.
/// The player comes back to its middle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
struct Checkpoint;

/// A kinematic platform that goes back and forth between two points, carrying a player on it.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Mover {
    /// One end, in the world.
    a: Vec2,
    /// The other end.
    b: Vec2,
    /// Units a second along the way.
    #[reflect(min = 0.0, default = 2.5)]
    speed: f32,
    /// Whether it goes toward `b`. Otherwise it goes toward `a`.
    to_b: bool,
}

/// A coin: a sensor box. When a player touches it, the coin goes and counts for the player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
struct Coin;

/// The sensor box that ends the level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
struct Goal;

/// What the keys and pads are bound to. The player's `PlatformerMotor` reads them by name as the
/// input left them, and recordings keep that input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Run,
    Jump,
}

/// The game's layer.
struct Game {
    actions: Actions<Act>,
    /// The HUD, from `ui/hud.ui`.
    hud: Option<GameUi>,
}

impl Game {
    fn new() -> Self {
        let mut actions = Actions::default();
        let run = |negative, positive| Binding::Axis { negative, positive };
        let keys = |negative, positive| run(Source::Key(negative), Source::Key(positive));
        let bound = actions.bind_all([
            (Act::Run, keys(Key::KeyA, Key::KeyD)),
            (Act::Run, keys(Key::ArrowLeft, Key::ArrowRight)),
            (
                Act::Run,
                run(
                    Source::PadStick(Stick::Left, Direction::Left),
                    Source::PadStick(Stick::Left, Direction::Right),
                ),
            ),
            (Act::Jump, Binding::Button(Source::Key(Key::Space))),
            (
                Act::Jump,
                Binding::Button(Source::PadButton(PadButton::South)),
            ),
        ]);
        bound.expect("each action's bindings are of one kind");
        // What `gg actions` says each control does.
        let run = "Runs the player: -1 left, 1 right; 1 is `PlatformerMotor.run_speed` units a \
                   second. Its rates, `ground_acceleration` and the rest, reach that in a tick";
        actions.describe(Act::Run, run);
        let jump = format!(
            "Jumps the player off the ground at `PlatformerMotor.jump_speed` units a second, up \
             to `coyote_time` after leaving it. A press up to `jump_buffer` before landing jumps \
             on landing. A press in the air jumps again, at that speed, up to `air_jumps` times \
             before landing. Held, gravity pulls `apex_gravity` times as hard while the player's \
             vertical speed is under `apex_speed`; let go while rising, and the speed is \
             multiplied by `jump_cut`. Gravity is {} units a second squared, times `gravity` \
             rising and `fall_gravity` falling",
            -GRAVITY
        );
        actions.describe(Act::Jump, jump);
        Self { actions, hud: None }
    }
}

impl Layer for Game {
    /// Registers what the start scene names.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.world_mut()
            .register_all::<(Player, Goal, Coin, Mover, Spikes, Checkpoint)>()?;
        #[cfg(feature = "dev")]
        cx.describe_field(
            "PlatformerMotor",
            "jump_speed",
            gg_engine::api::FieldUse {
                action: format!("{:?}", Act::Jump),
                units: "world units/s".into(),
                consumer:
                    "Play::tick calls step_physics. The motor sets the controller's upward speed."
                        .into(),
                test: "the_player_runs_jumps_twice_and_the_camera_follows".into(),
            },
        )?;
        self.hud = Some(cx.add_ui("hud", "ui/hud.ui")?);
        Ok(())
    }

    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        let mut physics = Physics2D::default();
        physics.gravity = Vec2::new(0.0, GRAVITY);
        cx.world_mut().insert_resource(physics);
        cx.load_start_scene()?;
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(Play))
    }

    /// Draws the HUD: the first player's coins.
    fn update(&mut self, cx: &mut Context, _: Duration) {
        let Some(hud) = self.hud else { return };
        let (mut uis, world) = cx.uis_and_world();
        if let Some(player) = world.query::<&Player>().next() {
            hud.set(&mut uis, "coins", player.coins);
        }
        hud.draw(cx);
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // Queued as input for the next tick, which reads it.
        self.actions.event_shared(cx, event, |_| {});
        ControlFlow::Continue(())
    }
}

/// The game's ticks, which keep nothing of their own: the world holds the level and players.
struct Play;

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        move_platforms(world);
        // The player's motor runs first in the step, by the actions as the input left them.
        step_physics(world);
        finish(world);
        step_cameras(world);
    }
}

/// Sets each mover's velocity toward the end it goes to, turning it round on arrival.
///
/// A mover a player stands on carries it, as its controller goes with kinematic bodies.
fn move_platforms(world: &mut World) {
    let dt = Tick::SECONDS;
    for (mover, at, body) in world.query_mut::<(&mut Mover, &Transform, &mut RigidBody2D)>() {
        let target = if mover.to_b { mover.b } else { mover.a };
        let delta = target - at.xy();
        if delta.length() <= mover.speed * dt {
            // The tick's step ends exactly on the end, so the next step starts back from it.
            body.velocity = delta / dt;
            mover.to_b = !mover.to_b;
        } else {
            body.velocity = delta.normalize() * mover.speed;
        }
    }
}

/// Handles what players touch, and players that fell out of the level.
///
/// - Collects the coins players touch.
/// - Makes checkpoints of the checkpoints players reach.
/// - Respawns players that fell out of the level, touched spikes or touched the goal.
///
/// Like the goal, what one player touches happens to every player.
fn finish(world: &mut World) {
    let mut reached = false;
    let mut spiked = false;
    let mut checkpoint = None;
    let mut coins = 0;
    // The world's queue of edits, out of the world while its contacts are read, so each coin
    // touched goes once they're read. It keeps its memory.
    let mut later = std::mem::take(world.deferred());
    for contact in world.contacts() {
        let [a, b] = contact.entities;
        let goal = |e| world.get::<Goal>(e).is_some();
        let player = |e| world.get::<Player>(e).is_some();
        reached |= (goal(a) && player(b)) || (goal(b) && player(a));
        for (touched, by) in [(a, b), (b, a)] {
            if !player(by) {
                continue;
            }
            spiked |= world.get::<Spikes>(touched).is_some();
            if world.get::<Checkpoint>(touched).is_some() {
                checkpoint = world.get::<Transform>(touched).map(Transform::xy);
            }
            if world.get::<Coin>(touched).is_some() {
                later.despawn(touched);
                coins += 1;
            }
        }
    }
    *world.deferred() = later;
    world.apply_deferred();
    let mut back = Vec::new();
    let players =
        world.query_mut::<(Entity, &mut Player, &Transform, &mut CharacterController2D)>();
    for (entity, player, at, controller) in players {
        if coins > 0 {
            player.coins += coins;
            info!(coins = player.coins, "Coin collected");
        }
        if reached {
            player.levels_done += 1;
            player.checkpoint = player.start;
            info!(levels_done = player.levels_done, "Goal reached");
        } else if let Some(at) = checkpoint
            && at != player.checkpoint
        {
            player.checkpoint = at;
            info!(x = at.x, y = at.y, "Checkpoint reached");
        }
        let fell = at.translation.y < f64::from(player.fall_limit);
        if spiked {
            info!(x = at.translation.x, "Spiked");
        }
        if reached || spiked || fell {
            let mut to = *at;
            to.translation.x = f64::from(player.checkpoint.x);
            to.translation.y = f64::from(player.checkpoint.y);
            back.push((entity, to));
            controller.velocity = Vec2::ZERO;
        }
    }
    for (player, to) in back {
        world.teleport(player, to).expect("a player");
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gg_engine::PlatformerMotor;

    use super::*;

    /// The game's directory.
    fn dir() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// A context with the start scene loaded, as the game's `load` and `try_attach` make it, the
    /// layer and its ticks.
    fn loaded() -> (Context, Game, Ticks) {
        let mut cx = Context::seeded(1).root(dir());
        let mut game = Game::new();
        game.load(&mut cx).expect("loaded");
        let mut physics = Physics2D::default();
        physics.gravity = Vec2::new(0.0, GRAVITY);
        cx.world_mut().insert_resource(physics);
        cx.load_scene_file(dir().join("scenes/main.ron"))
            .expect("the scene loads");
        let ticks = game.ticks().expect("it ticks");
        (cx, game, ticks)
    }

    /// Runs `game`'s ticks `count` times on the input queued, from tick `from`.
    fn run(cx: &mut Context, game: &mut Ticks, from: u64, count: u64) {
        for number in from..from + count {
            cx.tick_with(game, Tick { number });
        }
    }

    /// Presses or lets go of `key`, as the window would.
    fn key(cx: &mut Context, game: &mut Game, key: Key, pressed: bool) {
        let event = Event::Key {
            key,
            pressed,
            repeat: false,
        };
        let _ = game.event(cx, &event);
    }

    /// The player's place and controller.
    fn player(world: &World) -> (Vec2, CharacterController2D) {
        let (_, at, controller) = world
            .query::<(&Player, &Transform, &CharacterController2D)>()
            .next()
            .expect("a player");
        (at.xy(), *controller)
    }

    /// The start scene saves to its own bytes, so a `gg scene save` changes only what was edited.
    #[test]
    fn the_scene_saves_as_it_is() {
        Context::assert_start_scene_saves(dir(), &mut Game::new());
    }

    /// The player lands, runs right by the keys, jumps from the ground and again in the air, and
    /// the camera follows it.
    #[test]
    fn the_player_runs_jumps_twice_and_the_camera_follows() {
        let (mut cx, mut game, mut ticks) = loaded();
        run(&mut cx, &mut ticks, 0, 32);
        let (start, landed) = player(cx.world());
        assert!(landed.grounded, "it lands: {landed:?}");
        key(&mut cx, &mut game, Key::KeyD, true);
        run(&mut cx, &mut ticks, 32, 32);
        let (ran, _) = player(cx.world());
        // Half a second at 6 units a second.
        assert!(ran.x > start.x + 2.5, "{start} to {ran}");
        key(&mut cx, &mut game, Key::KeyD, false);
        key(&mut cx, &mut game, Key::Space, true);
        run(&mut cx, &mut ticks, 64, 1);
        let (_, jumping) = player(cx.world());
        assert!(!jumping.grounded && jumping.velocity.y > 5.0, "{jumping:?}");
        key(&mut cx, &mut game, Key::Space, false);
        run(&mut cx, &mut ticks, 65, 8);
        let (_, airborne) = player(cx.world());
        assert!(!airborne.grounded);
        key(&mut cx, &mut game, Key::Space, true);
        run(&mut cx, &mut ticks, 73, 1);
        let (_, second) = player(cx.world());
        assert!(second.velocity.y > airborne.velocity.y, "{second:?}");
        let (_, jumped) = (cx.world().query::<(&Player, &PlatformerMotor)>())
            .next()
            .expect("a player");
        assert_eq!(jumped.air_jumps_left, 0, "jumped again in the air");
        // The camera closes on the player, 10 units in front of the level.
        run(&mut cx, &mut ticks, 74, 64);
        let (at, _) = player(cx.world());
        let (_, camera) = (cx.world().query::<(&Camera, &Transform)>())
            .next()
            .expect("a camera");
        assert!(
            (camera.xy().x - at.x).abs() < 0.5,
            "{} to {at}",
            camera.xy()
        );
        assert!((camera.translation.z - 10.0).abs() < 1e-6, "{camera:?}");
    }

    /// A moving platform carries the player standing on it.
    #[test]
    fn a_mover_carries_the_player_on_it() {
        let (mut cx, _, mut ticks) = loaded();
        let world = cx.world_mut();
        let (mover, top) = (world.query::<(Entity, &Mover, &Transform)>())
            .next()
            .map(|(mover, _, at)| (mover, at.translation + DVec3::Y * 0.8))
            .expect("a mover");
        for (_, placed) in world.query_mut::<(&Player, &mut Transform)>() {
            placed.translation.x = top.x;
            placed.translation.y = top.y;
        }
        run(&mut cx, &mut ticks, 0, 16);
        let (on, standing) = player(cx.world());
        let was = cx.world().get::<Transform>(mover).expect("placed").xy();
        assert!(standing.grounded, "{standing:?}");
        run(&mut cx, &mut ticks, 16, 32);
        let (carried, _) = player(cx.world());
        let went = cx.world().get::<Transform>(mover).expect("placed").xy() - was;
        assert!(went.length() > 0.5, "the mover moves: {went}");
        assert!(
            ((carried - on) - went).length() < 0.05,
            "{on} to {carried}, by {went}"
        );
    }

    /// A coin of the level that the player touches goes and counts.
    #[test]
    fn a_coin_touched_goes_and_counts() {
        let (mut cx, _, mut ticks) = loaded();
        let world = cx.world_mut();
        let (coin, at) = (world.query::<(Entity, &Coin, &Transform)>())
            .next()
            .map(|(coin, _, at)| (coin, at.translation))
            .expect("a coin");
        for (_, placed) in world.query_mut::<(&Player, &mut Transform)>() {
            placed.translation = at;
        }
        run(&mut cx, &mut ticks, 0, 2);
        assert!(!cx.world().contains(coin), "taken");
        let taker = cx.world().query::<&Player>().next().expect("a player");
        assert_eq!(taker.coins, 1);
    }
}
