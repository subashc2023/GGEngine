//! topdown, a game made with GGEngine.
//!
//! A top-down twin-stick shooter.
//!
//! - WASD, the arrows or a pad's left stick move the player.
//! - The mouse or a pad's right stick aims.
//! - The left button or right trigger fires.
//! - Shift or a pad's east button dashes, once a second.
//!
//! Enemies come in waves from the room's edges, each wave bigger than the last, and walk at the
//! player. It takes three shots to bring one down, and one in four leaves a pickup. A touch costs
//! one of the player's three lives, and a pickup gives one back. At zero lives the run starts over
//! from wave 1.
//!
//! The HUD shows the wave, the score, the lives and the controls (`ui/hud.ui`). The room, the player and the
//! camera that follows it (`CameraFollow`) are in `scenes/main.ron`, which a development build
//! applies as it's saved.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

use std::mem;
use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::prelude::*;

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game, with the engine's debug overlays.
/// `main` runs it, its recordings replay it, and a restart in place builds it again (`App::hot`).
fn app() -> App {
    let app = gg_engine::game!("topdown").hot(app);
    app.layer(Game::new()).debug_overlays()
}

/// Where the player starts, and goes back to when a run starts over.
const START: Vec2 = Vec2::new(0.0, 0.0);

/// The Enemy aim overlay's lines: linear RGBA.
const AIM: Vec4 = Vec4::new(1.0, 0.25, 0.2, 0.8);

/// An enemy's colour, and the white it flashes.
const ENEMY_COLOR: Vec4 = Vec4::new(0.95, 0.3, 0.25, 1.0);
const FLASH_COLOR: Vec4 = Vec4::new(1.0, 1.0, 1.0, 1.0);

/// Hits an enemy takes, the ticks it flashes after one, and the speed a hit knocks it back at.
/// Each tick keeps `KNOCK_KEPT` of the knock's speed.
const ENEMY_HITS: u32 = 3;
const FLASH_TICKS: u32 = 8;
const KNOCK_SPEED: f32 = 7.0;
const KNOCK_KEPT: f32 = 0.82;

/// A dash's speed in units a second and its length in ticks, and the ticks before the next.
const DASH_SPEED: f32 = 18.0;
const DASH_TICKS: u32 = 8;
const DASH_COOLDOWN: u32 = 64;

/// A wave's enemies: `WAVE_BASE` and `WAVE_STEP` for each wave number.
/// They come in `SPAWN_EVERY` ticks apart. The first comes `WAVE_PAUSE` ticks after the last wave
/// ended.
const WAVE_BASE: u32 = 2;
const WAVE_STEP: u32 = 2;
const SPAWN_EVERY: u32 = 24;
const WAVE_PAUSE: u32 = 96;

/// An enemy's speed, and the points it's worth.
const ENEMY_SPEED: f32 = 1.4;
const ENEMY_POINTS: u32 = 10;

/// Where enemies come in from: the room's edges, in from its walls by half an enemy.
const EDGE: Vec2 = Vec2::new(7.3, 5.3);

/// The player's colour, the lives it starts with and the most it has, the ticks a touch leaves it
/// unhurt (and blinking), and the speed a touch bumps its enemy away at.
const PLAYER_COLOR: Vec4 = Vec4::new(0.2, 0.6, 1.0, 1.0);
const LIVES: u32 = 3;
const HURT_TICKS: u32 = 96;
const BUMP_SPEED: f32 = 9.0;

/// The chance an enemy that dies leaves a pickup, and how near the player takes it.
const DROP_CHANCE: f32 = 0.25;
const PICKUP_REACH: f32 = 0.7;

/// A shot's speed in units a second, its lifetime in ticks (about 1.4 s), its size, and the ticks
/// between shots.
const SHOT_SPEED: f32 = 22.0;
const SHOT_TICKS: u32 = 90;
const SHOT_SIZE: f32 = 0.2;
const SHOT_EVERY: u32 = 8;

