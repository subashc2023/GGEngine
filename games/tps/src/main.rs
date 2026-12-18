//! tps, a third-person shooter skeleton made with GGEngine.
//!
//! - WASD walks the player, and Space jumps.
//! - Ctrl or a pad's east button rolls: a burst, with a cooldown.
//! - The mouse turns the camera while the cursor is grabbed (`Look`). The camera follows the
//!   player over its shoulder (`CameraFollow`), pulled in by walls.
//! - Holding the right button aims. Aiming zooms in over the shoulder and slows the walk.
//! - The left button fires a ray from the view's center at the targets, which tumble over and go.
//!
//! Pickups spin and bob until the player walks into one, and the HUD (`ui/hud.ui`) counts them. A
//! click in the view grabs the cursor, and Escape lets it go.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

use std::f32::consts::{PI, TAU};
use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::math::libm;
use gg_engine::prelude::*;
use gg_engine::{CursorGrab, Grab, Look, turn_looks};

#[cfg(test)]
mod tests;

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game, with the engine's debug overlays.
/// `main` runs it, its recordings replay it, and a restart in place builds it again (`App::hot`).
fn app() -> App {
    let app = gg_engine::game!("tps").hot(app).bounce_light();
    app.layer(Game::new()).debug_overlays()
}

/// The furthest a rig's [`Look`] looks down and up, in radians, as the scene sets it.
/// The camera orbits, so looking up puts the camera low.
const PITCH: [f32; 2] = [-1.2, 0.5];

/// How long a knocked target tumbles before it goes, in seconds.
const TOPPLE: f32 = 3.0;

/// How hard a shot knocks a target, in units a second, along the shot and a little up.
const KNOCK: f32 = 7.0;

/// How near a pickup's middle must come to the player's middle to be collected, in units.
const REACH: f32 = 1.1;

/// How far a shot goes, in units.
const RANGE: f32 = 200.0;

/// What the keys steer.
/// It walks `speed` units a second and turns toward where it walks.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Player {
    #[reflect(min = 0.0, default = 6.0)]
    speed: f32,
    /// The same while the camera is fully aimed.
    #[reflect(min = 0.0, default = 2.5)]
    aim_speed: f32,
    /// How fast it leaves the ground, in units a second.
    #[reflect(min = 0.0, default = 6.5)]
    jump_speed: f32,
    /// How fast it turns to face its way, in radians a second.
    #[reflect(min = 0.0, default = 12.0)]
    turn_rate: f32,
    /// As the last steer set it: right and forward from the camera, of length at most 1.
    heading: Vec2,
    /// Its turn to its left about up, in radians, from facing -Z.
    facing: f32,
    /// Set by a jump command, and cleared as the tick takes it.
    jump: bool,
    /// How fast a dodge roll goes, in units a second.
    #[reflect(min = 0.0, default = 14.0)]
    roll_speed: f32,
    /// How long a roll lasts, in seconds.
    #[reflect(min = 0.0, default = 0.35)]
    roll_time: f32,
    /// How long after a roll starts the next roll may start, in seconds.
    #[reflect(min = 0.0, default = 1.0)]
    roll_cooldown: f32,
    /// Set by a dodge command, and cleared as the tick takes it.
    dodge: bool,
    /// Seconds left of the roll under way; 0 when none is.
    rolling: f32,
    /// Seconds until a roll may start; 0 when one may.
    cooldown: f32,
    /// The way a roll goes, on the level, of length 1, as set where the roll started.
    roll_way: Vec2,
}

/// Puts its entity, a camera, behind its [`CameraFollow`]'s target's shoulder, turned by its
/// [`Look`], which the mouse turns.
///
/// Each tick sets the follow's offset and aim from the look and these, and the camera's rotation
/// from the look. The follow then places the camera, pulled in by walls.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Rig {
    /// How far above the target's origin it orbits.
    pivot_height: f32,
    /// How far behind that point it sits, and how far right of it.
    #[reflect(min = 0.0, default = 7.5)]
    distance: f32,
    #[reflect(default = 1.9)]
    shoulder: f32,
    /// The same, aiming.
    #[reflect(min = 0.0, default = 1.8)]
    aim_distance: f32,
    #[reflect(default = 0.55)]
    aim_shoulder: f32,
    /// How far from `distance` to `aim_distance` it is now, from 0 to 1.
    #[reflect(min = 0.0, max = 1.0)]
    aim: f32,
    /// How fast `aim` follows the button, as a share of what's left of it a second.
    #[reflect(min = 0.0, default = 7.0)]
    aim_rate: f32,
    /// Whether the aim button is held.
    aiming: bool,
}

