//! fps, a game made with GGEngine.
//!
//! A first-person shooter's skeleton, at dusk. Its start scene, `scenes/main.ron`, holds a walled
//! arena, a few crates, targets that glow, a low sun and a haze, a camera and the player. Two of
//! the targets slide along the north wall. The player is a capsule that a character controller
//! moves.
//!
//! - WASD walks, Shift sprints and Space jumps.
//! - The mouse looks about while the cursor is grabbed (`Look`). A click grabs the cursor, and
//!   Escape lets it go (`CursorGrab`).
//! - A click while the cursor is grabbed fires a ray from the eye. Three hits sink a target.
//! - Every shot answers, whatever it meets. The gun kicks, flashes and sounds, and a round flies
//!   from its muzzle to where the ray lands (`Round`). A target flashes and throws sparks, and the
//!   crosshair marks the hit. Anything else throws dust and keeps a mark for a while (`Mark`).
//! - The gun holds 12 rounds. R reloads in a second, and an empty gun's click reloads too.
//! - N stands the targets up for a new round.
//!
//! The gun is `models/blaster.model`, on the camera, and its sounds are the sound files in
//! `sounds/`.
//!
//! A round's clock runs from its first shot until the last target is down. `Player.best` keeps the
//! fastest. The HUD (`ui/hud.ui`) shows the controls.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

use std::f32::consts::{FRAC_PI_4, PI};
use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::math::{Mat3, libm};
use gg_engine::prelude::*;
use gg_engine::{
    Canvas, CursorGrab, DespawnWhenDone, EmitterShape, Grab, Hit3D, Light, Look, Parent,
    ParticleBlend, ParticleEmitter, turn_looks,
};

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game, with the engine's debug overlays. `main` runs it, its recordings replay it, and a
/// restart in place builds it again (`App::hot`).
fn app() -> App {
    let app = gg_engine::game!("fps").hot(app).bounce_light();
    app.layer(Game::new()).debug_overlays()
}

/// How far a shot reaches, in units.
const RANGE: f32 = 200.0;

/// The player. It walks where its [`Look`] faces, moved by its character controller, and it
/// fires along where the look looks. The look turns nothing of its transform.
///
/// The camera is its eye: a [`CameraFollow`] that turns with its look, at the follow's `offset`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Player {
    /// Walking speed, in units a second.
    #[reflect(min = 0.0, default = 8.0)]
    speed: f32,
    /// What `speed` is multiplied by while sprinting.
    #[reflect(min = 1.0, default = 1.6)]
    sprint: f32,
    /// How fast a jump leaves the ground, in units a second.
    #[reflect(min = 0.0, default = 6.5)]
    jump_speed: f32,
    /// The heading the last move set: across, then forward, of length at most 1.
    heading: Vec2,
    /// Whether Shift is held, as the last sprint command set it.
    sprinting: bool,
    /// Rounds in the gun.
    #[reflect(default = 12)]
    ammo: u32,
    /// Rounds a full magazine holds.
    #[reflect(min = 1, default = 12)]
    magazine: u32,
    /// Seconds of the reload left, 0 when none is under way.
    #[reflect(min = 0.0)]
    reload: f32,
    /// How long a reload takes, in seconds.
    #[reflect(min = 0.0, default = 1.0)]
    reload_time: f32,
    /// Seconds since the round's first shot, while it runs and after it ended.
    #[reflect(min = 0.0)]
    clock: f32,
    /// Whether the round's clock runs. It runs from the round's first shot until its last target is
    /// down.
    running: bool,
    /// Whether every target is down. The clock then stays stopped at the round's time.
    finished: bool,
    /// The fastest round so far, in seconds: 0 for none yet.
    #[reflect(min = 0.0)]
    best: f32,
    /// How many shots it has fired.
    shots: u32,
    /// How many of them hit a target.
    hits: u32,
}

/// The gun in the player's hand, a child of the camera. It shows what the last shot did.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Gun {
    /// Where it's held, from the camera. Each tick places it from this, so a `Transform` edit of
    /// its place doesn't last. Edit this instead.
    rest: Vec3,
    /// How far the last shot still kicks it back and spreads the crosshair, from 1 to 0.
    #[reflect(min = 0.0, max = 1.0)]
    kick: f32,
    /// How many seconds the crosshair still marks the last hit.
    #[reflect(min = 0.0)]
    marker: f32,
    /// Whether that hit took its target down.
    downed: bool,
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

/// The turn that points the blaster's model, whose barrel is along +Z, ahead of the camera.
const AHEAD: Quat = Quat::from_xyzw(0.0, 1.0, 0.0, 0.0);

/// How long the gun kicks and its muzzle flashes, in seconds.
const KICK: f32 = 0.16;
const MUZZLE_FLASH: f32 = 0.05;

/// How long the crosshair marks a hit, in seconds.
const MARKER: f32 = 0.22;

/// How fast a round flies, in units a second, and how long it is, in units.
const ROUND_SPEED: f32 = 120.0;
const ROUND_LENGTH: f32 = 1.4;

/// How wide a round is as it leaves, and how much wider it gets a unit it flies, in units. So the
/// shooter sees it as wide all the way.
const ROUND_WIDTH: f32 = 0.035;
const ROUND_WIDENS: f32 = 0.009;

/// How long a mark stays, in seconds, how much of that it glows for, and how much it fades out
/// over.
const MARK: f32 = 12.0;
const MARK_COOLS: f32 = 1.2;
const MARK_FADE: f32 = 2.0;

/// How long a target flashes after a hit, in seconds.
const FLASH: f32 = 0.18;