/// Collision groups, as the scene's colliders set them.
/// The player is 1, and only enemies and walls meet it. A shot meets only enemies and walls.
const PLAYER: u32 = 1;
const ENEMY: u32 = 2;
const WALL: u32 = 4;
const SHOT: u32 = 8;

/// What the player steers and shoots with.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Player {
    #[reflect(min = 0.0, default = 5.0)]
    speed: f32,
    /// As the last steer set it, of length at most 1.
    heading: Vec2,
    /// Which way shots go, of length 1.
    aim: Vec2,
    /// Whether the trigger is held.
    firing: bool,
    /// Ticks until the next shot.
    cooldown: u32,
    /// Ticks the dash has left.
    dash: u32,
    /// Which way the dash goes, of length 1 while it lasts.
    dash_heading: Vec2,
    /// Ticks until the next dash may start.
    dash_cooldown: u32,
    /// Ticks after a touch in which another costs nothing.
    hurt: u32,
}

/// Walks at the player.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Enemy {
    #[reflect(min = 0.0, default = 2.0)]
    speed: f32,
    /// Hits it has left.
    #[reflect(min = 0, default = 3)]
    health: u32,
    /// Ticks it still shows white, from its last hit.
    flash: u32,
    /// The speed its last hits pushed it at, added to its own and dying away.
    knock: Vec2,
}

/// The run's waves and score, which the HUD shows.
/// They're kept in the world so a restart keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Run {
    /// The wave under way, 0 before the first.
    wave: u32,
    score: u32,
    /// Lives left: at zero the run starts over.
    lives: u32,
    /// Enemies of this wave that are still to come in.
    waiting: u32,
    /// Ticks until the next enemy comes in, or the next wave starts.
    timer: u32,
    /// Where the enemies come in.
    rng: Rng,
}

/// Gives the player back a life when it's touched.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Pickup {
    /// Lives it gives.
    #[reflect(min = 1, default = 1)]
    lives: u32,
}

/// A shot, with the ticks it has left.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Shot {
    ticks: u32,
    /// Its direction of travel, of length 1.
    heading: Vec2,
}

/// What the cursor does, applied at the next tick. Recordings keep it. The keys, sticks and
/// buttons are actions, which ticks read as the input left them (`World::action_state`).
#[derive(Clone, Debug, PartialEq, Reflect)]
enum Command {
    /// Aims every player along `aim`, a unit vector.
    Aim { aim: Vec2 },
}

/// What the keys, mouse and pads are bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Steer,
    AimStick,
    Fire,
    Dash,
}

/// The game's layer.
struct Game {
    actions: Actions<Act>,
    commands: Queue<Command>,
    /// The HUD, from `ui/hud.ui`.
    hud: Option<GameUi>,
    /// The enemies' places, for the Enemy aim overlay, kept to reuse its memory.
    enemies_at: Vec<Vec3>,
}

/// The game's ticks: the aims, then the players and enemies, the waves, the shots, the step and
/// what it touched, and the camera.
struct Play {
    commands: Queued<Command>,
    /// The enemies that touched the player this tick, kept to reuse its memory. The world's
    /// contacts are read while they're found, so they can't be changed until after.
    touched: Vec<Entity>,
    /// The enemies shots hit this tick, and the knock each shot gives, kept like `touched`.
    struck: Vec<(Entity, Vec2)>,
}

