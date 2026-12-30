//! tps, a third-person shooter skeleton made with GGEngine.
//!
//! - WASD walks the player, and Space jumps.
//! - Ctrl or a pad's east button rolls: a burst, with a cooldown.
//! - The mouse turns the camera while the cursor is grabbed (`Look`). The camera follows the
//!   player over its shoulder (`CameraFollow`), pulled in by walls.
//! - Holding the right button aims. Aiming zooms in over the shoulder and slows the walk.
//! - The left button fires at what the crosshair is on, which it turns red over a target. A target
//!   tumbles over and goes.
//! - Every shot answers, whatever it meets. The player turns to face it. The gun kicks, flashes and
//!   sounds, and a round flies from its muzzle to where the shot lands (`Round`). A target throws
//!   sparks, and the crosshair marks the hit. Anything else throws dust and keeps a mark for a
//!   while (`Mark`).
//!
//! The gun is `models/blaster.model`, in the player's hand, and its sounds are the sound files in
//! `sounds/`.
//!
//! Pickups spin and bob until the player walks into one. The HUD (`ui/hud.ui`) counts them and shows
//! the controls. A click in the view grabs the cursor, and Escape lets it go.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

use std::f32::consts::{FRAC_PI_4, PI, TAU};
use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::math::{Mat3, libm};
use gg_engine::prelude::*;
use gg_engine::{
    Canvas, CursorGrab, DespawnWhenDone, EmitterShape, Grab, Hit3D, Light, Look, Parent,
    ParticleBlend, ParticleEmitter, turn_looks,
};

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

/// How long the player goes on facing the way it shot, in seconds.
const FACES: f32 = 0.6;

/// The gun in the player's hand, its child. It shows what the last shot did.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Gun {
    /// Where it's held, from the player, who faces -Z. Each tick places it from this, so a
    /// `Transform` edit of its place doesn't last. Edit this instead.
    rest: Vec3,
    /// How far the last shot still kicks it back and spreads the crosshair, from 1 to 0.
    #[reflect(min = 0.0, max = 1.0)]
    kick: f32,
    /// How many seconds the crosshair still marks the last hit.
    #[reflect(min = 0.0)]
    marker: f32,
}

/// The end of a gun's barrel, a child of the gun: a glow and a light, which each shot flashes.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Muzzle {
    /// How bright the flash still is, from 1 to 0.
    #[reflect(min = 0.0, max = 1.0)]
    flash: f32,
    /// Its light's intensity at its brightest, in candela.
    #[reflect(min = 0.0, default = 40_000.0)]
    light: f32,
}

/// A shot's round, on its way to where its ray landed. It's only seen: the ray has already hit.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Round {
    /// Its way, of length 1.
    way: Vec3,
    /// How much further its tip goes, in units. It's gone the tick after it gets there.
    left: f32,
}

/// A shot's mark on a wall, a crate or the floor.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Mark {
    /// How many seconds it stays. It fades out over the last of them.
    #[reflect(min = 0.0)]
    left: f32,
}

/// The turn that points the blaster's model, whose barrel is along +Z, ahead of the player.
const AHEAD: Quat = Quat::from_xyzw(0.0, 1.0, 0.0, 0.0);

/// How long the gun kicks and its muzzle flashes, in seconds.
const KICK: f32 = 0.16;
const MUZZLE_FLASH: f32 = 0.05;

/// How long the crosshair marks a hit, in seconds.
const MARKER: f32 = 0.22;

/// How fast a round flies, in units a second, and how long it is, in units.
const ROUND_SPEED: f32 = 120.0;
const ROUND_LENGTH: f32 = 2.2;

/// How wide a round is as it leaves, and how much wider it gets a unit it flies, in units. So the
/// shooter sees it as wide all the way.
const ROUND_WIDTH: f32 = 0.11;
const ROUND_WIDENS: f32 = 0.009;

/// How long a mark stays, in seconds, how much of that it glows for, and how much it fades out
/// over.
const MARK: f32 = 12.0;
const MARK_COOLS: f32 = 1.2;
const MARK_FADE: f32 = 2.0;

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
    /// Seconds it still faces the camera's way after a shot, as it does while aiming.
    #[reflect(min = 0.0)]
    faces: f32,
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