/// What a shot knocks over: it tumbles for [`TOPPLE`] seconds, then goes.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Target {
    /// What it adds to the score.
    points: u32,
    /// Seconds left before a knocked target goes; 0 while it stands.
    #[reflect(min = 0.0)]
    fall: f32,
}

/// A thing lying about that spins and bobs in place until the player walks into it.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Pickup {
    /// How high it floats when it bobs level, in the world's units.
    /// Each tick sets its height from this, so a `Transform` edit of its height doesn't last. Edit
    /// this instead.
    home: f32,
    /// How fast it spins about up, in radians a second.
    #[reflect(default = 2.0)]
    spin: f32,
    /// How far it bobs above and below `home`.
    #[reflect(min = 0.0, default = 0.15)]
    bob: f32,
    /// How fast it bobs, in radians a second.
    #[reflect(min = 0.0, default = 3.0)]
    bob_rate: f32,
    /// Where it is in its bob, in radians.
    /// This is the clock of its motion, so the motion starts again from the world's phase as a
    /// restart restores it.
    phase: f32,
}

/// What the shots have done. Read it with `cargo gg get Score`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Score {
    hits: u32,
    points: u32,
    /// How many pickups the player has walked into.
    pickups: u32,
    /// Where the last hit landed.
    last: Vec3,
}

/// What the mouse does, applied at the next tick. Recordings keep it. The keys and pads are
/// actions, which ticks read as the input left them (`World::action_state`).
#[derive(Clone, Debug, PartialEq, Reflect)]
enum Command {
    /// Turns every rig's [`Look`] by the mouse's raw motion, right and down.
    Look { by: Vec2 },
    /// Holds or lets go of the aim.
    Aim { on: bool },
    /// Fires a ray from every rig's center.
    Fire,
}

/// What the keys are bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Steer,
    Jump,
    Dodge,
}

/// The game's layer.
struct Game {
    actions: Actions<Act>,
    commands: Queue<Command>,
    /// The ticks, from the load until the run takes them.
    play: Option<Play>,
    /// The mouse turns the camera while it holds the cursor: from a click in the view until
    /// Escape, while the world has a rig.
    grab: CursorGrab,
    /// The HUD, from `ui/hud.ui`.
    hud: Option<GameUi>,
}

impl Game {
    fn new() -> Self {
        let mut actions = Actions::default();
        let bound = actions.bind_all([
            (Act::Steer, Binding::WASD),
            (Act::Steer, Binding::ARROWS),
            (Act::Steer, Binding::stick(Stick::Left)),
            (Act::Jump, Binding::Button(Source::Key(Key::Space))),
            (
                Act::Jump,
                Binding::Button(Source::PadButton(PadButton::South)),
            ),
            (Act::Dodge, Binding::Button(Source::Key(Key::ControlLeft))),
            (Act::Dodge, Binding::Button(Source::Key(Key::ControlRight))),
            (
                Act::Dodge,
                Binding::Button(Source::PadButton(PadButton::East)),
            ),
        ]);
        bound.expect("the bindings are pairs of axes, of other sources");
        Self {
            actions,
            commands: Queue::new(),
            play: None,
            grab: CursorGrab::default(),
            hud: None,
        }
    }
}

/// The game's ticks: the commands, then the player, the level, the step, the rigs and cameras,
/// and the scripts.
struct Play {
    commands: Queued<Command>,
    scripts: Scripts,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        for command in self.commands.drain() {
            apply(world, &command);
        }
        act(world);
        walk(world);
        fall_away(world);
        float(world);
        collect(world);
        step_physics(world);
        orbit(world);
        step_cameras(world);
        self.scripts.run(world);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

impl Layer for Game {
    /// Registers the game's components, which the start scene names, and loads its script.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        // Registered first: the script names Score.
        cx.world_mut()
            .register_all::<(Player, Rig, Look, Target, Pickup, Score)>()?;
        let mut scripts = Scripts::new()?;
        scripts.load_folder(cx, "scripts")?;
        let commands = self.commands.queued();
        self.play = Some(Play { commands, scripts });
        self.hud = Some(cx.add_ui("hud", "ui/hud.ui")?);
        Ok(())
    }