/// A thing that shots sink below the floor after `health` hits.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Target {
    /// What a hit on it is worth.
    #[reflect(default = 1)]
    points: u32,
    /// How many hits it takes standing. A new round gives this back to `health`.
    #[reflect(min = 1, default = 3)]
    hits: u32,
    /// How many hits it has left. It is 0 while the target is down, because the hit that takes the
    /// last one sinks it.
    #[reflect(min = 0, default = 3)]
    health: u32,
    /// How many seconds of its flash are left. A hit leaves it white, then it goes back to `base`.
    #[reflect(min = 0.0)]
    flash: f32,
    /// Its tint before the flash. The first hit of a flash records it.
    #[reflect(color, default = Vec4::ONE)]
    base: Vec4,
}

/// How far a target that's down sinks below the floor, in units, until the next round.
const DROP: f64 = 100.0;

/// A target that slides back and forth along a line, on a kinematic body. This sets the body's
/// velocity.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Slide {
    /// The middle of its line.
    center: Vec3,
    /// Which way the line runs, of length 1.
    #[reflect(default = Vec3::X)]
    axis: Vec3,
    /// How far either way from `center` it goes, in units.
    #[reflect(min = 0.0, default = 8.0)]
    range: f32,
    /// How fast it goes, in units a second.
    #[reflect(min = 0.0, default = 3.0)]
    speed: f32,
    /// 1 along `axis`, -1 against it.
    #[reflect(default = 1.0)]
    dir: f32,
}

/// What the mouse does while the cursor is grabbed, applied at the next tick. Recordings keep it.
/// The keys, buttons and pads are actions, which ticks read as the input left them
/// (`World::action_state`), except a shot.
#[derive(Clone, Debug, PartialEq, Reflect)]
enum Command {
    /// Turns the player's [`Look`] by the mouse's motion, right and down.
    Look { by: Vec2 },
    /// Fires a ray from the eye along the view.
    Fire,
}

/// What the keys, buttons and pads are bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Move,
    Jump,
    Sprint,
    Reload,
    NewRound,
    Fire,
}

/// The game's sounds, from `sounds/`.
#[derive(Clone, Copy)]
struct Sounds {
    shot: Sound,
    empty: Sound,
    /// A reload's start, and its end.
    reload: Sound,
    loaded: Sound,
    /// A target hit, then taken down.
    hit: Sound,
    down: Sound,
    /// Anything else hit.
    impact: Sound,
}

/// The game's layer.
struct Game {
    actions: Actions<Act>,
    commands: Queue<Command>,
    /// Once loaded.
    sounds: Option<Sounds>,
    /// The mouse looks while it holds the cursor: from a click until Escape.
    grab: CursorGrab,
    /// The HUD's texts, written in place each frame. Once the string has grown, frames allocate
    /// nothing.
    line: String,
    /// The HUD's words, from `ui/hud.ui`.
    hud: Option<GameUi>,
}