/// What the mouse does, applied at the next tick. Recordings keep it. The keys, buttons and pads are
/// actions, which ticks read as the input left them (`World::action_state`), except the aim and a
/// shot.
#[derive(Clone, Debug, PartialEq, Reflect)]
enum Command {
    /// Turns every rig's [`Look`] by the mouse's raw motion, right and down.
    Look { by: Vec2 },
    /// Holds or lets go of the aim.
    Aim { on: bool },
    /// Fires a ray from every rig's center.
    Fire,
}

/// What the keys, buttons and pads are bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Steer,
    Jump,
    Dodge,
    Aim,
    Fire,
}

/// The game's sounds, from `sounds/`.
#[derive(Clone, Copy)]
struct Sounds {
    shot: Sound,
    /// A target hit, and anything else.
    hit: Sound,
    impact: Sound,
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
            (
                Act::Aim,
                Binding::Button(Source::Button(MouseButton::Right)),
            ),
            (
                Act::Aim,
                Binding::Button(Source::PadButton(PadButton::LeftTrigger)),
            ),
            (
                Act::Fire,
                Binding::Button(Source::Button(MouseButton::Left)),
            ),
            (
                Act::Fire,
                Binding::Button(Source::PadButton(PadButton::RightTrigger)),
            ),
        ]);
        bound.expect("the bindings are each of one kind, of other sources");
        Self {
            actions,
            commands: Queue::new(),
            play: None,
            grab: CursorGrab::default(),
            hud: None,
        }
    }
}