    /// Loads the start scene. Development builds watch it as the game runs and apply its saves. A
    /// scene that doesn't load ends the run with its error.
    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.load_start_scene()?;
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.play.take().map(Ticks::new)
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        let mut controls = self.actions.controls();
        let walk = "Walks the player on the level: [x, y], right and forward of where the camera \
                    looks by `Look.yaw` alone; 1 is `Player.speed` units a second. The player turns \
                    to face its way, or the camera's while aiming";
        let jump = "Jumps if the player stands, leaving the ground at `Player.jump_speed` units a \
                    second; a press in the air does nothing. Gravity is 9.81 units a second \
                    squared, times `CharacterController3D.gravity`";
        let dodge = "Rolls the player in the way it walks, or faces if it stands, at \
                     `Player.roll_speed` units a second for `Player.roll_time` seconds, steering \
                     nothing meanwhile. It needs the ground, and `Player.roll_cooldown` seconds \
                     since the last roll began";
        controls.described = [("Steer", walk), ("Jump", jump), ("Dodge", dodge)]
            .into_iter()
            .map(|(name, does)| (name.to_owned(), does.to_owned()))
            .collect();
        let look = format!(
            "Turns the camera around the player while the cursor is grabbed, `Look.sensitivity` \
             radians a unit. Right turns right, lowering `Look.yaw`, kept within 0 to 2π; down \
             looks down, lowering `Look.pitch`, kept within `Look.min_pitch` and \
             `Look.max_pitch`, {} to {}",
            PITCH[0], PITCH[1]
        );
        let click = Control::Source(Source::Button(MouseButton::Left));
        let fire = format!(
            "A click in the view grabs the cursor, unless it is over the UI, and fires nothing. \
             Once it's grabbed, each click fires a ray from the camera's center, knocking \
             over the `Target` it hits first, up to {RANGE} units: it tumbles {TOPPLE} seconds, \
             then goes. A hit adds to `Score.hits` and `Score.points`, once for each target"
        );
        let aim = Control::Source(Source::Button(MouseButton::Right));
        let zoom = "While the cursor is grabbed, holding it aims: the camera eases in over the \
                    shoulder, the player faces where the camera looks and walks at \
                    `Player.aim_speed`. Letting go stops it";
        let right_trigger = Control::Source(Source::PadButton(PadButton::RightTrigger));
        let left_trigger = Control::Source(Source::PadButton(PadButton::LeftTrigger));
        let escape = Control::Source(Source::Key(Key::Escape));
        let release = "Lets go of the cursor, so the mouse stops looking, and stops aiming";
        controls.others = vec![
            (Control::Motion, look),
            (click, fire),
            (aim, zoom.to_owned()),
            (
                right_trigger,
                "Fires, as a click does. The right stick looks".to_owned(),
            ),
            (
                left_trigger,
                "Aims while held, as the right button does".to_owned(),
            ),
            (escape, release.to_owned()),
        ];
        controls
    }

    /// Grabs the cursor while the world has a rig to turn with it, and draws the HUD.
    fn update(&mut self, cx: &mut Context, _: Duration) {
        if let Some(hud) = self.hud {
            let (mut uis, world) = cx.uis_and_world();
            let pickups = world.query::<&Score>().next().map_or(0, |s| s.pickups);
            hud.set(&mut uis, "pickups", pickups);
            hud.draw(cx);
        }
        self.grab
            .set_allowed(cx.world().query::<&Rig>().next().is_some());
        cx.set_stick_as_mouse(Some(Stick::Right));
        self.grab.update(cx);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // Queued as input for the next tick, which reads it.
        self.actions.event_shared(cx, event, |_| {});
        // The click that grabs the cursor fires nothing. Each tick turns the rigs once, by the
        // motion since the tick before.
        let commands = &self.commands;
        match self.grab.event(cx, event) {
            Grab::Button {
                button: MouseButton::Left,
                pressed: true,
            } => commands.push(Command::Fire),
            Grab::Button {
                button: MouseButton::Right,
                pressed,
            } => commands.push(Command::Aim { on: pressed }),
            // Letting go of the aim counts even while the cursor is free.
            Grab::Ignored
                if *event
                    == (Event::MouseButton {
                        button: MouseButton::Right,
                        pressed: false,
                    }) =>
            {
                commands.push(Command::Aim { on: false });
            }
            Grab::Released => commands.push(Command::Aim { on: false }),
            Grab::Motion(by) => commands.with_pending(|pending| match pending.last_mut() {
                Some(Command::Look { by: queued }) => *queued += by,
                _ => pending.push(Command::Look { by }),
            }),
            _ => {}
        }
        // A pad's triggers are the mouse's buttons.
        match *event {
            Event::PadButton {
                button: PadButton::RightTrigger,
                pressed: true,
                ..
            } => commands.push(Command::Fire),
            Event::PadButton {
                button: PadButton::LeftTrigger,
                pressed,
                ..
            } => commands.push(Command::Aim { on: pressed }),
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// Applies `command` to `world`.
fn apply(world: &mut World, command: &Command) {
    match *command {
        Command::Look { by } => turn_looks(world, by),
        Command::Aim { on } => {
            for rig in world.query_mut::<&mut Rig>() {
                rig.aiming = on;
            }
        }
        Command::Fire => fire(world),
    }
}

/// Applies the actions as the input left them: the steer, and a press of jump or dodge. The run's
/// player is 0 outside a session.
fn act(world: &mut World) {
    let heading = world.action_state(0, Act::Steer).value;
    let jump = world.action_state(0, Act::Jump).pressed;
    let dodge = world.action_state(0, Act::Dodge).pressed;
    for player in world.query_mut::<&mut Player>() {
        player.heading = heading.clamp_length_max(1.0);
        player.jump |= jump;
        player.dodge |= dodge;
    }
}

/// Where a rig's camera looks from, and which way.
fn view(world: &World) -> Option<(Option<Entity>, DVec3, Vec3)> {
    let (_, follow, at) = (world.query::<(&Rig, &CameraFollow, &Transform)>()).next()?;
    Some((follow.target, at.translation, at.forward()))
}

/// Shoots a ray from the camera's middle, knocking over the target it hits first.
fn fire(world: &mut World) {
    let Some((shooter, origin, direction)) = view(world) else {
        return;
    };
    let mut ray = Ray::new(origin, direction).within(RANGE);
    ray.exclude = shooter;
    let Some(hit) = world.cast_ray(ray) else {
        return;
    };
    let Some(&Target { points, fall }) = world.get::<Target>(hit.entity) else {
        return;
    };
    // One already down scores nothing more.
    if fall > 0.0 {
        return;
    }
    knock(world, hit.entity, direction);
    for score in world.query_mut::<&mut Score>() {
        score.hits += 1;
        score.points += points;
        score.last = hit.point.as_vec3();
    }
}

/// Knocks `target` along `toward`.
/// The target becomes a dynamic body, tumbling and thrown, until [`fall_away`] removes it.
fn knock(world: &mut World, target: Entity, toward: Vec3) {
    if let Some((target, body)) = world.fetch_mut::<(&mut Target, &mut RigidBody3D)>(target) {
        target.fall = TOPPLE;
        body.body_type = BodyType::Dynamic;
        body.velocity = toward.with_y(0.0).normalize_or_zero() * KNOCK + Vec3::Y * 2.0;
        // About the axis across the shot, so it rolls the way it was hit.
        body.angular_velocity = Vec3::Y.cross(toward).normalize_or_zero() * (KNOCK * 1.5);
    }
}

/// Counts knocked targets down and removes those whose time is up.
fn fall_away(world: &mut World) {
    let dt = Tick::SECONDS;
    let (targets, later) = world.query_deferred::<(Entity, &mut Target)>();
    for (entity, target) in targets {
        if target.fall > 0.0 {
            target.fall -= dt;
            if target.fall <= 0.0 {
                later.despawn(entity);
            }
        }
    }
    world.apply_deferred();
}

/// Spins and bobs each pickup.
fn float(world: &mut World) {
    let dt = Tick::SECONDS;
    for (pickup, at) in world.query_mut::<(&mut Pickup, &mut Transform)>() {
        pickup.phase = (pickup.phase + pickup.bob_rate * dt).rem_euclid(TAU);
        let y = pickup.home + pickup.bob * libm::sinf(pickup.phase);
        at.translation.y = f64::from(y);
        at.rotation = (Quat::from_rotation_y(pickup.spin * dt) * at.rotation).normalize();
    }
}

/// Removes each pickup a player is within [`REACH`] of, and counts it.
fn collect(world: &mut World) {
    let Some(player) = world.query::<(&Player, &Transform)>().next() else {
        return;
    };
    let from = player.1.translation;
    let mut taken = 0;
    let (pickups, later) = world.query_deferred::<(Entity, &Pickup, &Transform)>();
    for (entity, _, at) in pickups {
        if (at.translation - from).length() < f64::from(REACH) {
            later.despawn(entity);
            taken += 1;
        }
    }
    world.apply_deferred();
    for _ in 0..taken {
        for score in world.query_mut::<&mut Score>() {
            score.pickups += 1;
            info!(pickups = score.pickups, "Pickup collected");
        }
    }
}

/// Sets each player's velocity from its heading, turning it toward the way it goes, and jumps it.
fn walk(world: &mut World) {
    let dt = Tick::SECONDS;
    let rig = world.query::<(&Rig, &Look)>().next();
    let yaw = rig.map_or(0.0, |(_, look)| look.yaw);
    let aiming = rig.is_some_and(|(rig, _)| rig.aiming);
    let aim = rig.map_or(0.0, |(rig, _)| rig.aim);
    let query = world.query_mut::<(&mut Player, &mut Transform, &mut CharacterController3D)>();
    for (player, at, character) in query {
        // Forward is where the camera looks, and right is to its right.
        let across =
            Quat::from_rotation_y(yaw) * Vec3::new(player.heading.x, 0.0, -player.heading.y);
        let up = if player.jump && character.grounded {
            player.jump_speed
        } else {
            character.velocity.y
        };
        player.jump = false;
        // Slower the further the camera has zoomed in.
        let speed = player.speed + (player.aim_speed - player.speed) * aim;
        player.cooldown = (player.cooldown - dt).max(0.0);
        player.rolling = (player.rolling - dt).max(0.0);
        if player.dodge && player.cooldown <= 0.0 && character.grounded {
            // The way it walks, else the way it faces.
            let way = if across.xz().length_squared() > 1e-6 {
                across.xz().normalize()
            } else {
                (Quat::from_rotation_y(player.facing) * Vec3::NEG_Z).xz()
            };
            player.roll_way = way;
            player.rolling = player.roll_time;
            player.cooldown = player.roll_cooldown;
        }
        player.dodge = false;
        if player.rolling > 0.0 {
            // A burst along the way the roll began, facing along it. The keys don't change it.
            let way = player.roll_way;
            character.velocity =
                Vec3::new(way.x, up, way.y) * Vec3::new(player.roll_speed, 1.0, player.roll_speed);
            player.facing = libm::atan2f(-way.x, -way.y).rem_euclid(TAU);
            at.rotation = Quat::from_rotation_y(player.facing);
            continue;
        }
        character.velocity = (across * speed).with_y(up);
        // Facing the camera's way while aiming, else the way it walks.
        let wants = if aiming {
            Some(yaw)
        } else {
            (across.xz().length_squared() > 1e-6).then(|| libm::atan2f(-across.x, -across.z))
        };
        if let Some(wants) = wants {
            let delta = (wants - player.facing + PI).rem_euclid(TAU) - PI;
            let step = player.turn_rate * dt;
            player.facing = (player.facing + delta.clamp(-step, step)).rem_euclid(TAU);
            at.rotation = Quat::from_rotation_y(player.facing);
        }
    }
}

/// Sets each rig's camera behind its target's shoulder: the follow's offset and aim, and the
/// camera's rotation. The follow then places it, nearer where a wall would come between.
fn orbit(world: &mut World) {
    let dt = Tick::SECONDS;
    for (rig, look, follow, at) in
        world.query_mut::<(&mut Rig, &Look, &mut CameraFollow, &mut Transform)>()
    {
        // Eases in and out. `aim` closes `aim_rate` of what's left each second, and the view takes
        // the smoothstep of it.
        let goal = f32::from(rig.aiming);
        rig.aim += (goal - rig.aim) * (1.0 - libm::expf(-rig.aim_rate * dt));
        let eased = rig.aim * rig.aim * (3.0 - 2.0 * rig.aim);
        let turn = look.rotation();
        let distance = rig.distance + (rig.aim_distance - rig.distance) * eased;
        let shoulder = rig.shoulder + (rig.aim_shoulder - rig.shoulder) * eased;
        let pivot = Vec3::Y * rig.pivot_height;
        follow.aim = pivot;
        follow.offset = pivot + turn * Vec3::new(shoulder, 0.0, distance);
        at.rotation = turn;
    }
}