impl Game {
    fn new() -> Self {
        let mut actions = Actions::default();
        let steer = [Binding::WASD, Binding::ARROWS, Binding::stick(Stick::Left)];
        let fire = [
            Binding::Button(Source::Button(MouseButton::Left)),
            Binding::Button(Source::PadButton(PadButton::RightTrigger)),
        ];
        let dash = [
            Binding::Button(Source::Key(Key::ShiftLeft)),
            Binding::Button(Source::Key(Key::ShiftRight)),
            Binding::Button(Source::PadButton(PadButton::East)),
        ];
        let bound = actions.bind_all(
            steer
                .map(|binding| (Act::Steer, binding))
                .into_iter()
                .chain([(Act::AimStick, Binding::stick(Stick::Right))])
                .chain(fire.map(|binding| (Act::Fire, binding)))
                .chain(dash.map(|binding| (Act::Dash, binding))),
        );
        bound.expect("the bindings are of one kind each, of other sources");
        // What `gg actions` says each control does.
        let walk = "Walks the player: [x, y], right and up the screen; 1 is `Player.speed` units \
                    a second";
        actions.describe(Act::Steer, walk);
        let stick = "Aims the player along the right stick's [x, y], right and up, once the stick \
                     is pushed past 0.3; a weaker push keeps the aim";
        actions.describe(Act::AimStick, stick);
        // No numbers: editing a constant that `new` reads restarts the game in place, and a value
        // being tuned shouldn't do that.
        let shoot = "Held, fires shots along the aim, every `SHOT_EVERY` ticks, at `SHOT_SPEED` \
                     units a second. A shot takes a hit off the `Enemy` it hits, flashes and \
                     pushes it, and vanishes";
        actions.describe(Act::Fire, shoot);
        let dash = "Dashes the player in a short burst the way it's moving, along the aim at rest. \
                    It can dash again about a second after a dash starts";
        actions.describe(Act::Dash, dash);
        let cursor = "Aims the player at the point of the ground under the cursor, each time the \
                      cursor moves, until the right stick aims again";
        actions.describe_control(Control::Cursor, cursor);
        Self {
            actions,
            commands: Queue::new(),
            hud: None,
            enemies_at: Vec::new(),
        }
    }
}

impl Layer for Game {
    /// Registers the game's components, which the start scene names.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.world_mut()
            .register_all::<(Player, Enemy, Shot, Run, Pickup)>()?;
        self.hud = Some(cx.add_ui("hud", "ui/hud.ui")?);
        Ok(())
    }

    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        // No gravity: the room is seen from above.
        let mut physics = Physics2D::default();
        physics.gravity = Vec2::ZERO;
        cx.world_mut().insert_resource(physics);
        cx.load_start_scene()?;
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(Play {
            commands: self.commands.queued(),
            touched: Vec::new(),
            struck: Vec::new(),
        }))
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    /// Draws the game's own debug overlay, Enemy aim, while it's on.
    /// The overlay is a line from each enemy to the player it walks at. The overlays' bar lists it
    /// under Game.
    fn update(&mut self, cx: &mut Context, _: Duration) {
        self.draw_hud(cx);
        if !cx.debug_overlay("Enemy aim") {
            return;
        }
        let player = cx.world().query::<(&Player, &Transform)>().next();
        let Some(player) = player.map(|(_, at)| at.translation.as_vec3()) else {
            return;
        };
        self.enemies_at.clear();
        let enemies = cx.world().query::<(&Enemy, &Transform)>();
        (self.enemies_at).extend(enemies.map(|(_, at)| at.translation.as_vec3()));
        for &enemy in &self.enemies_at {
            cx.draw_line(enemy, player, AIM, 2.0);
        }
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // Queued as input for the next tick, which reads it.
        self.actions.event_shared(cx, event, |_| {});
        // The aim is from the player to the world point under the cursor, wherever the camera is.
        if let Event::CursorMoved { x, y } = *event {
            let hit = (cx.ray([x, y])).and_then(|ray| ray.meets_plane(DVec3::ZERO, Vec3::Z));
            let player = cx.world().query::<(&Player, &Transform)>().next();
            if let (Some(hit), Some((_, at))) = (hit, player) {
                let aim = (hit - at.translation).truncate().as_vec2();
                if aim.length() > 0.01 {
                    self.commands.push(Command::Aim {
                        aim: aim.normalize(),
                    });
                }
            }
        }
        ControlFlow::Continue(())
    }
}