impl Game {
    fn new() -> Self {
        let mut actions = Actions::default();
        let bound = actions.bind_all([
            (Act::Move, Binding::WASD),
            (Act::Move, Binding::ARROWS),
            (Act::Move, Binding::stick(Stick::Left)),
            (Act::Jump, Binding::Button(Source::Key(Key::Space))),
            (
                Act::Jump,
                Binding::Button(Source::PadButton(PadButton::South)),
            ),
            (Act::Sprint, Binding::Button(Source::Key(Key::ShiftLeft))),
            (Act::Sprint, Binding::Button(Source::Key(Key::ShiftRight))),
            (
                Act::Sprint,
                Binding::Button(Source::PadButton(PadButton::LeftThumb)),
            ),
            (Act::NewRound, Binding::Button(Source::Key(Key::KeyN))),
            (
                Act::NewRound,
                Binding::Button(Source::PadButton(PadButton::North)),
            ),
            (Act::Reload, Binding::Button(Source::Key(Key::KeyR))),
            (
                Act::Reload,
                Binding::Button(Source::PadButton(PadButton::West)),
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
        // What `gg actions` says each control does.
        let walk = "Walks the player on the level: [x, y], right and forward of where it faces by \
                    `Player.yaw` alone; 1 is `Player.speed` units a second";
        actions.describe(Act::Move, walk);
        let jump = "Jumps if the player stands, leaving the ground at `Player.jump_speed` units a \
                    second; a press in the air does nothing. Gravity is 9.81 units a second \
                    squared, times `CharacterController3D.gravity`";
        actions.describe(Act::Jump, jump);
        let sprint = "Sprints while held: walking is `Player.sprint` times as fast";
        actions.describe(Act::Sprint, sprint);
        let reload = "Reloads the gun, which takes `Player.reload_time` seconds, after which it holds \
                      `Player.magazine` rounds; it does nothing with a full magazine or while \
                      reloading. An empty gun's click reloads too";
        actions.describe(Act::Reload, reload);
        let round = "Starts a new round: every target stands up again, its `Target.health` back \
                     at its `Target.hits`, the gun is full and the clock is cleared. `Player.best` \
                     is kept";
        actions.describe(Act::NewRound, round);
        let look = "Turns the view while the cursor is grabbed, `Look.sensitivity` radians a \
                    unit: right turns right, lowering `Look.yaw`, and down looks down, lowering \
                    `Look.pitch`. The pitch stops at `Look.min_pitch` and `Look.max_pitch`, 89° \
                    either way. The right stick looks too";
        actions.describe_control(Control::Motion, look);
        let fire = format!(
            "A click off the UI grabs the cursor and fires nothing. Once it's grabbed, each fires \
             along the view from the eye, as a pad's trigger does at any time, hitting what it \
             meets first, up to {RANGE} units. A `Target` flashes and throws sparks, and the hit \
             that takes its last `Target.health` sinks it. Anything else throws dust and keeps a \
             `Mark` for {MARK} seconds. Each shot kicks the `Gun` and sends a `Round`. It counts in \
             `Player.shots`, and each hit in `Player.hits`"
        );
        actions.describe(Act::Fire, fire);
        let escape = Control::Source(Source::Key(Key::Escape));
        actions.describe_control(escape, "Lets go of the cursor, so the mouse stops looking");
        Self {
            actions,
            commands: Queue::new(),
            sounds: None,
            grab: CursorGrab::default(),
            line: String::new(),
            hud: None,
        }
    }
}

/// The game's ticks: the rounds and marks of earlier shots, the commands, then the player and its
/// gun, the slides, the walk, the steps and the clock.
struct Play {
    commands: Queued<Command>,
    /// `None` in tests that load nothing.
    sounds: Option<Sounds>,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        // First, so that a shot's round shows at the muzzle for a tick.
        fly_rounds(world);
        fade_marks(world);
        for command in self.commands.drain() {
            apply(world, &command, self.sounds);
        }
        act(world, self.sounds);
        slide(world);
        // The player walks where it looks. The controller keeps its fall or jump.
        let walkers = world.query_mut::<(&Player, &Look, &mut CharacterController3D)>();
        for (player, look, controller) in walkers {
            let turn = look.heading();
            let pace = match player.sprinting {
                true => player.speed * player.sprint,
                false => player.speed,
            };
            let across = turn * Vec3::new(player.heading.x, 0.0, -player.heading.y) * pace;
            controller.velocity = Vec3::new(across.x, controller.velocity.y, across.z);
        }
        // Animation's step ends the sparks that are done.
        step_animation(world);
        step_physics(world);
        animate(world, self.sounds);
        hold_gun(world);
        run_clock(world);
        // The camera goes to the eye, where the step left the player.
        step_cameras(world);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// Applies `command` to `world`.
fn apply(world: &mut World, command: &Command, sounds: Option<Sounds>) {
    match *command {
        Command::Look { by } => turn_looks(world, by),
        Command::Fire => fire(world, sounds),
    }
}

/// Plays `of` the game's sounds from `place`, once they're loaded.
fn play(world: &mut World, sounds: Option<Sounds>, of: fn(&Sounds) -> Sound, place: Place) {
    if let Some(sounds) = &sounds {
        world.play_sound(of(sounds), place);
    }
}

/// Applies the actions as the input left them: the walk, the sprint, and a press of jump, reload
/// or a new round. The run's player is 0 outside a session.
fn act(world: &mut World, sounds: Option<Sounds>) {
    let heading = world.action_state(0, Act::Move).value;
    let sprinting = world.action_state(0, Act::Sprint).held();
    let jump = world.action_state(0, Act::Jump).pressed;
    let reload = world.action_state(0, Act::Reload).pressed;
    if world.action_state(0, Act::NewRound).pressed {
        new_round(world);
    }
    let mut reloads = false;
    let players = world.query_mut::<(&mut Player, &mut CharacterController3D)>();
    for (player, controller) in players {
        player.heading = heading;
        player.sprinting = sprinting;
        if jump && controller.grounded {
            controller.velocity.y = player.jump_speed;
        }
        reloads |= reload && start_reload(player);
    }
    if reloads {
        play(world, sounds, |sounds| sounds.reload, Place::Nowhere);
    }
}

/// Stands every target back up with its health back at its `hits`, fills the gun and clears the
/// round's clock.
fn new_round(world: &mut World) {
    for (target, at) in world.query_mut::<(&mut Target, &mut Transform)>() {
        if target.health == 0 {
            at.translation.y += DROP;
        }
        target.health = target.hits;
    }
    for player in world.query_mut::<&mut Player>() {
        player.ammo = player.magazine;
        player.reload = 0.0;
        player.clock = 0.0;
        player.running = false;
        player.finished = false;
    }
}

/// Starts a reload of `player`'s gun, unless it's full or already reloading. Returns whether it
/// did.
fn start_reload(player: &mut Player) -> bool {
    let starts = player.reload <= 0.0 && player.ammo < player.magazine;
    if starts {
        player.reload = player.reload_time.max(Tick::SECONDS);
    }
    starts
}

/// Casts a ray from the player's eye along its view, hits what it meets first, and shows the shot
/// whether that's a target, a wall or nothing.
///
/// The eye is the player's place and the offset of the camera that follows it.
fn fire(world: &mut World, sounds: Option<Sounds>) {
    let eye = world.query::<&CameraFollow>().next().copied();
    let Some((shooter, offset)) = eye.and_then(|eye| Some((eye.target?, eye.offset))) else {
        return;
    };
    let Some((player, look, at)) = world.fetch_mut::<(&mut Player, &Look, &Transform)>(shooter)
    else {
        return;
    };
    // A gun that is reloading or empty doesn't fire. An empty gun reloads.
    if player.reload > 0.0 || player.ammo == 0 {
        let reloads = start_reload(player);
        play(world, sounds, |sounds| sounds.empty, Place::Nowhere);
        if reloads {
            play(world, sounds, |sounds| sounds.reload, Place::Nowhere);
        }
        return;
    }
    player.ammo -= 1;
    // The first shot of a round starts its clock.
    if !player.running && !player.finished {
        player.running = true;
        player.clock = 0.0;
    }
    let turn = look.rotation();
    let ray = Ray {
        origin: at.translation + offset.as_dvec3(),
        direction: turn * Vec3::NEG_Z,
        max_distance: RANGE,
        exclude: Some(shooter),
    };
    let hit = world.cast_ray(ray);
    let end = hit.map_or(ray.origin + (ray.direction * RANGE).as_dvec3(), |hit| {
        hit.point
    });
    // The next physics step moves the collider of a target that a shot sinks. Several shots can
    // reach it before then.
    let target = hit.map(|hit| world.get::<Target>(hit.entity).map(|target| target.health));
    let downed = match (hit, target) {
        (Some(hit), Some(Some(1..))) => Some(hit_target(world, hit, sounds)),
        (Some(hit), Some(None)) => {
            spawn_impact(world, hit);
            play(world, sounds, |sounds| sounds.impact, Place::At(hit.point));
            None
        }
        _ => None,
    };
    if let Some(player) = world.get_mut::<Player>(shooter) {
        player.shots = player.shots.saturating_add(1);
        player.hits = player.hits.saturating_add(u32::from(downed.is_some()));
    }
    // The gun answers every shot, and the crosshair every hit.
    if let Some(muzzle) = muzzle(world) {
        let from = ray.origin + (turn * muzzle).as_dvec3();
        spawn_round(world, from, end, ray.origin);
    }
    for gun in world.query_mut::<&mut Gun>() {
        gun.kick = 1.0;
        if let Some(downed) = downed {
            (gun.marker, gun.downed) = (MARKER, downed);
        }
    }
    for muzzle in world.query_mut::<&mut Muzzle>() {
        muzzle.flash = 1.0;
    }
    for shake in world.query_mut::<&mut CameraShake>() {
        shake.add(0.3);
    }
    play(world, sounds, |sounds| sounds.shot, Place::Nowhere);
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

/// Where the barrel of the gun ends as it rests, from the camera.
fn muzzle(world: &World) -> Option<Vec3> {
    let (_, muzzle, gun) = world.query::<(&Muzzle, &Transform, &Parent)>().next()?;
    let (held, at) = (world.get::<Gun>(gun.0)?, world.get::<Transform>(gun.0)?);
    Some(held.rest + AHEAD * (at.scale * muzzle.translation.as_vec3()))
}

/// Takes a hit's toll of its target: a flash, sparks where the hit landed, and, on the last hit,
/// the target itself. Returns whether it was the last.
fn hit_target(world: &mut World, hit: Hit3D, sounds: Option<Sounds>) -> bool {
    let tint = world
        .get::<Tint>(hit.entity)
        .map_or(Vec4::ONE, |tint| tint.0);
    let Some((target, at)) = world.fetch_mut::<(&mut Target, &mut Transform)>(hit.entity) else {
        return false;
    };
    // A hit during a flash leaves `base` as it was: the flash hid that tint.
    if target.flash <= 0.0 {
        target.base = tint;
    }
    target.flash = FLASH;
    target.health = target.health.saturating_sub(1);
    let (points, health) = (target.points, target.health);
    let downed = health == 0;
    if downed {
        // The target sinks below the floor, where no shot reaches, until the next round.
        at.translation.y -= DROP;
        info!(points, "Target down");
        play(world, sounds, |sounds| sounds.down, Place::At(hit.point));
    } else {
        info!(points, health, "Target hit");
        play(world, sounds, |sounds| sounds.hit, Place::At(hit.point));
    }
    spawn_sparks(world, hit);
    downed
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

/// Runs the round's clock, and stops it as the last target goes down.
fn run_clock(world: &mut World) {
    let up = world.query::<&Target>().any(|target| target.health > 0);
    for player in world.query_mut::<&mut Player>() {
        if !player.running {
            continue;
        }
        player.clock += Tick::SECONDS;
        if !up {
            player.running = false;
            player.finished = true;
            if player.best <= 0.0 || player.clock < player.best {
                player.best = player.clock;
            }
            info!(seconds = player.clock, best = player.best, "Round done");
        }
    }
}

/// Slides each sliding target along its line, turning it back at either end.
fn slide(world: &mut World) {
    for (slide, body, at) in world.query_mut::<(&mut Slide, &mut RigidBody3D, &Transform)>() {
        let offset = (at.translation.as_vec3() - slide.center).dot(slide.axis);
        if offset >= slide.range {
            slide.dir = -1.0;
        } else if offset <= -slide.range {
            slide.dir = 1.0;
        }
        body.velocity = slide.axis * slide.speed * slide.dir;
    }
}

/// Runs the reload and the flash of each target down.
fn animate(world: &mut World, sounds: Option<Sounds>) {
    let dt = Tick::SECONDS;
    let white = Vec4::new(4.0, 4.0, 4.0, 1.0);
    let mut loaded = false;
    for player in world.query_mut::<&mut Player>() {
        if player.reload > 0.0 {
            player.reload = (player.reload - dt).max(0.0);
            if player.reload == 0.0 {
                player.ammo = player.magazine;
                loaded = true;
            }
        }
    }
    if loaded {
        play(world, sounds, |sounds| sounds.loaded, Place::Nowhere);
    }
    for (target, tint) in world.query_mut::<(&mut Target, &mut Tint)>() {
        if target.flash > 0.0 {
            target.flash = (target.flash - dt).max(0.0);
            tint.0 = target.base.lerp(white, target.flash / FLASH);
        }
    }
}

/// Holds each gun where it rests, kicked back by its last shot and dipped through a reload, and
/// lets its muzzle's flash die down.
fn hold_gun(world: &mut World) {
    let dt = Tick::SECONDS;
    let reload = world
        .query::<&Player>()
        .next()
        .map_or(0.0, |player| player.reload / player.reload_time.max(dt));
    let dip = libm::sinf(reload.clamp(0.0, 1.0) * PI);
    for (gun, at) in world.query_mut::<(&mut Gun, &mut Transform)>() {
        // Sharp at first, then settling.
        let kick = gun.kick * gun.kick;
        let by = Vec3::new(0.0, 0.008 * kick - 0.14 * dip, 0.05 * kick);
        at.translation = (gun.rest + by).as_dvec3();
        at.rotation = Quat::from_rotation_x(0.14 * kick - 0.8 * dip) * AHEAD;
        gun.kick = (gun.kick - dt / KICK).max(0.0);
        gun.marker = (gun.marker - dt).max(0.0);
    }
    for (muzzle, glow, light) in world.query_mut::<(&mut Muzzle, &mut Circle, &mut Light)>() {
        glow.color.w = muzzle.flash;
        light.intensity = muzzle.light * muzzle.flash;
        muzzle.flash = (muzzle.flash - dt / MUZZLE_FLASH).max(0.0);
    }
}

/// Writes `seconds` to `out` like a clock, to the hundredth: `0:03.42`, `1:00.00`.
fn write_clock(out: &mut String, seconds: f32) {
    // Rounded to whole hundredths first, so 59.996 reads `1:00.00`, not `0:60.00`.
    let hundredths = (seconds.max(0.0) * 100.0).round() as u64;
    let (minutes, seconds) = (hundredths / 6000, hundredths / 100 % 60);
    write!(out, "{minutes}:{seconds:02}.{:02}", hundredths % 100).expect("a string takes any text");
}

/// Draws the crosshair in the middle of `canvas`: four bars, which a shot spreads apart, and four
/// more across them for a moment after a hit, red where it took its target down.
fn draw_crosshair(canvas: &mut Canvas<'_>, gun: Option<Gun>, reloads: bool) {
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
    let color = match reloads {
        true => Vec4::new(1.0, 0.45, 0.25, 0.6),
        false => Vec4::new(1.0, 1.0, 1.0, 0.85),
    };
    let spread = gun.map_or(0.0, |gun| 14.0 * gun.kick);
    bars(0.0, 5.0 + spread, Vec2::new(10.0, 3.0), color);
    if let Some(gun) = gun.filter(|gun| gun.marker > 0.0) {
        let shown = gun.marker / MARKER;
        let color = match gun.downed {
            true => Vec4::new(1.0, 0.12, 0.08, shown),
            false => Vec4::new(1.0, 1.0, 1.0, shown),
        };
        bars(FRAC_PI_4, 16.0, Vec2::new(16.0, 4.0), color);
    }
}

impl Layer for Game {
    /// Registers the game's components, which the start scene names, and loads its HUD and sounds.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.world_mut()
            .register_all::<(Player, Target, Slide, Look, Gun, Muzzle, Round, Mark)>()?;
        self.hud = Some(cx.add_ui("hud", "ui/hud.ui")?);
        let sound =
            |cx: &mut Context, name: &str| cx.add_sound(name, format!("sounds/{name}.sound"));
        self.sounds = Some(Sounds {
            shot: sound(cx, "shot")?,
            empty: sound(cx, "empty")?,
            reload: sound(cx, "reload")?,
            loaded: sound(cx, "loaded")?,
            hit: sound(cx, "hit")?,
            down: sound(cx, "down")?,
            impact: sound(cx, "impact")?,
        });
        Ok(())
    }

    /// Loads the start scene. Development builds watch it as the game runs and apply its saves. A
    /// scene that doesn't load ends the run with its error.
    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.load_start_scene()?;
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        let (commands, sounds) = (self.commands.queued(), self.sounds);
        Some(Ticks::new(Play { commands, sounds }))
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    /// Grabs the cursor while the mouse looks, and draws the HUD.
    fn update(&mut self, cx: &mut Context, _: Duration) {
        cx.set_stick_as_mouse(Some(Stick::Right));
        self.grab.update(cx);
        let player = cx.world().query::<&Player>().next().copied();
        if let Some(hud) = self.hud {
            hud.set(cx, "finished", player.is_some_and(|player| player.finished));
            hud.draw(cx);
        }
        let gun = cx.world().query::<&Gun>().next().copied();
        let mut canvas = cx.canvas([Align::Center; 2]);
        // A reload dims the crosshair.
        let reloads = player.is_some_and(|player| player.reload > 0.0);
        draw_crosshair(&mut canvas, gun, reloads);
        let Some(player) = player else {
            return;
        };
        let text = |size: f32, color: Vec4, align: [Align; 2]| TextStyle {
            font: None,
            size,
            color,
            align,
        };
        if player.reload > 0.0 {
            let style = text(34.0, Vec4::new(1.0, 0.6, 0.3, 1.0), [Align::Center; 2]);
            let at = Mat4::from_translation(Vec3::new(0.0, -64.0, 0.0));
            canvas.draw_text(at, "Reloading", &style);
        }
        let mut top = cx.canvas([Align::Center, Align::Start]);
        let color = match player.finished {
            true => Vec4::new(0.5, 1.0, 0.5, 1.0),
            false => Vec4::ONE,
        };
        let style = text(64.0, color, [Align::Center; 2]);
        let at = Mat4::from_translation(Vec3::new(0.0, -70.0, 0.0));
        let line = &mut self.line;
        line.clear();
        write_clock(line, player.clock);
        top.draw_text(at, line, &style);
        line.clear();
        match player.best > 0.0 {
            true => {
                line.push_str("Best ");
                write_clock(line, player.best);
            }
            false => line.push_str("Best --"),
        }
        let style = text(30.0, Vec4::new(1.0, 0.85, 0.5, 1.0), [Align::Center; 2]);
        let at = Mat4::from_translation(Vec3::new(0.0, -128.0, 0.0));
        top.draw_text(at, line, &style);
        let mut corner = cx.canvas([Align::End, Align::End]);
        let low = player.ammo == 0 || player.reload > 0.0;
        let color = match low {
            true => Vec4::new(1.0, 0.35, 0.2, 1.0),
            false => Vec4::new(1.0, 1.0, 1.0, 1.0),
        };
        let style = text(56.0, color, [Align::End, Align::End]);
        let at = Mat4::from_translation(Vec3::new(-48.0, 44.0, 0.0));
        line.clear();
        write!(line, "{} / {}", player.ammo, player.magazine).expect("a string takes any text");
        corner.draw_text(at, line, &style);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        let commands = &self.commands;
        let meant = self.grab.event(cx, event);
        // A click while the cursor is free grabs it, and does nothing else.
        let grabs = matches!(event, Event::MouseButton { pressed: true, .. })
            && !matches!(meant, Grab::Button { .. });
        if !grabs {
            // Queued as input for the next tick, which reads it.
            self.actions.event_shared(cx, event, |change| {
                if let Change::Pressed(Act::Fire) = change {
                    commands.push(Command::Fire);
                }
            });
        }
        if let Grab::Motion(by) = meant {
            commands.look(by, |by| Command::Look { by });
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use gg_engine::LookTurns;

    use super::*;

    fn fixed() -> RigidBody3D {
        RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        }
    }

    fn spawn_target(world: &mut World, z: f64, hits: u32) -> Entity {
        world.spawn((
            Transform::from_xyz(0.0, 1.7, z),
            Target {
                points: 1,
                hits,
                health: hits,
                flash: 0.0,
                base: Vec4::ONE,
            },
            fixed(),
            SphereCollider3D::default(),
        ))
    }

    /// A floor, a player 10 units from a target straight ahead, and a camera.
    fn arena() -> (Context, Entity, Entity) {
        let mut cx = Context::seeded(1);
        let world = cx.world_mut();
        world
            .register_all::<(Player, Target, Slide, Look, Gun, Muzzle, Round, Mark)>()
            .expect("they register");
        let floor = Transform::from_xyz(0.0, -0.5, 0.0).with_scale(Vec3::new(40.0, 1.0, 40.0));
        world.spawn((floor, fixed(), BoxCollider3D::default()));
        let player = Player {
            speed: 8.0,
            sprint: 1.6,
            jump_speed: 6.5,
            heading: Vec2::ZERO,
            sprinting: false,
            ammo: 12,
            magazine: 12,
            reload: 0.0,
            reload_time: 1.0,
            clock: 0.0,
            running: false,
            finished: false,
            best: 0.0,
            shots: 0,
            hits: 0,
        };
        let look = Look {
            turns: LookTurns::Nothing,
            ..Look::default()
        };
        let player = world.spawn((
            Transform::from_xyz(0.0, 1.0, 5.0),
            player,
            look,
            CharacterController3D::default(),
            CapsuleCollider3D {
                height: 1.8,
                radius: 0.35,
                ..CapsuleCollider3D::default()
            },
        ));
        let target = spawn_target(world, -5.0, 3);
        let camera = Camera {
            projection: Projection::Perspective {
                fov: 1.2,
                near: 0.1,
            },
            primary: true,
        };
        let eye = CameraFollow {
            offset: Vec3::Y * 0.7,
            look_at: false,
            turn_with_look: true,
            lag: 0.0,
            ..CameraFollow::of(player)
        };
        let camera = world.spawn((Transform::IDENTITY, camera, eye, CameraShake::default()));
        let rest = Vec3::new(0.1, -0.2, -0.3);
        let held = Gun {
            rest,
            kick: 0.0,
            marker: 0.0,
            downed: false,
        };
        let gun = world.spawn((Transform::from_translation(rest.as_dvec3()), held));
        world.set_parent(gun, Some(camera)).expect("alive");
        let dark = Muzzle {
            flash: 0.0,
            light: 40_000.0,
        };
        let glow = Circle {
            color: Vec4::new(3.0, 2.0, 1.0, 0.0),
            ..Circle::default()
        };
        let end = Transform::from_xyz(0.0, 0.0, 0.3);
        let muzzle = world.spawn((end, dark, glow, Light::default()));
        world.set_parent(muzzle, Some(gun)).expect("alive");
        (cx, player, target)
    }

    /// The one component of its type.
    fn only<C: Component + Copy>(cx: &Context) -> C {
        *cx.world().query::<&C>().next().expect("one")
    }

    fn count<C: Component>(cx: &Context) -> usize {
        cx.world().query::<&C>().count()
    }

    /// Runs `game`'s ticks `count` times on the input queued.
    fn run(game: &mut Ticks, cx: &mut Context, count: u64) {
        for number in 0..count {
            cx.tick_with(game, Tick { number });
        }
    }

    /// Fires once per tick.
    fn shoot(game: &Game, ticks: &mut Ticks, cx: &mut Context, shots: u32) {
        for _ in 0..shots {
            game.commands.push(Command::Fire);
            run(ticks, cx, 1);
        }
    }

    /// Presses or lets go of `key`, as the window would.
    fn key(game: &mut Game, cx: &mut Context, key: Key, pressed: bool) {
        let event = Event::Key {
            key,
            pressed,
            repeat: false,
        };
        let _ = game.event(cx, &event);
    }

    /// Presses `key` and lets go of it before the next tick.
    fn tap(game: &mut Game, cx: &mut Context, tapped: Key) {
        key(game, cx, tapped, true);
        key(game, cx, tapped, false);
    }

    /// The start scene saves to its own bytes, so a `gg scene save` changes only what was edited.
    #[test]
    fn the_scene_saves_as_it_is() {
        Context::assert_start_scene_saves(env!("CARGO_MANIFEST_DIR"), &mut Game::new());
    }

    #[test]
    fn walking_looking_jumping_and_the_camera_follow_the_player() {
        let (mut cx, player, _) = arena();
        let mut game = Game::new();
        let mut ticks = game.ticks().expect("it ticks");
        run(&mut ticks, &mut cx, 30);
        let at = |cx: &Context| {
            cx.world()
                .get::<Transform>(player)
                .expect("placed")
                .translation
        };
        let start = at(&cx);
        key(&mut game, &mut cx, Key::KeyW, true);
        run(&mut ticks, &mut cx, 30);
        let walked = at(&cx);
        assert!(
            walked.z < start.z - 2.0 && walked.x.abs() < 0.01,
            "{walked}"
        );
        // A quarter turn left, then forward goes along -X.
        let by = Vec2::new(-std::f32::consts::FRAC_PI_2 / 0.0025, 0.0);
        game.commands.push(Command::Look { by });
        run(&mut ticks, &mut cx, 30);
        let turned = at(&cx);
        assert!(turned.x < walked.x - 2.0, "{turned}");
        key(&mut game, &mut cx, Key::KeyW, false);
        tap(&mut game, &mut cx, Key::Space);
        run(&mut ticks, &mut cx, 10);
        let up = at(&cx);
        assert!(up.y > turned.y + 0.5, "{up}");
        let (camera, _) = (cx.world().query::<(&Transform, &Camera)>())
            .next()
            .expect("a camera");
        assert!((camera.translation - up - DVec3::Y * 0.7).length() < 1e-6);
        let look = cx.world().get::<Look>(player).expect("a look");
        assert_eq!(camera.rotation, look.rotation());
    }

    /// A click grabs the cursor and fires nothing. Once it's grabbed, a click fires and the mouse
    /// looks, and Escape lets go.
    #[test]
    fn a_click_grabs_the_cursor_and_then_fires() {
        let (mut cx, _, _) = arena();
        let mut game = Game::new();
        let click = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        let motion = Event::MouseMotion { x: 10.0, y: 0.0 };
        let _ = game.event(&mut cx, &motion);
        let _ = game.event(&mut cx, &click);
        game.update(&mut cx, Duration::from_millis(16));
        assert!(cx.cursor_grabbed());
        let mut queued = game.commands.queued();
        let mut taken = || {
            queued.receive();
            queued.share(1.0);
            queued.drain().collect::<Vec<_>>()
        };
        assert_eq!(taken(), []);
        let _ = game.event(&mut cx, &click);
        let _ = game.event(&mut cx, &motion);
        let _ = game.event(&mut cx, &motion);
        let by = Vec2::new(20.0, 0.0);
        assert_eq!(taken(), [Command::Fire, Command::Look { by }]);
        key(&mut game, &mut cx, Key::Escape, true);
        game.update(&mut cx, Duration::from_millis(16));
        assert!(!cx.cursor_grabbed());
    }

    #[test]
    fn three_shots_sink_the_target_they_hit_and_only_that() {
        let (mut cx, player, target) = arena();
        let behind = spawn_target(cx.world_mut(), -10.0, 1);
        let mut game = Game::new();
        let mut ticks = game.ticks().expect("it ticks");
        run(&mut ticks, &mut cx, 10);
        let sparks = count::<DespawnWhenDone>;
        // A shot aimed away from the target hits nothing.
        let by = Vec2::new(400.0, 0.0);
        game.commands.push(Command::Look { by });
        shoot(&game, &mut ticks, &mut cx, 1);
        let shooter = cx.world().get::<Player>(player).expect("a player");
        assert!(shooter.running);
        assert_eq!((shooter.shots, shooter.hits, sparks(&cx)), (1, 0, 0));
        let by = Vec2::new(-400.0, 0.0);
        game.commands.push(Command::Look { by });
        // It takes three hits, each throwing sparks.
        for hit in 1..=3 {
            shoot(&game, &mut ticks, &mut cx, 1);
            let at = cx.world().get::<Transform>(target).expect("placed");
            assert_eq!(at.translation.y < 0.0, hit == 3);
            assert_eq!(sparks(&cx), hit);
        }
        // Only now can the next shot reach the target behind it and end the round.
        assert_eq!(
            cx.world().get::<Target>(behind).expect("a target").health,
            1
        );
        assert!(cx.world().get::<Player>(player).expect("a player").running);
        shoot(&game, &mut ticks, &mut cx, 1);
        let shooter = cx.world().get::<Player>(player).expect("a player");
        assert_eq!((shooter.shots, shooter.hits), (5, 4));
        assert!(shooter.finished && !shooter.running && shooter.best > 0.0);
        assert_eq!(shooter.best, shooter.clock);
        // The sparks burn out and go.
        run(&mut ticks, &mut cx, 70);
        assert_eq!(sparks(&cx), 0);
    }

    /// Every shot kicks and flashes the gun and sends a round from its muzzle to where it lands,
    /// whether that's a target, the floor or nothing. Only a hit marks the crosshair, and only
    /// what isn't a target takes a mark, which goes in time.
    #[test]
    fn every_shot_shows_whatever_it_meets() {
        let (mut cx, player, _) = arena();
        let mut game = Game::new();
        let mut ticks = game.ticks().expect("it ticks");
        let eye = |cx: &Context| {
            let at = cx.world().get::<Transform>(player).expect("placed");
            at.translation + DVec3::Y * 0.7
        };
        // How far up it looks, how far its round goes, and the marks and hits it leaves.
        let shots = [
            (1.0, RANGE, 0, false),
            (-0.5, 0.0, 1, false),
            (0.0, 9.5, 1, true),
        ];
        for (pitch, reach, marks, hits) in shots {
            run(&mut ticks, &mut cx, 120);
            assert_eq!(count::<Round>(&cx), 0, "the last one got there");
            assert_eq!((only::<Gun>(&cx).kick, only::<Gun>(&cx).marker), (0.0, 0.0));
            assert_eq!(only::<Light>(&cx).intensity, 0.0);
            let look = cx.world_mut().get_mut::<Look>(player).expect("a look");
            look.pitch = pitch;
            shoot(&game, &mut ticks, &mut cx, 1);
            let gun = only::<Gun>(&cx);
            assert!(gun.kick > 0.5 && only::<CameraShake>(&cx).trauma > 0.0);
            assert_eq!((gun.marker > 0.0, gun.downed), (hits, false), "at {pitch}");
            assert_eq!(only::<Light>(&cx).intensity, 40_000.0);
            assert_eq!(count::<Mark>(&cx), marks, "at {pitch}");
            // The round's tail is at the muzzle, by the eye, and its way ends where the ray did.
            let world = cx.world();
            let (round, at) = (world.query::<(&Round, &Transform)>()).next().expect("one");
            let half = (round.way * ROUND_LENGTH / 2.0).as_dvec3();
            let (tail, tip) = (at.translation - half, at.translation + half);
            assert!((tail - eye(&cx)).length() < 0.8, "{tail}");
            let end = tip + (round.way * round.left).as_dvec3();
            let expected = if pitch < 0.0 {
                eye(&cx).y / libm::sin(0.5)
            } else {
                f64::from(reach)
            };
            let went = (end - eye(&cx)).length();
            assert!((went - expected).abs() < 0.05, "{went}, not {expected}");
        }
        run(&mut ticks, &mut cx, (MARK / Tick::SECONDS).ceil() as u64);
        assert_eq!(count::<Mark>(&cx), 0, "marks go");
    }

    /// A new round stands a target up with its own `hits`, and a second round's slower time leaves
    /// the best as it was.
    #[test]
    fn a_new_round_gives_each_target_its_hits_and_keeps_the_best() {
        let (mut cx, player, target) = arena();
        cx.world_mut()
            .get_mut::<Target>(target)
            .expect("a target")
            .hits = 5;
        let mut game = Game::new();
        let mut ticks = game.ticks().expect("it ticks");
        run(&mut ticks, &mut cx, 10);
        shoot(&game, &mut ticks, &mut cx, 2);
        // Two clicks before the same tick must sink and score the last hit just once.
        game.commands.push(Command::Fire);
        shoot(&game, &mut ticks, &mut cx, 1);
        assert_eq!(cx.world().get::<Player>(player).unwrap().hits, 3);
        let best = cx.world().get::<Player>(player).expect("a player").best;
        tap(&mut game, &mut cx, Key::KeyN);
        run(&mut ticks, &mut cx, 1);
        let stood = cx.world().get::<Target>(target).expect("a target");
        assert_eq!(stood.health, 5);
        let at = cx
            .world()
            .get::<Transform>(target)
            .expect("placed")
            .translation;
        assert!(at.y > 0.0, "{at}");
        let shooter = cx.world().get::<Player>(player).expect("a player");
        assert!(!shooter.finished && shooter.clock == 0.0 && shooter.ammo == 12);
        // Five hits a tick apart take longer than three: the best stays.
        shoot(&game, &mut ticks, &mut cx, 5);
        let shooter = cx.world().get::<Player>(player).expect("a player");
        assert!(
            shooter.finished && shooter.clock > best,
            "{}",
            shooter.clock
        );
        assert_eq!(shooter.best, best);
    }

    /// A full gun doesn't reload. An empty gun's click reloads it and fires nothing, and the gun
    /// fires again once `reload_time` has passed.
    #[test]
    fn an_empty_gun_reloads_and_a_full_one_doesnt() {
        let (mut cx, player, _) = arena();
        let mut game = Game::new();
        let mut ticks = game.ticks().expect("it ticks");
        run(&mut ticks, &mut cx, 10);
        tap(&mut game, &mut cx, Key::KeyR);
        run(&mut ticks, &mut cx, 1);
        let shooter = |cx: &Context| *cx.world().get::<Player>(player).expect("a player");
        assert_eq!(shooter(&cx).reload, 0.0);
        // Aimed away, so no target's hit ends the round.
        game.commands.push(Command::Look {
            by: Vec2::new(400.0, 0.0),
        });
        cx.world_mut()
            .get_mut::<Player>(player)
            .expect("a player")
            .ammo = 0;
        shoot(&game, &mut ticks, &mut cx, 1);
        let empty = shooter(&cx);
        assert!(empty.reload > 0.0 && empty.shots == 0 && !empty.running);
        let second = (1.0 / Tick::SECONDS).ceil() as u64;
        run(&mut ticks, &mut cx, second);
        assert_eq!((shooter(&cx).reload, shooter(&cx).ammo), (0.0, 12));
        shoot(&game, &mut ticks, &mut cx, 1);
        assert_eq!((shooter(&cx).shots, shooter(&cx).ammo), (1, 11));
        // A manual reload blocks firing even with rounds left in the magazine.
        tap(&mut game, &mut cx, Key::KeyR);
        run(&mut ticks, &mut cx, 1);
        shoot(&game, &mut ticks, &mut cx, 1);
        let loading = shooter(&cx);
        assert!(loading.reload > 0.0);
        assert_eq!((loading.shots, loading.ammo), (1, 11));
    }

    #[test]
    fn a_clock_reads_to_the_hundredth() {
        let read = |seconds: f32| {
            let mut line = String::new();
            write_clock(&mut line, seconds);
            line
        };
        assert_eq!(read(3.42), "0:03.42");
        assert_eq!(read(59.996), "1:00.00");
        assert_eq!(read(-1.0), "0:00.00");
    }
}
