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
//! - A click while the cursor is grabbed fires a ray from the eye. Three hits sink a target, and
//!   each hit throws sparks, which go once they're done (`DespawnWhenDone`), and flashes the
//!   target.
//! - The gun holds 12 rounds. R reloads in a second, and an empty gun's click reloads too.
//! - N stands the targets up for a new round.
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

use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::process::ExitCode;

use gg_engine::prelude::*;
use gg_engine::{
    CursorGrab, DespawnWhenDone, EmitterShape, Grab, Hit3D, Look, ParticleBlend, ParticleEmitter,
    turn_looks,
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

/// The game's layer.
struct Game {
    actions: Actions<Act>,
    commands: Queue<Command>,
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
             along the view from the eye, as a pad's trigger does at any time, hitting the `Target` it meets first, up to {RANGE} units: sparks fly where it lands \
             and the target flashes, and the hit that takes its last `Target.health` sinks it. \
             Each shot counts in `Player.shots`, and each hit in `Player.hits`"
        );
        actions.describe(Act::Fire, fire);
        let escape = Control::Source(Source::Key(Key::Escape));
        actions.describe_control(escape, "Lets go of the cursor, so the mouse stops looking");
        Self {
            actions,
            commands: Queue::new(),
            grab: CursorGrab::default(),
            line: String::new(),
            hud: None,
        }
    }
}