impl Game {
    /// Gives the HUD the run's numbers, and draws it.
    fn draw_hud(&mut self, cx: &mut Context) {
        let Some(hud) = self.hud else { return };
        let (mut uis, world) = cx.uis_and_world();
        if let Some(run) = world.query::<&Run>().next() {
            hud.set(&mut uis, "wave", run.wave.max(1));
            hud.set(&mut uis, "score", run.score);
            hud.set(&mut uis, "lives", run.lives);
            hud.set(&mut uis, "most", LIVES);
        }
        hud.draw(cx);
    }
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        let _zone = gg_engine::zone!();
        for command in self.commands.drain() {
            let Command::Aim { aim } = command;
            for player in world.query_mut::<&mut Player>() {
                player.aim = aim;
            }
        }
        // The actions as the input left them. The run's player is 0 outside a session.
        let heading = world.action_state(0, Act::Steer).value;
        let stick = world.action_state(0, Act::AimStick).value;
        let firing = world.action_state(0, Act::Fire).held();
        let dash = world.action_state(0, Act::Dash).pressed;
        let mut target = None;
        let players = world.query_mut::<(&mut Player, &mut RigidBody2D, &Transform, &mut Sprite)>();
        for (player, body, at, sprite) in players {
            player.heading = heading;
            if stick.length() > 0.3 {
                player.aim = stick.normalize();
            }
            player.firing = firing;
            if dash && player.dash_cooldown == 0 {
                let moving = player.heading.length() > 0.1;
                let way = if moving { player.heading } else { player.aim };
                player.dash_heading = way.normalize_or_zero();
                player.dash = DASH_TICKS;
                player.dash_cooldown = DASH_COOLDOWN;
            }
            player.dash_cooldown = player.dash_cooldown.saturating_sub(1);
            // Blinks while a touch can't cost another life.
            let blink = player.hurt > 0 && player.hurt / 8 % 2 == 0;
            sprite.color = PLAYER_COLOR * Vec4::new(1.0, 1.0, 1.0, if blink { 0.3 } else { 1.0 });
            player.hurt = player.hurt.saturating_sub(1);
            body.velocity = if player.dash > 0 {
                player.dash -= 1;
                player.dash_heading * DASH_SPEED
            } else {
                player.heading * player.speed
            };
            target = target.or(Some(at.xy()));
        }
        let enemies = world.query_mut::<(&mut Enemy, &mut RigidBody2D, &Transform, &mut Sprite)>();
        for (enemy, body, at, sprite) in enemies {
            let toward = target.map_or(Vec2::ZERO, |target| (target - at.xy()).normalize_or_zero());
            body.velocity = toward * enemy.speed + enemy.knock;
            enemy.knock *= KNOCK_KEPT;
            sprite.color = if enemy.flash > 0 {
                FLASH_COLOR
            } else {
                ENEMY_COLOR
            };
            enemy.flash = enemy.flash.saturating_sub(1);
        }
        self.waves(world);
        shoot(world);
        step_physics(world);
        self.hit(world, target);
        // Last, so the camera ends the tick over the player, after a run starts over too.
        step_cameras(world);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

impl Play {
    /// Brings the waves in.
    /// Enemies come in one at a time from a random point of the room's edge. The next wave, a
    /// bigger one, starts once the room is clear.
    fn waves(&mut self, world: &mut World) {
        let clear = world.query::<&Enemy>().next().is_none();
        let mut arrival = None;
        for run in world.query_mut::<&mut Run>() {
            run.timer = run.timer.saturating_sub(1);
            if run.timer > 0 {
                continue;
            }
            if run.waiting > 0 {
                run.waiting -= 1;
                run.timer = SPAWN_EVERY;
                let along = run.rng.range(-1.0, 1.0);
                let across = if run.rng.chance(0.5) { 1.0 } else { -1.0 };
                arrival = Some(if run.rng.chance(0.5) {
                    Vec2::new(along * EDGE.x, across * EDGE.y)
                } else {
                    Vec2::new(across * EDGE.x, along * EDGE.y)
                });
            } else if clear {
                run.wave += 1;
                run.waiting = WAVE_BASE + WAVE_STEP * run.wave;
                run.timer = WAVE_PAUSE;
            }
        }
        if let Some(from) = arrival {
            let at = Transform::from_translation(from.extend(0.3).as_dvec3())
                .with_scale(Vec3::new(0.8, 0.8, 1.0));
            let sprite = Sprite {
                color: ENEMY_COLOR,
                ..Sprite::default()
            };
            let body = RigidBody2D {
                body_type: BodyType::Dynamic,
                fixed_rotation: true,
                ..RigidBody2D::default()
            };
            let collider = BoxCollider2D {
                friction: 0.0,
                membership: ENEMY,
                filter: PLAYER | ENEMY | WALL | SHOT,
                ..BoxCollider2D::default()
            };
            let enemy = Enemy {
                speed: ENEMY_SPEED,
                health: ENEMY_HITS,
                flash: 0,
                knock: Vec2::ZERO,
            };
            world.spawn((at, sprite, body, collider, enemy));
        }
    }