/// The game's ticks: the rounds and marks of earlier shots, the commands, then the player, the
/// level, the step, the rigs and cameras, the gun and the scripts.
struct Play {
    commands: Queued<Command>,
    sounds: Option<Sounds>,
    scripts: Scripts,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        // First, so that a shot's round shows at the muzzle for a tick.
        fly_rounds(world);
        fade_marks(world);
        for command in self.commands.drain() {
            apply(world, &command, self.sounds);
        }
        act(world);
        walk(world);
        fall_away(world);
        float(world);
        collect(world);
        // Animation's step ends the sparks that are done.
        step_animation(world);
        step_physics(world);
        orbit(world);
        step_cameras(world);
        hold_gun(world);
        self.scripts.run(world);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// Draws the crosshair in the middle of `canvas`: a dot and four bars, red `on_target`. A shot
/// spreads the bars, and how far the rig has zoomed in, `aim`, closes them. Four more cross them
/// for a moment after a hit.
fn draw_crosshair(canvas: &mut Canvas<'_>, gun: Option<Gun>, aim: f32, on_target: bool) {
    // A bar of `size` from `from` out, each way, turned by `turn`, over a dark edge that shows it
    // on anything.
    let mut bars = |turn: f32, from: f32, size: Vec2, color: Vec4| {
        let length = size.x;
        let edge = (size + 2.5, Vec4::new(0.0, 0.0, 0.0, 0.45 * color.w));
        for (size, color) in [edge, (size, color)] {
            let sprite = Sprite {
                color,
                ..Sprite::default()
            };
            for quarter in 0..4 {
                let turn = Quat::from_rotation_z(turn + PI / 2.0 * quarter as f32);
                let middle = turn * Vec3::new(from + length / 2.0, 0.0, 0.0);
                let at = Mat4::from_scale_rotation_translation(size.extend(1.0), turn, middle);
                canvas.draw_sprite(at, sprite);
            }
        }
    };
    let color = match on_target {
        true => Vec4::new(1.0, 0.16, 0.1, 0.95),
        false => Vec4::new(1.0, 1.0, 1.0, 0.85),
    };
    let spread = gun.map_or(0.0, |gun| 14.0 * gun.kick);
    let apart = 11.0 - 5.0 * aim + spread;
    bars(0.0, apart, Vec2::new(10.0, 3.0), color);
    if let Some(gun) = gun.filter(|gun| gun.marker > 0.0) {
        let color = Vec4::new(1.0, 1.0, 1.0, gun.marker / MARKER);
        bars(FRAC_PI_4, 16.0, Vec2::new(16.0, 4.0), color);
    }
    let dot = Sprite {
        color,
        ..Sprite::default()
    };
    canvas.draw_sprite(Mat4::from_scale(Vec3::new(3.0, 3.0, 1.0)), dot);
}

impl Layer for Game {
    /// Registers the game's components, which the start scene names, and loads its sounds and
    /// script.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        // Registered first: the script names Score.
        let world = cx.world_mut();
        world.register_all::<(Player, Rig, Look, Target, Pickup, Score)>()?;
        world.register_all::<(Gun, Muzzle, Round, Mark)>()?;
        let sound =
            |cx: &mut Context, name: &str| cx.add_sound(name, format!("sounds/{name}.sound"));
        let sounds = Some(Sounds {
            shot: sound(cx, "shot")?,
            hit: sound(cx, "hit")?,
            impact: sound(cx, "impact")?,
        });
        let mut scripts = Scripts::new()?;
        scripts.load_folder(cx, "scripts")?;
        let commands = self.commands.queued();
        self.play = Some(Play {
            commands,
            sounds,
            scripts,
        });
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
        let aim = "While held, the camera eases in over the shoulder, the player faces where the \
                   camera looks and walks at `Player.aim_speed`. Letting go stops it. The mouse's \
                   button aims only while the cursor is grabbed";
        let fire = format!(
            "A click in the view grabs the cursor, unless it is over the UI, and fires nothing. \
             Once it's grabbed, each click fires from the player at what the crosshair is on, as a \
             pad's trigger does at any time, up to {RANGE} units: cover beside the player stops \
             it. The player turns to face it. A `Target` it hits tumbles {TOPPLE} seconds, then \
             goes. A hit adds to `Score.hits` and `Score.points`, once for each target. Anything \
             else throws dust and keeps a `Mark` for {MARK} seconds. Each shot kicks the `Gun` \
             and sends a `Round`"
        );
        controls.described = [
            ("Steer", walk),
            ("Jump", jump),
            ("Dodge", dodge),
            ("Aim", aim),
            ("Fire", &fire),
        ]
        .into_iter()
        .map(|(name, does)| (name.to_owned(), does.to_owned()))
        .collect();
        let look = format!(
            "Turns the camera around the player while the cursor is grabbed, `Look.sensitivity` \
             radians a unit. Right turns right, lowering `Look.yaw`, kept within 0 to 2π; down \
             looks down, lowering `Look.pitch`, kept within `Look.min_pitch` and \
             `Look.max_pitch`, {} to {}. The right stick looks too",
            PITCH[0], PITCH[1]
        );
        let escape = Control::Source(Source::Key(Key::Escape));
        let release = "Lets go of the cursor, so the mouse stops looking, and stops aiming";
        controls.others = vec![(Control::Motion, look), (escape, release.to_owned())];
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
        let world = cx.world();
        let gun = world.query::<&Gun>().next().copied();
        let rig = world.query::<&Rig>().next().copied();
        let on = aimed(world).and_then(|aimed| world.get::<Target>(aimed.hit?.entity));
        let on_target = on.is_some_and(|target| target.fall <= 0.0);
        if let Some(rig) = rig {
            draw_crosshair(&mut cx.canvas([Align::Center; 2]), gun, rig.aim, on_target);
        }
        self.grab
            .set_allowed(cx.world().query::<&Rig>().next().is_some());
        cx.set_stick_as_mouse(Some(Stick::Right));
        self.grab.update(cx);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        let commands = &self.commands;
        let meant = self.grab.event(cx, event);
        // A press while the cursor is free does nothing, or grabs it. Letting go still counts.
        let free = matches!(event, Event::MouseButton { pressed: true, .. })
            && !matches!(meant, Grab::Button { .. });
        if !free {
            // Queued as input for the next tick, which reads it.
            self.actions.event_shared(cx, event, |change| match change {
                Change::Pressed(Act::Fire) => commands.push(Command::Fire),
                Change::Pressed(Act::Aim) => commands.push(Command::Aim { on: true }),
                Change::Released(Act::Aim) => commands.push(Command::Aim { on: false }),
                _ => {}
            });
        }
        match meant {
            Grab::Released => commands.push(Command::Aim { on: false }),
            Grab::Motion(by) => commands.look(by, |by| Command::Look { by }),
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// Applies `command` to `world`.
fn apply(world: &mut World, command: &Command, sounds: Option<Sounds>) {
    match *command {
        Command::Look { by } => turn_looks(world, by),
        Command::Aim { on } => {
            for rig in world.query_mut::<&mut Rig>() {
                rig.aiming = on;
            }
        }
        Command::Fire => fire(world, sounds),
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

/// Where a rig aims, from the player it follows.
struct Aimed {
    shooter: Entity,
    /// The player's middle, at the gun's height, where a shot sets out from.
    from: DVec3,
    /// Where the camera is.
    eye: DVec3,
    /// From `from` toward what the crosshair is on, of length 1.
    way: Vec3,
    /// What a shot hits first, if anything within [`RANGE`]: what the crosshair is on, unless
    /// something beside the player is in the way.
    hit: Option<Hit3D>,
}

/// Aims from the player at what the camera's middle shows.
///
/// The camera looks past the player from behind, so its ray starts abreast of the player. What
/// stands between the two is never aimed at.
fn aimed(world: &World) -> Option<Aimed> {
    let (shooter, eye, forward) = view(world)?;
    let shooter = shooter?;
    let player = world.get::<Transform>(shooter)?.translation;
    let height = world.query::<&Gun>().next().map_or(0.0, |gun| gun.rest.y);
    let from = player + DVec3::Y * f64::from(height);
    let abreast = (from - eye).as_vec3().dot(forward).max(0.0);
    let cast = |origin: DVec3, way: Vec3, range: f32| {
        let mut ray = Ray::new(origin, way).within(range);
        ray.exclude = Some(shooter);
        world.cast_ray(ray)
    };
    let start = eye + (forward * abreast).as_dvec3();
    let seen = cast(start, forward, RANGE);
    let on = seen.map_or(start + (forward * RANGE).as_dvec3(), |hit| hit.point);
    let way = (on - from).as_vec3().try_normalize()?;
    let hit = cast(from, way, RANGE);
    Some(Aimed {
        shooter,
        from,
        eye,
        way,
        hit,
    })
}

/// Fires at what the crosshair is on, knocks it over if it's a target, and shows the shot whether
/// it's a target, a wall or nothing.
fn fire(world: &mut World, sounds: Option<Sounds>) {
    let Some(Aimed {
        shooter,
        from,
        eye,
        way,
        hit,
    }) = aimed(world)
    else {
        return;
    };
    // The player faces the shot at once, so its gun points along it.
    let facing = libm::atan2f(-way.x, -way.z).rem_euclid(TAU);
    let turn = Quat::from_rotation_y(facing);
    let mut middle = from;
    if let Some((player, at)) = world.fetch_mut::<(&mut Player, &mut Transform)>(shooter) {
        (player.facing, player.faces) = (facing, FACES);
        at.rotation = turn;
        middle = at.translation;
    }
    let target = hit.map(|hit| world.get::<Target>(hit.entity).copied());
    let struck = match (hit, target) {
        // One already down scores nothing more.
        (Some(hit), Some(Some(target))) => {
            spawn_sparks(world, hit);
            play(world, sounds, |sounds| sounds.hit, Place::At(hit.point));
            if target.fall <= 0.0 {
                knock(world, hit.entity, way);
                for score in world.query_mut::<&mut Score>() {
                    score.hits += 1;
                    score.points += target.points;
                    score.last = hit.point.as_vec3();
                }
            }
            true
        }
        (Some(hit), _) => {
            spawn_impact(world, hit);
            play(world, sounds, |sounds| sounds.impact, Place::At(hit.point));
            false
        }
        _ => false,
    };
    if let Some(muzzle) = muzzle(world) {
        let end = hit.map_or(from + (way * RANGE).as_dvec3(), |hit| hit.point);
        spawn_round(world, middle + (turn * muzzle).as_dvec3(), end, eye);
    }
    for gun in world.query_mut::<&mut Gun>() {
        gun.kick = 1.0;
        if struck {
            gun.marker = MARKER;
        }
    }
    for muzzle in world.query_mut::<&mut Muzzle>() {
        muzzle.flash = 1.0;
    }
    for shake in world.query_mut::<&mut CameraShake>() {
        shake.add(0.3);
    }
    play(world, sounds, |sounds| sounds.shot, Place::On(shooter));
    let duration = Duration::from_millis(70);
    let (low, high) = (0.25, 0.6);
    world.rumble(
        0,
        Rumble {
            low,
            high,
            duration,
        },
    );
}

/// Plays `of` the game's sounds from `place`, once they're loaded.
fn play(world: &mut World, sounds: Option<Sounds>, of: fn(&Sounds) -> Sound, place: Place) {
    if let Some(sounds) = &sounds {
        world.play_sound(of(sounds), place);
    }
}

/// Where the barrel of the gun ends as it rests, from the player.
fn muzzle(world: &World) -> Option<Vec3> {
    let (_, muzzle, gun) = world.query::<(&Muzzle, &Transform, &Parent)>().next()?;
    let (held, at) = (world.get::<Gun>(gun.0)?, world.get::<Transform>(gun.0)?);
    Some(held.rest + AHEAD * (at.scale * muzzle.translation.as_vec3()))
}

/// Sends a round from `from` to `to`, a streak of light one [`ROUND_LENGTH`] long unless it hasn't
/// the room. It's flat, and faces `eye`, past which it flies.
fn spawn_round(world: &mut World, from: DVec3, to: DVec3, eye: DVec3) {
    let there = (to - from).as_vec3();
    let (Some(way), distance) = (there.try_normalize(), there.length()) else {
        return;
    };
    let length = distance.min(ROUND_LENGTH);
    let facing = (eye - from).as_vec3().reject_from_normalized(way);
    let facing = (facing.try_normalize()).unwrap_or_else(|| way.any_orthonormal_vector());
    let turn = Mat3::from_cols(way, facing.cross(way), facing);
    let at = Transform::from_translation(from + (way * length / 2.0).as_dvec3())
        .with_rotation(Quat::from_mat3(&turn))
        .with_scale(Vec3::new(length, ROUND_WIDTH, 1.0));
    let light = Circle {
        color: Vec4::new(12.0, 5.5, 1.6, 1.0),
        fade: 0.7,
        ..Circle::default()
    };
    let left = distance - length;
    world.spawn((at, light, Round { way, left }));
}

/// Flies each round on, and removes those that got where they were going.
fn fly_rounds(world: &mut World) {
    let (rounds, later) = world.query_deferred::<(Entity, &mut Round, &mut Transform)>();
    for (entity, round, at) in rounds {
        if round.left <= 0.0 {
            later.despawn(entity);
            continue;
        }
        let step = round.left.min(ROUND_SPEED * Tick::SECONDS);
        at.translation += (round.way * step).as_dvec3();
        at.scale.y += ROUND_WIDENS * step;
        round.left -= step;
    }
    world.apply_deferred();
}

/// Cools each mark, fades it over its last [`MARK_FADE`] seconds, then removes it.
fn fade_marks(world: &mut World) {
    let (marks, later) = world.query_deferred::<(Entity, &mut Mark, &mut Circle)>();
    for (entity, mark, circle) in marks {
        mark.left -= Tick::SECONDS;
        circle.color = mark_color(mark.left);
        if mark.left <= 0.0 {
            later.despawn(entity);
        }
    }
    world.apply_deferred();
}

/// The color of a mark with `left` seconds to stay: glowing as it's made, and scorched once it has
/// cooled.
fn mark_color(left: f32) -> Vec4 {
    let heat = (1.0 - (MARK - left) / MARK_COOLS).max(0.0);
    let glow = Vec3::new(7.0, 1.9, 0.25) * heat * heat;
    let shown = (left / MARK_FADE).clamp(0.0, 1.0);
    (Vec3::splat(0.01) + glow).extend(0.85 * shown)
}

/// Throws dust and a few sparks out of the surface a shot hit, along its normal, and marks it.
fn spawn_impact(world: &mut World, hit: Hit3D) {
    let out = Quat::from_rotation_arc(Vec3::Y, hit.normal);
    let at = Transform::from_translation(hit.point + (hit.normal * 0.02).as_dvec3());
    let dust = ParticleEmitter {
        rate: 0.0,
        burst_size: 9,
        burst_count: 1,
        lifetime: [0.25, 0.6],
        speed: [0.6, 2.4],
        shape: EmitterShape::Cone {
            angle: 0.7,
            radius: 0.03,
        },
        acceleration: Vec3::new(0.0, 0.4, 0.0),
        drag: 3.0,
        size: [0.1, 0.45],
        color: [
            Vec4::new(0.95, 0.85, 0.75, 0.6),
            Vec4::new(0.95, 0.85, 0.75, 0.0),
        ],
        softness: 0.1,
        lit: true,
        ..ParticleEmitter::default()
    };
    world.spawn((at.with_rotation(out), dust, DespawnWhenDone::default()));
    let sparks = ParticleEmitter {
        burst_size: 10,
        lifetime: [0.08, 0.2],
        speed: [3.0, 7.0],
        ..sparks()
    };
    world.spawn((at.with_rotation(out), sparks, DespawnWhenDone::default()));
    let mark = Circle {
        color: mark_color(MARK),
        fade: 0.5,
        ..Circle::default()
    };
    let flat = at
        .with_rotation(Quat::from_rotation_arc(Vec3::Z, hit.normal))
        .with_scale(Vec3::splat(0.16));
    world.spawn((flat, mark, Mark { left: MARK }));
}

/// Bursts sparks out of the surface a shot hit, along its normal. They go once they're done.
fn spawn_sparks(world: &mut World, hit: Hit3D) {
    let at = Transform::from_translation(hit.point + (hit.normal * 0.02).as_dvec3())
        .with_rotation(Quat::from_rotation_arc(Vec3::Y, hit.normal));
    world.spawn((at, sparks(), DespawnWhenDone::default()));
}

/// A burst of sparks along +Y.
fn sparks() -> ParticleEmitter {
    ParticleEmitter {
        rate: 0.0,
        burst_size: 24,
        burst_count: 1,
        lifetime: [0.15, 0.4],
        speed: [3.0, 7.0],
        shape: EmitterShape::Cone {
            angle: 0.9,
            radius: 0.02,
        },
        acceleration: Vec3::new(0.0, -9.81, 0.0),
        drag: 0.5,
        size: [0.35, 0.06],
        color: [
            Vec4::new(6.0, 3.0, 0.8, 1.0),
            Vec4::new(2.0, 0.4, 0.05, 0.0),
        ],
        blend: ParticleBlend::Additive,
        ..ParticleEmitter::default()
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
        player.faces = (player.faces - dt).max(0.0);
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
        // Facing the camera's way while aiming and just after a shot, else the way it walks.
        let wants = if aiming || player.faces > 0.0 {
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

/// Holds each gun where it rests, along the look, kicked back by its last shot, and lets its
/// muzzle's flash die down.
fn hold_gun(world: &mut World) {
    let dt = Tick::SECONDS;
    // Level while the player faces its own way.
    let rig = world.query::<(&Rig, &Look)>().next();
    let (aim, pitch) = rig.map_or((0.0, 0.0), |(rig, look)| (rig.aim, look.pitch));
    let shot = world.query::<&Player>().any(|player| player.faces > 0.0);
    let pitch = pitch * if shot { 1.0 } else { aim };
    for (gun, at) in world.query_mut::<(&mut Gun, &mut Transform)>() {
        // Sharp at first, then settling.
        let kick = gun.kick * gun.kick;
        at.translation = (gun.rest + Vec3::new(0.0, 0.02 * kick, 0.14 * kick)).as_dvec3();
        at.rotation = Quat::from_rotation_x(pitch + 0.3 * kick) * AHEAD;
        gun.kick = (gun.kick - dt / KICK).max(0.0);
        gun.marker = (gun.marker - dt).max(0.0);
    }
    for (muzzle, glow, light) in world.query_mut::<(&mut Muzzle, &mut Circle, &mut Light)>() {
        glow.color.w = muzzle.flash;
        light.intensity = muzzle.light * muzzle.flash;
        muzzle.flash = (muzzle.flash - dt / MUZZLE_FLASH).max(0.0);
    }
}