/// The game's ticks: the commands, then the player and its gun, the slides, the walk, the
/// steps and the clock.
struct Play {
    commands: Queued<Command>,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        for command in self.commands.drain() {
            apply(world, &command);
        }
        act(world);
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
        animate(world);
        run_clock(world);
        // The camera goes to the eye, where the step left the player.
        step_cameras(world);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// Applies `command` to `world`.
fn apply(world: &mut World, command: &Command) {
    match *command {
        Command::Look { by } => turn_looks(world, by),
        Command::Fire => fire(world),
    }
}

/// Applies the actions as the input left them: the walk, the sprint, and a press of jump, reload
/// or a new round. The run's player is 0 outside a session.
fn act(world: &mut World) {
    let heading = world.action_state(0, Act::Move).value;
    let sprinting = world.action_state(0, Act::Sprint).held();
    let jump = world.action_state(0, Act::Jump).pressed;
    let reload = world.action_state(0, Act::Reload).pressed;
    if world.action_state(0, Act::NewRound).pressed {
        new_round(world);
    }
    let players = world.query_mut::<(&mut Player, &mut CharacterController3D)>();
    for (player, controller) in players {
        player.heading = heading;
        player.sprinting = sprinting;
        if jump && controller.grounded {
            controller.velocity.y = player.jump_speed;
        }
        if reload {
            start_reload(player);
        }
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

/// Starts a reload of `player`'s gun, unless it's full or already reloading.
fn start_reload(player: &mut Player) {
    if player.reload <= 0.0 && player.ammo < player.magazine {
        player.reload = player.reload_time.max(Tick::SECONDS);
    }
}

/// Casts a ray from the player's eye along its view, and hits the target it meets first.
///
/// The eye is the player's place and the offset of the camera that follows it.
fn fire(world: &mut World) {
    let eye = world.query::<&CameraFollow>().next().copied();
    let Some((shooter, offset)) = eye.and_then(|eye| Some((eye.target?, eye.offset))) else {
        return;
    };
    let Some((player, look, at)) = world.fetch_mut::<(&mut Player, &Look, &Transform)>(shooter)
    else {
        return;
    };
    // A gun that is reloading or empty doesn't fire. An empty gun reloads.
    if player.reload > 0.0 {
        return;
    }
    if player.ammo == 0 {
        start_reload(player);
        return;
    }
    player.ammo -= 1;
    // The first shot of a round starts its clock.
    if !player.running && !player.finished {
        player.running = true;
        player.clock = 0.0;
    }
    let ray = Ray {
        origin: at.translation + offset.as_dvec3(),
        direction: look.rotation() * Vec3::NEG_Z,
        max_distance: RANGE,
        exclude: Some(shooter),
    };
    let hit = world.cast_ray(ray);
    // The next physics step moves the collider. Several shots can reach it before then.
    let target = hit.filter(|hit| {
        world
            .get::<Target>(hit.entity)
            .is_some_and(|t| t.health > 0)
    });
    if let Some(hit) = target {
        hit_target(world, hit);
    }
    if let Some(player) = world.get_mut::<Player>(shooter) {
        player.shots = player.shots.saturating_add(1);
        player.hits = player.hits.saturating_add(u32::from(target.is_some()));
    }
}

/// Takes a hit's toll of its target: a flash, sparks where the hit landed, and, on the last hit,
/// the target itself.
fn hit_target(world: &mut World, hit: Hit3D) {
    let tint = world
        .get::<Tint>(hit.entity)
        .map_or(Vec4::ONE, |tint| tint.0);
    let Some((target, at)) = world.fetch_mut::<(&mut Target, &mut Transform)>(hit.entity) else {
        return;
    };
    // A hit during a flash leaves `base` as it was: the flash hid that tint.
    if target.flash <= 0.0 {
        target.base = tint;
    }
    target.flash = FLASH;
    target.health = target.health.saturating_sub(1);
    let (points, health) = (target.points, target.health);
    if health == 0 {
        // The target sinks below the floor, where no shot reaches, until the next round.
        at.translation.y -= DROP;
        info!(points, "Target down");
    } else {
        info!(points, health, "Target hit");
    }
    spawn_sparks(world, hit);
}

/// Bursts sparks out of the surface a shot hit, along its normal. They go once they're done.
fn spawn_sparks(world: &mut World, hit: Hit3D) {
    let at = Transform::from_translation(hit.point + (hit.normal * 0.02).as_dvec3())
        .with_rotation(Quat::from_rotation_arc(Vec3::Y, hit.normal));
    let emitter = ParticleEmitter {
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
    };
    world.spawn((at, emitter, DespawnWhenDone::default()));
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
fn animate(world: &mut World) {
    let dt = Tick::SECONDS;
    let white = Vec4::new(4.0, 4.0, 4.0, 1.0);
    for player in world.query_mut::<&mut Player>() {
        if player.reload > 0.0 {
            player.reload = (player.reload - dt).max(0.0);
            if player.reload == 0.0 {
                player.ammo = player.magazine;
            }
        }
    }
    for (target, tint) in world.query_mut::<(&mut Target, &mut Tint)>() {
        if target.flash > 0.0 {
            target.flash = (target.flash - dt).max(0.0);
            tint.0 = target.base.lerp(white, target.flash / FLASH);
        }
    }
}

/// Writes `seconds` to `out` like a clock, to the hundredth: `0:03.42`, `1:00.00`.
fn write_clock(out: &mut String, seconds: f32) {
    // Rounded to whole hundredths first, so 59.996 reads `1:00.00`, not `0:60.00`.
    let hundredths = (seconds.max(0.0) * 100.0).round() as u64;
    let (minutes, seconds) = (hundredths / 6000, hundredths / 100 % 60);
    write!(out, "{minutes}:{seconds:02}.{:02}", hundredths % 100).expect("a string takes any text");
}

impl Layer for Game {
    /// Registers the components the start scene names.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.world_mut()
            .register_all::<(Player, Target, Slide, Look)>()?;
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
        let commands = self.commands.queued();
        Some(Ticks::new(Play { commands }))
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    /// Grabs the cursor while the mouse looks, and draws the HUD.
    fn update(&mut self, cx: &mut Context, _: std::time::Duration) {
        cx.set_stick_as_mouse(Some(Stick::Right));
        self.grab.update(cx);
        let player = cx.world().query::<&Player>().next().copied();
        if let Some(hud) = self.hud {
            hud.set(cx, "finished", player.is_some_and(|player| player.finished));
            hud.draw(cx);
        }
        let mut canvas = cx.canvas([Align::Center; 2]);
        let sprite = Sprite {
            color: Vec4::new(1.0, 1.0, 1.0, 0.85),
            ..Sprite::default()
        };
        // Two bars with a gap between them. A reload dims the bars.
        let sprite = match player {
            Some(player) if player.reload > 0.0 => Sprite {
                color: Vec4::new(1.0, 0.45, 0.25, 0.6),
                ..sprite
            },
            _ => sprite,
        };
        for size in [Vec3::new(26.0, 3.0, 1.0), Vec3::new(3.0, 26.0, 1.0)] {
            canvas.draw_sprite(Mat4::from_scale(size), sprite);
        }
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
            .register_all::<(Player, Target, Slide, Look)>()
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
        world.spawn((Transform::IDENTITY, camera, eye));
        (cx, player, target)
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
        game.update(&mut cx, std::time::Duration::from_millis(16));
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
        game.update(&mut cx, std::time::Duration::from_millis(16));
        assert!(!cx.cursor_grabbed());
    }

    #[test]
    fn three_shots_sink_the_target_they_hit_and_only_that() {
        let (mut cx, player, target) = arena();
        let behind = spawn_target(cx.world_mut(), -10.0, 1);
        let mut game = Game::new();
        let mut ticks = game.ticks().expect("it ticks");
        run(&mut ticks, &mut cx, 10);
        let sparks = |cx: &Context| cx.world().query::<&DespawnWhenDone>().count();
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