    /// Costs the player a life for the enemies that touched it, unless a touch is still recent.
    /// The run starts over at the last life. Each enemy that touched is pushed away from the
    /// player.
    fn touch(&mut self, world: &mut World) {
        let mut hurt = None;
        for (player, at) in world.query_mut::<(&mut Player, &Transform)>() {
            if player.hurt == 0 && !self.touched.is_empty() {
                player.hurt = HURT_TICKS;
                hurt = Some(at.xy());
            }
        }
        let Some(player_at) = hurt else {
            return;
        };
        for entity in self.touched.drain(..) {
            if let Some((at, enemy)) = world.fetch_mut::<(&Transform, &mut Enemy)>(entity) {
                let away = at.xy() - player_at;
                enemy.knock += away.normalize_or_zero() * BUMP_SPEED;
            }
        }
        let mut over = false;
        for run in world.query_mut::<&mut Run>() {
            run.lives = run.lives.saturating_sub(1);
            over |= run.lives == 0;
        }
        if over {
            restart(world);
        }
    }

    /// Removes shots that hit or ran out, takes hits off the enemies they hit, and costs a touched
    /// player a life. Then the player at `player` picks up what it stands on.
    fn hit(&mut self, world: &mut World, player: Option<Vec2>) {
        self.touched.clear();
        // The world's queue of edits, out of the world while its contacts are read, so the shots
        // that hit go once they're read. It keeps its memory.
        let mut later = mem::take(world.deferred());
        for contact in world.contacts() {
            let [a, b] = contact.entities;
            for (one, other) in [(a, b), (b, a)] {
                let enemy = world.get::<Enemy>(other).is_some();
                if let Some(shot) = world.get::<Shot>(one) {
                    // A shot that touched a wall and an enemy goes once: the second despawn finds
                    // it gone and is skipped.
                    later.despawn(one);
                    if enemy {
                        self.struck.push((other, shot.heading * KNOCK_SPEED));
                    }
                } else if enemy && world.get::<Player>(one).is_some() {
                    self.touched.push(other);
                }
            }
        }
        for (entity, shot) in world.query_mut::<(Entity, &mut Shot)>() {
            shot.ticks = shot.ticks.saturating_sub(1);
            if shot.ticks == 0 {
                later.despawn(entity);
            }
        }
        *world.deferred() = later;
        let mut points = 0;
        for (entity, push) in self.struck.drain(..) {
            let Some((at, enemy)) = world.fetch_mut::<(&Transform, &mut Enemy)>(entity) else {
                continue;
            };
            // A second shot on a dying enemy is spent but counts nothing.
            if enemy.health == 0 {
                continue;
            }
            enemy.health = enemy.health.saturating_sub(1);
            enemy.flash = FLASH_TICKS;
            enemy.knock += push;
            if enemy.health > 0 {
                continue;
            }
            let at = at.xy();
            world.deferred().despawn(entity);
            points += ENEMY_POINTS;
            // One enemy in four leaves a pickup where it died. Without a run, no rng rolls the
            // chance, so there are no drops.
            let runs = world.query_mut::<&mut Run>();
            let dropped = runs
                .into_iter()
                .next()
                .is_some_and(|run| run.rng.chance(DROP_CHANCE));
            if dropped {
                world.deferred().spawn(pickup(at));
            }
        }
        for run in world.query_mut::<&mut Run>() {
            run.score += points;
        }
        world.apply_deferred();
        self.touch(world);
        collect(world, player);
    }
}

/// Counts each player's cooldown down, and spawns a shot from each whose trigger is held.
fn shoot(world: &mut World) {
    let (players, later) = world.query_deferred::<(&mut Player, &Transform)>();
    for (player, at) in players {
        player.cooldown = player.cooldown.saturating_sub(1);
        if !player.firing || player.cooldown > 0 {
            continue;
        }
        player.cooldown = SHOT_EVERY;
        let from = at.xy() + player.aim * 0.7;
        let at = Transform::from_translation(from.extend(0.2).as_dvec3())
            .with_scale(Vec3::new(SHOT_SIZE, SHOT_SIZE, 1.0));
        let sprite = Sprite {
            color: Vec4::new(1.0, 0.9, 0.3, 1.0),
            ..Sprite::default()
        };
        let body = RigidBody2D {
            body_type: BodyType::Dynamic,
            fixed_rotation: true,
            continuous_collision: true,
            velocity: player.aim * SHOT_SPEED,
            ..RigidBody2D::default()
        };
        let collider = BoxCollider2D {
            friction: 0.0,
            membership: SHOT,
            filter: ENEMY | WALL,
            ..BoxCollider2D::default()
        };
        let shot = Shot {
            ticks: SHOT_TICKS,
            heading: player.aim,
        };
        later.spawn((at, sprite, body, collider, shot));
    }
    // Here, so the step that follows moves the shots.
    world.apply_deferred();
}

/// Lets the player at `player` pick up what it stands on, one life each, while it has less than it
/// started with.
fn collect(world: &mut World, player: Option<Vec2>) {
    let Some(player) = player else {
        return;
    };
    let lives = world.query::<&Run>().last().map_or(0, |run| run.lives);
    let mut gained = 0;
    let (pickups, later) = world.query_deferred::<(Entity, &Pickup, &Transform)>();
    for (entity, pickup, at) in pickups {
        let near = at.xy().distance(player) < PICKUP_REACH;
        if near && lives + gained + pickup.lives <= LIVES {
            gained += pickup.lives;
            later.despawn(entity);
        }
    }
    world.apply_deferred();
    for run in world.query_mut::<&mut Run>() {
        run.lives += gained;
    }
}

/// Starts the run over from wave 1.
/// The room is emptied, the player is back at the start with all its lives, and the score is
/// nothing.
fn restart(world: &mut World) {
    let (enemies, later) = world.query_deferred::<(Entity, &Enemy)>();
    enemies.for_each(|(entity, _)| later.despawn(entity));
    let (shots, later) = world.query_deferred::<(Entity, &Shot)>();
    shots.for_each(|(entity, _)| later.despawn(entity));
    let (pickups, later) = world.query_deferred::<(Entity, &Pickup)>();
    pickups.for_each(|(entity, _)| later.despawn(entity));
    world.apply_deferred();
    for run in world.query_mut::<&mut Run>() {
        let rng = run.rng;
        *run = Run {
            wave: 0,
            score: 0,
            lives: LIVES,
            waiting: 0,
            timer: WAVE_PAUSE,
            rng,
        };
    }
    for (player, at, body) in world.query_mut::<(&mut Player, &mut Transform, &mut RigidBody2D)>() {
        at.translation = START.extend(0.3).as_dvec3();
        body.velocity = Vec2::ZERO;
        player.dash = 0;
        player.hurt = 0;
    }
}

/// A pickup at `at`, to spawn.
fn pickup(at: Vec2) -> (Transform, Sprite, Pickup) {
    let transform = Transform::from_translation(at.extend(0.2).as_dvec3())
        .with_scale(Vec3::new(0.45, 0.45, 1.0));
    let sprite = Sprite {
        color: Vec4::new(0.3, 1.0, 0.45, 1.0),
        ..Sprite::default()
    };
    (transform, sprite, Pickup { lives: 1 })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// The game's directory.
    fn dir() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// A context with the start scene loaded, as the game's `load` and `try_attach` make it, the
    /// layer and its ticks.
    fn loaded() -> (Context, Game, Ticks) {
        let mut cx = Context::seeded(1).project(dir()).expect("the project");
        let mut game = Game::new();
        game.load(&mut cx).expect("loaded");
        game.try_attach(&mut cx).expect("attached");
        let ticks = game.ticks().expect("it ticks");
        (cx, game, ticks)
    }

    /// Runs `game`'s ticks `count` times on the input queued, from tick `from`.
    fn run(cx: &mut Context, game: &mut Ticks, from: u64, count: u64) {
        for number in from..from + count {
            cx.tick_with(game, Tick { number });
        }
    }

    /// The player's place.
    fn player(world: &World) -> Vec2 {
        let (_, at) = (world.query::<(&Player, &Transform)>())
            .next()
            .expect("a player");
        at.xy()
    }

    /// The start scene saves to its own bytes, so a `gg scene save` changes only what was edited.
    #[test]
    fn the_scene_saves_as_it_is() {
        Context::assert_start_scene_saves(dir(), &mut Game::new());
    }

    /// The keys walk the player, letting go stops it, and the camera stays over it.
    #[test]
    fn the_keys_walk_the_player() {
        let (mut cx, mut game, mut ticks) = loaded();
        let start = player(cx.world());
        let key = |key, pressed| Event::Key {
            key,
            pressed,
            repeat: false,
        };
        let _ = game.event(&mut cx, &key(Key::KeyD, true));
        run(&mut cx, &mut ticks, 0, 32);
        let walked = player(cx.world());
        // Half a second at 5 units a second.
        assert!(walked.x > start.x + 2.0, "{start} to {walked}");
        let _ = game.event(&mut cx, &key(Key::KeyD, false));
        run(&mut cx, &mut ticks, 32, 2);
        let stopped = player(cx.world());
        run(&mut cx, &mut ticks, 34, 16);
        assert!((player(cx.world()) - stopped).length() < 1e-3);
        let (_, camera) = (cx.world().query::<(&Camera, &Transform)>())
            .next()
            .expect("a camera");
        assert!((camera.xy() - stopped).length() < 1e-3, "{camera:?}");
        assert!((camera.translation.z - 10.0).abs() < 1e-6, "{camera:?}");
    }

    /// The held trigger fires along the aim, and three hits bring an enemy down for its points.
    #[test]
    fn three_shots_bring_an_enemy_down() {
        let (mut cx, mut game, mut ticks) = loaded();
        let at = player(cx.world()) + Vec2::new(2.5, 0.0);
        let enemy = cx.world_mut().spawn((
            Transform::from_translation(at.extend(0.3).as_dvec3()),
            RigidBody2D {
                body_type: BodyType::Dynamic,
                fixed_rotation: true,
                ..RigidBody2D::default()
            },
            BoxCollider2D {
                membership: ENEMY,
                filter: PLAYER | ENEMY | WALL | SHOT,
                ..BoxCollider2D::default()
            },
            Enemy {
                speed: 0.0,
                health: ENEMY_HITS,
                flash: 0,
                knock: Vec2::ZERO,
            },
        ));
        let click = |pressed| Event::MouseButton {
            button: MouseButton::Left,
            pressed,
        };
        let _ = game.event(&mut cx, &click(true));
        run(&mut cx, &mut ticks, 0, 1);
        assert_eq!(cx.world().query::<&Shot>().count(), 1, "fired");
        let every = u64::from(SHOT_EVERY);
        run(&mut cx, &mut ticks, 1, every - 1);
        assert_eq!(cx.world().get::<Enemy>(enemy).expect("first hit").health, 2);
        run(&mut cx, &mut ticks, every, every);
        assert_eq!(
            cx.world().get::<Enemy>(enemy).expect("second hit").health,
            1
        );
        run(&mut cx, &mut ticks, 2 * every, 1);
        let _ = game.event(&mut cx, &click(false));
        run(&mut cx, &mut ticks, 2 * every + 1, 64);
        assert!(!cx.world().contains(enemy), "down");
        let score = cx.world().query::<&Run>().next().expect("a run").score;
        assert_eq!(score, ENEMY_POINTS);
        assert_eq!(cx.world().query::<&Shot>().count(), 0, "spent");
    }
}
