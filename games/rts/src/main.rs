//! rts, a 3D real-time strategy skeleton made with GGEngine.
//!
//! A camera looks down at the ground. WASD or the arrows pan it and the wheel zooms.
//!
//! - A left click selects the unit under the cursor.
//! - A drag selects the units in its box.
//! - A click on empty ground clears the selection.
//! - A double click on a unit selects all the units on the screen.
//! - A right click on the ground orders the selected units there. With Shift held, it adds the
//!   place to the end of the units' [`Route`]. The units walk their route in order.
//! - Each order sounds, and a ring closes in on its place: green for one the units set off on at
//!   once, blue for one added to their routes, and red for one their full routes refuse.
//!
//! Each unit has [`Health`], shown as a small bar above it: green while it's healthy, red as it
//! runs low. Red [`Enemy`] units stand at the far side. A selected unit with an [`Attack`] hits the
//! nearest enemy in its range each time its cooldown ends. A streak of light joins the two, and the
//! enemy flashes and throws sparks. Whatever has no health left bursts and is removed.
//!
//! The HUD (`ui/hud.ui`) shows the controls, and the sounds are the sound files in `sounds/`.
//!
//! The mouse becomes [`Command`]s that name units by entity. Recordings keep those entities by ID.
//! Ticks apply the commands, so a run replays and a restart from a snapshot loses nothing.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]

use std::f32::consts::FRAC_PI_2;
use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use gg_engine::math::libm;
use gg_engine::prelude::*;
use gg_engine::{
    CANVAS_HEIGHT, Circle, Curve, DespawnWhenDone, Ease, EmitterShape, ParticleBlend,
    ParticleEmitter, Ray, SoundOptions, Tween,
};

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game, with the engine's debug overlays. `main` runs it, its recordings replay it, and a
/// restart in place builds it again (`App::hot`).
fn app() -> App {
    let app = gg_engine::game!("rts").hot(app).bounce_light();
    app.layer(Game::new()).debug_overlays()
}

/// The ground's half side. Units and the camera's focus stay within it.
const BOUND: f32 = 28.0;
/// The camera's nearest and farthest distance from its focus.
const ZOOM: [f32; 2] = [8.0, 45.0];
/// How far the camera's focus pans a second at distance 24.
const PAN_SPEED: f32 = 14.0;
/// How far a wheel line moves the camera.
const ZOOM_STEP: f32 = 2.0;
/// Space between units ordered to one place.
const FORMATION: f32 = 2.4;
/// The most places a route holds. A further place is dropped.
const ROUTE_MAX: usize = 8;
/// A drag shorter than this many pixels is a click.
const CLICK_PIXELS: f64 = 5.0;
/// Two clicks on units within this long and `CLICK_PIXELS` of each other are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// The ticks a unit may make little progress before it stops.
const STALL: u32 = 32;
/// The ticks a unit within its radius of its target may make little progress before it stops.
const NEAR_STALL: u32 = 4;
/// A unit's box, for a click's ray to test: half its width, then its height.
const UNIT_BOX: [f32; 2] = [0.4, 1.0];
/// A health bar: its width in world units, how far above the ground it floats, and its thickness
/// in view pixels.
const BAR: [f32; 3] = [1.2, 1.5, 5.0];
/// How far above the ground a shot flies: just over the units, so it clears those in its way.
const SHOT_HEIGHT: f32 = 1.05;
/// How wide a shot's streak is as it's fired, in units, and how long it shows, in seconds.
const SHOT_WIDTH: f32 = 0.34;
const SHOT: f32 = 0.12;
/// How long an enemy flashes when it's hit, in seconds.
const FLASH: f32 = 0.14;
/// An order's ring: how far across it is at first and as it goes, in units, and how long it shows,
/// in seconds.
const RING: [f32; 2] = [3.4, 0.9];
const RING_SHOWS: f32 = 0.5;

/// The camera's rig: its focus on the ground and how far it hovers.
/// Each tick turns the rig into the camera's transform.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct RtsCamera {
    /// The ground point it looks at, as x and z.
    focus: Vec2,
    #[reflect(min = 5.0, default = 24.0)]
    distance: f32,
    /// Radians below the horizon it looks.
    #[reflect(min = 0.2, max = 1.5, default = 0.95)]
    pitch: f32,
    /// The pan the last pan command set: right and up on the screen, of length at most 1.
    pan: Vec2,
}

/// A unit of the player's side. It walks to `target` in a straight line while `moving`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Unit {
    #[reflect(min = 0.0, default = 6.0)]
    speed: f32,
    /// How much room it takes on the ground.
    #[reflect(min = 0.0, default = 0.5)]
    radius: f32,
    selected: bool,
    moving: bool,
    /// The place it walks to, as x and z.
    target: Vec2,
    /// The ticks in a row it has made little progress toward `target`.
    stalled: u32,
}

/// A unit's hit points, shown as a bar above it.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Health {
    #[reflect(min = 0.0, default = 100.0)]
    current: f32,
    #[reflect(min = 1.0, default = 100.0)]
    max: f32,
}

/// The places a unit walks to after `Unit.target`, as x and z, in order.
#[derive(Clone, Debug, Default, PartialEq, Component)]
struct Route {
    points: Vec<Vec2>,
}

/// How a unit of the player's side fights. It attacks only while selected.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Attack {
    /// How far away it can hit an enemy, on the ground.
    #[reflect(min = 0.0, default = 6.0)]
    range: f32,
    /// The health each hit takes.
    #[reflect(min = 0.0, default = 10.0)]
    damage: f32,
    /// The ticks between its hits.
    #[reflect(default = 32)]
    cooldown: u32,
    /// The ticks until it may hit again.
    wait: u32,
}

/// An enemy of the player's units. It stands where it is, and the player's units hit it.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Enemy;

/// A shot's streak or an order's ring. It's only seen: its `Tweens` fade it, and it changes nothing
/// else in the world.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Passing {
    /// How many seconds it still shows.
    #[reflect(min = 0.0)]
    left: f32,
}

/// Something units walk round: a disc on the ground.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Obstacle {
    #[reflect(min = 0.0, default = 1.0)]
    radius: f32,
}

/// What the keys and mouse do, applied at the next tick. Recordings keep them.
#[derive(Clone, Debug, PartialEq, Reflect)]
enum Command {
    /// Pans the camera along `dir` until the next pan command.
    Pan { dir: Vec2 },
    /// Moves the camera in by `lines` of wheel, or out by negative ones.
    Zoom { lines: f32 },
    /// Selects only `unit`, or nothing for `None`.
    Select { unit: Option<Entity> },
    /// Selects only `units`.
    SelectMany { units: Vec<Entity> },
    /// Selects the units on the ground inside the quad: its corners as x and z, in order round.
    SelectBox { corners: [Vec2; 4] },
    /// Sends the selected units to `to`, as x and z, spread round it.
    /// They go at once, or with `queue`, after the places they already walk to.
    Order { to: Vec2, queue: bool },
}

/// What the keys and the mouse's buttons are bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Pan,
    Select,
    Order,
}

/// What the selected units made of an order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    /// One or more set off for it at once.
    Now,
    /// They go there later, after the rest of their routes.
    Later,
    /// None goes there, because their routes are full.
    Refused,
}

/// The game's sounds, from `sounds/`.
#[derive(Clone, Copy)]
struct Sounds {
    /// A unit's attack, where it lands, and an enemy's end.
    attack: Sound,
    hit: Sound,
    down: Sound,
    /// An order taken and one refused.
    order: Sound,
    refused: Sound,
}

/// The game's layer.
struct Game {
    actions: Actions<Act>,
    commands: Queue<Command>,
    /// The game's sounds, once they're loaded.
    sounds: Option<Sounds>,
    /// Where the left button went down, in window pixels, while it's down.
    drag: Option<[f64; 2]>,
    /// When and where the last click on a unit let go, if no other click has happened since.
    last_click: Option<(Instant, [f64; 2])>,
    /// Lists each frame fills afresh, kept to keep their room: the selected units' rings, and
    /// where each health bar floats with how full it is, from 0 to 1.
    rings: Vec<Vec3>,
    bars: Vec<(Vec3, f32)>,
    /// The HUD, from `ui/hud.ui`.
    hud: Option<GameUi>,
}

/// The game's ticks: the commands, then the camera, the units' walks and routes, and the fights.
struct Play {
    commands: Queued<Command>,
    sounds: Option<Sounds>,
    scratch: Scratch,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        // First, so that what this tick's orders and fights show starts whole. Animation's step
        // fades it, and ends the sparks that are done.
        step_animation(world);
        let_pass(world);
        for command in self.commands.drain() {
            apply(world, command, self.sounds);
        }
        steer_camera(world);
        walk_units(world, &mut self.scratch);
        advance_routes(world);
        fight(world, &mut self.scratch, self.sounds);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// Lists that a tick fills afresh. They are kept to keep their room.
#[derive(Default)]
struct Scratch {
    units: Vec<(Entity, Vec2)>,
    obstacles: Vec<(Vec2, f32)>,
    foes: Vec<(Entity, Vec2)>,
    hits: Vec<Hit>,
    dead: Vec<Entity>,
}

/// An attack that landed this tick.
struct Hit {
    /// The unit that attacked and the enemy it hit, and where each stands, as x and z.
    unit: Entity,
    foe: Entity,
    from: Vec2,
    to: Vec2,
    /// The health the enemy loses.
    damage: f32,
}

impl Game {
    fn new() -> Self {
        let mut actions = Actions::default();
        let button = |button| Binding::Button(Source::Button(button));
        let bound = actions.bind_all([
            (Act::Pan, Binding::WASD),
            (Act::Pan, Binding::ARROWS),
            (Act::Select, button(MouseButton::Left)),
            (Act::Order, button(MouseButton::Right)),
        ]);
        bound.expect("each action's bindings are of one kind");
        // What `gg actions` says each control does.
        let pan = format!(
            "Pans `RtsCamera.focus`, the point of the ground (y = 0) the camera looks at: [x, y], \
             right and up the screen, which are +x and -z. 1 is {PAN_SPEED} units a second times \
             `RtsCamera.distance` / 24. The focus stays within {BOUND} units of the origin"
        );
        actions.describe(Act::Pan, pan);
        let zoom = format!(
            "Moves the camera {ZOOM_STEP} units closer to its focus a line scrolled up, positive \
             `y`, and away a line down, keeping `RtsCamera.distance` within {} to {}",
            ZOOM[0], ZOOM[1]
        );
        actions.describe_control(Control::Scroll, zoom);
        let select = format!(
            "Pressed off the UI, it starts a selection at the cursor, and letting go ends it. \
             A drag under {CLICK_PIXELS} pixels is a click that selects the unit under the \
             cursor alone, or clears the selection over empty ground. Two clicks on a unit \
             within {} ms select every unit the view shows. A longer drag selects the units \
             on the ground inside its box. `Unit.selected` says which are",
            DOUBLE_CLICK.as_millis()
        );
        actions.describe(Act::Select, select);
        let order = format!(
            "Pressed off the UI, it orders the selected units to the ground point under the \
             cursor, in a grid {FORMATION} units apart around it and within {BOUND} units of \
             the origin, setting each one's `Unit.target` and `Unit.moving` and emptying its \
             `Route.points`. With Shift held, a unit still walking instead adds the place to \
             `Route.points`, up to {ROUTE_MAX}, and takes each as it arrives. A unit that \
             gains little for {STALL} ticks in a row, or {NEAR_STALL} within its radius of its \
             target, stops short. A ring closes in on the place for {RING_SHOWS} s: green if any \
             unit sets off for it at once, blue if it's added to routes, and red if every route \
             was full. With no unit selected, nothing shows"
        );
        actions.describe(Act::Order, order);
        let cursor = "Where the cursor is picks what a click selects or the ground an order goes \
                      to, and a drag's box follows it";
        actions.describe_control(Control::Cursor, cursor);
        Self {
            actions,
            commands: Queue::new(),
            sounds: None,
            drag: None,
            last_click: None,
            rings: Vec::new(),
            bars: Vec::new(),
            hud: None,
        }
    }

    /// The ticks, which take what the layer queues.
    fn play(&self) -> Play {
        Play {
            commands: self.commands.queued(),
            sounds: self.sounds,
            scratch: Scratch::default(),
        }
    }

    /// Turns a left drag from `start` to `end`, in window pixels, into a selection.
    fn select(&mut self, cx: &Context, start: [f64; 2], end: [f64; 2]) {
        let world = cx.world();
        let moved = libm::hypot(end[0] - start[0], end[1] - start[1]);
        if moved < CLICK_PIXELS {
            let unit = cx.ray(end).and_then(|ray| unit_under(world, ray));
            let now = Instant::now();
            let double = unit.is_some()
                && (self.last_click.take()).is_some_and(|(then, at)| {
                    now.duration_since(then) < DOUBLE_CLICK
                        && libm::hypot(end[0] - at[0], end[1] - at[1]) < CLICK_PIXELS
                });
            if double {
                let units = units_on_screen(cx);
                self.commands.push(Command::SelectMany { units });
            } else {
                self.last_click = unit.map(|_| (now, end));
                self.commands.push(Command::Select { unit });
            }
            return;
        }
        let (x, y) = ([start[0], end[0]], [start[1], end[1]]);
        let ordered = [
            [x[0].min(x[1]), y[0].min(y[1])],
            [x[0].max(x[1]), y[0].max(y[1])],
        ];
        let at = [
            [ordered[0][0], ordered[0][1]],
            [ordered[1][0], ordered[0][1]],
            [ordered[1][0], ordered[1][1]],
            [ordered[0][0], ordered[1][1]],
        ];
        let mut corners = [Vec2::ZERO; 4];
        for (corner, pixel) in corners.iter_mut().zip(at) {
            let Some(hit) = cx.ray(pixel).and_then(|ray| ground(&ray)) else {
                return;
            };
            *corner = hit;
        }
        self.commands.push(Command::SelectBox { corners });
    }
}

impl Layer for Game {
    /// Registers the components the start scene names, and loads the game's sounds.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        let world = cx.world_mut();
        world.register::<RtsCamera>()?;
        world.register::<Unit>()?;
        world.register::<Health>()?;
        world.register::<Attack>()?;
        world.register::<Route>()?;
        world.register::<Enemy>()?;
        world.register::<Obstacle>()?;
        world.register::<Passing>()?;
        let sound =
            |cx: &mut Context, name: &str| cx.add_sound(name, format!("sounds/{name}.sound"));
        self.sounds = Some(Sounds {
            attack: sound(cx, "attack")?,
            hit: sound(cx, "hit")?,
            down: sound(cx, "down")?,
            order: sound(cx, "order")?,
            refused: sound(cx, "refused")?,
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

    /// Lets go of what was held when the world was taken, such as when `gg run` restarts the game.
    fn restored(&mut self, _: &mut Context) {
        self.commands.push(Command::Pan { dir: Vec2::ZERO });
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(self.play()))
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    fn update(&mut self, cx: &mut Context, _: std::time::Duration) {
        let rings = &mut self.rings;
        rings.clear();
        for (unit, at) in cx.world().query::<(&Unit, &Transform)>() {
            if unit.selected {
                rings.push(at.translation.as_vec3());
            }
        }
        let lie = Quat::from_rotation_x(-FRAC_PI_2);
        let ring = Circle {
            color: Vec4::new(1.0, 0.85, 0.1, 1.0),
            thickness: 0.12,
            fade: 0.0,
        };
        for &at in &*rings {
            let at = at + Vec3::Y * 0.05;
            cx.draw_circle(
                Mat4::from_scale_rotation_translation(Vec3::splat(1.5), lie, at),
                ring,
            );
        }
        self.draw_bars(cx);
        self.draw_drag(cx);
        if let Some(hud) = self.hud {
            hud.draw(cx);
        }
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if let Event::Scroll(scroll) = event {
            let scale = cx.window().map_or(1.0, |window| window.scale());
            let lines = scroll.lines(scale);
            self.commands.push(Command::Zoom { lines });
        }
        // Queued now, so the next tick applies them. An event presses or lets go of one button.
        let commands = &self.commands;
        let mut button = None;
        self.actions.event_shared(cx, event, |change| match change {
            Change::Axis2(_, dir) => commands.push(Command::Pan { dir }),
            change => button = Some(change),
        });
        match button {
            Some(Change::Pressed(Act::Select)) if !cx.pointer_over_ui() => {
                self.drag = cx.input().cursor();
            }
            Some(Change::Released(Act::Select)) => {
                if let (Some(start), Some(end)) = (self.drag.take(), cx.input().cursor()) {
                    self.select(cx, start, end);
                }
            }
            Some(Change::Pressed(Act::Order)) if !cx.pointer_over_ui() => {
                let hit = cx.input().cursor().and_then(|at| cx.ray(at));
                if let Some(to) = hit.and_then(|ray| ground(&ray)) {
                    let input = cx.input();
                    let queue = input.key_down(Key::ShiftLeft) || input.key_down(Key::ShiftRight);
                    self.commands.push(Command::Order { to, queue });
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

impl Game {
    /// Draws a bar above each unit with [`Health`]: a dark back, and a front whose length is
    /// how full the unit's health is.
    fn draw_bars(&mut self, cx: &mut Context) {
        let bars = &mut self.bars;
        bars.clear();
        for (health, at) in cx.world().query::<(&Health, &Transform)>() {
            let full = (health.current / health.max).clamp(0.0, 1.0);
            bars.push((at.translation.as_vec3() + Vec3::Y * BAR[1], full));
        }
        let half = Vec3::X * (BAR[0] / 2.0);
        let back = Vec4::new(0.05, 0.05, 0.05, 1.0);
        for &(at, full) in &*bars {
            cx.draw_line(at - half, at + half, back, BAR[2] + 2.0);
            if full > 0.0 {
                let color = Vec4::new(1.0 - full, full, 0.1, 1.0);
                cx.draw_line(at - half, at - half + half * 2.0 * full, color, BAR[2]);
            }
        }
    }

    /// Draws the box a drag has swept, on the canvas, as a faint fill with a bright edge.
    fn draw_drag(&self, cx: &mut Context) {
        let (Some(start), Some(end), Some(view)) = (self.drag, cx.input().cursor(), cx.view())
        else {
            return;
        };
        if libm::hypot(end[0] - start[0], end[1] - start[1]) < CLICK_PIXELS {
            return;
        }
        // From the canvas's top left, +Y up, in units of the view's height.
        let unit = CANVAS_HEIGHT / view.size[1] as f32;
        let to_canvas = |at: [f64; 2]| {
            let from_view = |at: f64, origin: u32| (at - f64::from(origin)) as f32 * unit;
            Vec2::new(
                from_view(at[0], view.origin[0]),
                -from_view(at[1], view.origin[1]),
            )
        };
        let (a, b) = (to_canvas(start), to_canvas(end));
        let (low, high) = (a.min(b), a.max(b));
        let mut canvas = cx.canvas([Align::Start, Align::Start]);
        let mut rect = |from: Vec2, to: Vec2, color: Vec4| {
            let size = (to - from).extend(1.0);
            let at = Mat4::from_scale_rotation_translation(
                size,
                Quat::IDENTITY,
                ((from + to) / 2.0).extend(0.0),
            );
            canvas.draw_sprite(
                at,
                Sprite {
                    color,
                    ..Sprite::default()
                },
            );
        };
        rect(low, high, Vec4::new(0.3, 0.8, 1.0, 0.15));
        let edge = Vec4::new(0.5, 0.9, 1.0, 1.0);
        let w = 2.0 * unit;
        rect(Vec2::new(low.x, high.y - w), high, edge);
        rect(low, Vec2::new(high.x, low.y + w), edge);
        rect(low, Vec2::new(low.x + w, high.y), edge);
        rect(Vec2::new(high.x - w, low.y), high, edge);
    }
}

/// Where the ray meets the ground, as x and z. `None` if the ray looks up or along the ground.
fn ground(ray: &Ray) -> Option<Vec2> {
    let hit = ray.meets_plane(DVec3::ZERO, Vec3::Y)?;
    Some(Vec2::new(hit.x as f32, hit.z as f32))
}

/// How far along the ray it meets a box, if it does.
/// The box has half sides `half` and height `high`, and its base's middle is `base`.
fn hit_box(ray: (Vec3, Vec3), base: Vec3, half: f32, high: f32) -> Option<f32> {
    let (from, toward) = ray;
    let low = base + Vec3::new(-half, 0.0, -half);
    let top = base + Vec3::new(half, high, half);
    let (mut near, mut far) = (0.0_f32, f32::INFINITY);
    for axis in 0..3 {
        let inverse = 1.0 / toward[axis];
        let (a, b) = (
            (low[axis] - from[axis]) * inverse,
            (top[axis] - from[axis]) * inverse,
        );
        near = near.max(a.min(b));
        far = far.min(a.max(b));
    }
    (near <= far).then_some(near)
}

/// The nearest unit the ray goes through.
fn unit_under(world: &World, ray: Ray) -> Option<Entity> {
    let ray = (ray.origin.as_vec3(), ray.direction);
    let [half, high] = UNIT_BOX;
    let mut best: Option<(f32, Entity)> = None;
    for (entity, _, at) in world.query::<(Entity, &Unit, &Transform)>() {
        let hit = hit_box(ray, at.translation.as_vec3(), half, high);
        if let Some(hit) = hit.filter(|&hit| best.is_none_or(|(nearest, _)| hit < nearest)) {
            best = Some((hit, entity));
        }
    }
    best.map(|(_, entity)| entity)
}

/// The units whose middle the view shows.
fn units_on_screen(cx: &Context) -> Vec<Entity> {
    let Some(view) = cx.view() else {
        return Vec::new();
    };
    let [left, top] = view.origin.map(f64::from);
    let [width, height] = view.size.map(f64::from);
    let mut seen = Vec::new();
    for (entity, _, at) in cx.world().query::<(Entity, &Unit, &Transform)>() {
        let middle = at.translation + DVec3::Y * f64::from(UNIT_BOX[1] / 2.0);
        if let Some([x, y]) = cx.world_to_screen(middle)
            && (left..left + width).contains(&x)
            && (top..top + height).contains(&y)
        {
            seen.push(entity);
        }
    }
    seen
}

/// Whether `point` is within `slack` of the convex quad `corners`, in either winding.
fn in_quad(corners: &[Vec2; 4], point: Vec2, slack: f32) -> bool {
    let mut area = 0.0;
    for i in 0..4 {
        let (a, b) = (corners[i], corners[(i + 1) % 4]);
        area += a.perp_dot(b);
    }
    let side = area.signum();
    (0..4).all(|i| {
        let (a, b) = (corners[i], corners[(i + 1) % 4]);
        let edge = b - a;
        side * edge.perp_dot(point - a) >= -slack * edge.length()
    })
}

/// The ground position of a transform, as x and z.
fn on_ground(at: &Transform) -> Vec2 {
    Vec2::new(at.translation.x as f32, at.translation.z as f32)
}

/// Where something `height` above the ground point `at`, given as x and z, is.
fn above(at: Vec2, height: f32) -> DVec3 {
    Vec3::new(at.x, height, at.y).as_dvec3()
}

/// Plays `of` the game's sounds from `place`, once they're loaded.
fn play(world: &mut World, sounds: Option<Sounds>, of: fn(&Sounds) -> Sound, place: Place) {
    if let Some(sounds) = &sounds {
        world.play_sound(of(sounds), place);
    }
}

/// Applies one command to the world.
fn apply(world: &mut World, command: Command, sounds: Option<Sounds>) {
    match command {
        Command::Pan { dir } => {
            for rig in world.query_mut::<&mut RtsCamera>() {
                rig.pan = dir;
            }
        }
        Command::Zoom { lines } => {
            for rig in world.query_mut::<&mut RtsCamera>() {
                rig.distance = (rig.distance - lines * ZOOM_STEP).clamp(ZOOM[0], ZOOM[1]);
            }
        }
        Command::Select { unit } => {
            for (entity, unit_of) in world.query_mut::<(Entity, &mut Unit)>() {
                unit_of.selected = Some(entity) == unit;
            }
        }
        Command::SelectMany { units } => {
            for (entity, unit) in world.query_mut::<(Entity, &mut Unit)>() {
                unit.selected = units.contains(&entity);
            }
        }
        Command::SelectBox { corners } => {
            for (unit, at) in world.query_mut::<(&mut Unit, &Transform)>() {
                unit.selected = in_quad(&corners, on_ground(at), unit.radius);
            }
        }
        Command::Order { to, queue } => {
            let chosen = world.query::<&Unit>().filter(|unit| unit.selected).count();
            if chosen == 0 {
                return;
            }
            let columns = (chosen as f32).sqrt().ceil() as usize;
            let rows = chosen.div_ceil(columns);
            let middle = Vec2::new(columns as f32 - 1.0, rows as f32 - 1.0) / 2.0;
            // A unit that's walking keeps its route's places, then this one. The others start.
            let mut later = Vec::new();
            let mut started = Vec::new();
            for (nth, (entity, unit)) in world
                .query_mut::<(Entity, &mut Unit)>()
                .filter(|(_, unit)| unit.selected)
                .enumerate()
            {
                let cell = Vec2::new((nth % columns) as f32, (nth / columns) as f32);
                let slot = to + (cell - middle) * FORMATION;
                let slot = slot.clamp(Vec2::splat(-BOUND), Vec2::splat(BOUND));
                if queue && unit.moving {
                    later.push((entity, slot));
                } else {
                    unit.target = slot;
                    unit.moving = true;
                    unit.stalled = 0;
                    started.push(entity);
                }
            }
            let mut taken = if started.is_empty() {
                Taken::Refused
            } else {
                Taken::Now
            };
            for entity in started {
                if let Some(route) = world.get_mut::<Route>(entity) {
                    route.points.clear();
                }
            }
            for (entity, slot) in later {
                if let Some(route) = world.get_mut::<Route>(entity) {
                    if route.points.len() >= ROUTE_MAX {
                        continue;
                    }
                    route.points.push(slot);
                } else {
                    let points = vec![slot];
                    world.insert(entity, Route { points }).expect("alive");
                }
                if taken == Taken::Refused {
                    taken = Taken::Later;
                }
            }
            let to = to.clamp(Vec2::splat(-BOUND), Vec2::splat(BOUND));
            show_order(world, to, taken, sounds);
        }
    }
}

/// Pans and zooms the camera's transform to its rig, looking at its focus.
fn steer_camera(world: &mut World) {
    let dt = Tick::SECONDS;
    for (rig, at) in world.query_mut::<(&mut RtsCamera, &mut Transform)>() {
        let pan = Vec2::new(rig.pan.x, -rig.pan.y) * PAN_SPEED * dt * rig.distance / 24.0;
        rig.focus = (rig.focus + pan).clamp(Vec2::splat(-BOUND), Vec2::splat(BOUND));
        let back = Vec3::new(0.0, libm::sinf(rig.pitch), libm::cosf(rig.pitch)) * rig.distance;
        let focus = DVec3::new(f64::from(rig.focus.x), 0.0, f64::from(rig.focus.y));
        at.translation = focus + back.as_dvec3();
        *at = at.looking_at(focus, Vec3::Y);
    }
}

/// Whether a unit stops short of its target after little progress for `stalled` ticks.
///
/// The target is `left` away. The unit stops soon if it's within `radius` of the target, or else
/// after a while. Its slot may be taken, or inside an obstacle.
fn gave_up(stalled: u32, left: f32, radius: f32) -> bool {
    stalled >= if left <= radius { NEAR_STALL } else { STALL }
}

/// Walks the moving units toward their targets, and keeps them apart and out of obstacles.
fn walk_units(world: &mut World, scratch: &mut Scratch) {
    let step = Tick::SECONDS;
    scratch.obstacles.clear();
    for (obstacle, at) in world.query::<(&Obstacle, &Transform)>() {
        scratch.obstacles.push((on_ground(at), obstacle.radius));
    }
    scratch.units.clear();
    for (entity, _, at) in world.query::<(Entity, &Unit, &Transform)>() {
        scratch.units.push((entity, on_ground(at)));
    }
    // The other units' positions are as the tick began.
    for (entity, unit, at) in world.query_mut::<(Entity, &mut Unit, &mut Transform)>() {
        let start = on_ground(at);
        let mut here = start;
        if unit.moving {
            let left = unit.target - here;
            let by = unit.speed * step;
            if left.length() <= by {
                here = unit.target;
                unit.moving = false;
            } else {
                here += left.normalize() * by;
            }
        }
        let room = unit.radius * 2.1;
        for &(other, there) in &scratch.units {
            let away = here - there;
            let near = away.length();
            if other != entity && near < room {
                let direction = if near > 1e-4 { away / near } else { Vec2::X };
                here += direction * (room - near) * 0.5;
            }
        }
        for &(there, radius) in &scratch.obstacles {
            let away = here - there;
            let near = away.length();
            let room = radius + unit.radius;
            if near < room {
                let direction = if near > 1e-4 { away / near } else { Vec2::X };
                here = there + direction * room;
            }
        }
        here = here.clamp(Vec2::splat(-BOUND), Vec2::splat(BOUND));
        if unit.moving {
            let gained = (unit.target - start).length() - (unit.target - here).length();
            unit.stalled = if gained < step * unit.speed * 0.25 {
                unit.stalled + 1
            } else {
                0
            };
            if gave_up(unit.stalled, (unit.target - here).length(), unit.radius) {
                unit.moving = false;
            }
        }
        at.translation.x = f64::from(here.x);
        at.translation.z = f64::from(here.y);
    }
}

/// Sends each unit that has stopped to the first place of its route.
fn advance_routes(world: &mut World) {
    for (unit, route) in world.query_mut::<(&mut Unit, &mut Route)>() {
        if !unit.moving && !route.points.is_empty() {
            unit.target = route.points.remove(0);
            unit.moving = true;
            unit.stalled = 0;
        }
    }
}

/// Has each selected unit hit the nearest enemy in its range once its cooldown ends, and shows it.
/// Then removes what has no health left.
fn fight(world: &mut World, scratch: &mut Scratch, sounds: Option<Sounds>) {
    scratch.foes.clear();
    for (entity, _, at) in world.query::<(Entity, &Enemy, &Transform)>() {
        scratch.foes.push((entity, on_ground(at)));
    }
    scratch.hits.clear();
    for (entity, unit, attack, at) in world.query_mut::<(Entity, &Unit, &mut Attack, &Transform)>()
    {
        attack.wait = attack.wait.saturating_sub(1);
        if !unit.selected || attack.wait > 0 {
            continue;
        }
        let from = on_ground(at);
        let nearest = (scratch.foes.iter())
            .map(|&(foe, to)| (foe, to, (to - from).length()))
            .filter(|&(.., away)| away <= attack.range)
            .min_by(|a, b| a.2.total_cmp(&b.2));
        if let Some((foe, to, _)) = nearest {
            attack.wait = attack.cooldown;
            scratch.hits.push(Hit {
                unit: entity,
                foe,
                from,
                to,
                damage: attack.damage,
            });
        }
    }
    for hit in &scratch.hits {
        if let Some(health) = world.get_mut::<Health>(hit.foe) {
            health.current -= hit.damage;
        }
        show_attack(world, hit, sounds);
    }
    scratch.dead.clear();
    for (entity, health) in world.query::<(Entity, &Health)>() {
        if health.current <= 0.0 {
            scratch.dead.push(entity);
        }
    }
    for &entity in &scratch.dead {
        if let Some(at) = world.get::<Transform>(entity) {
            let at = on_ground(at);
            show_end(world, at, sounds);
        }
        // Fails only for an entity that's gone. A parent's removal may have taken it.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a parent removal may have taken the entity already"
        )]
        let _ = world.despawn(entity);
    }
}

/// Removes each streak and ring whose time is up.
fn let_pass(world: &mut World) {
    let (passing, later) = world.query_deferred::<(Entity, &mut Passing)>();
    for (entity, passing) in passing {
        passing.left -= Tick::SECONDS;
        if passing.left <= 0.0 {
            later.despawn(entity);
        }
    }
    world.apply_deferred();
}

/// Starts easing `field` of `entity`'s `component`, which it has.
fn ease(world: &mut World, entity: Entity, curve: Curve, ease: Ease, tween: Tween) {
    let tween = Tween {
        curve,
        ease,
        ..tween
    };
    world.tween(entity, tween).expect("it has the field");
}

/// Closes a ring in on `at`, the place of an order, as x and z, and sounds the answer to it.
fn show_order(world: &mut World, at: Vec2, taken: Taken, sounds: Option<Sounds>) {
    let color = match taken {
        Taken::Now => Vec4::new(0.25, 1.0, 0.3, 1.0),
        Taken::Later => Vec4::new(0.2, 0.65, 1.0, 1.0),
        Taken::Refused => Vec4::new(1.0, 0.12, 0.08, 1.0),
    };
    let ring = Circle {
        color,
        thickness: 0.2,
        ..Circle::default()
    };
    // Over the selected units' rings.
    let at = Transform::from_translation(above(at, 0.07))
        .with_rotation(Quat::from_rotation_x(-FRAC_PI_2))
        .with_scale(Vec3::splat(RING[0]));
    let left = RING_SHOWS;
    let ring = world.spawn((at, ring, Passing { left }));
    let [wide, narrow] = RING.map(Vec3::splat);
    let close = Tween::new("Transform", "scale", wide, narrow, left);
    ease(world, ring, Curve::Cubic, Ease::Out, close);
    let fade = Tween::new("Circle", "color.w", 1.0, 0.0, left);
    ease(world, ring, Curve::Cubic, Ease::In, fade);
    let Some(sounds) = sounds else {
        return;
    };
    // A place added to a route answers a major third higher.
    let (sound, pitch) = match taken {
        Taken::Now => (sounds.order, 1.0),
        Taken::Later => (sounds.order, 1.26),
        Taken::Refused => (sounds.refused, 1.0),
    };
    let options = SoundOptions {
        pitch,
        ..SoundOptions::default()
    };
    world.play_sound_with(sound, Place::Nowhere, options);
}

/// Shows an attack: a flash at the unit, a streak of light from its side to the enemy's, and there
/// sparks and the enemy's own flash.
fn show_attack(world: &mut World, hit: &Hit, sounds: Option<Sounds>) {
    let away = hit.to - hit.from;
    let way = away.normalize_or(Vec2::X);
    // Between the two's sides. A unit may stand in an enemy, whose streak is still seen.
    let side = UNIT_BOX[0];
    let length = (away.length() - 2.0 * side).max(side);
    let start = hit.from + way * side;
    let end = start + way * length;

    let streak = Circle {
        color: Vec4::new(2.5, 9.0, 14.0, 1.0),
        fade: 0.8,
        ..Circle::default()
    };
    // Flat, facing up, since the camera looks down.
    let turn = Quat::from_rotation_y(libm::atan2f(-way.y, way.x));
    let at = Transform::from_translation(above((start + end) / 2.0, SHOT_HEIGHT))
        .with_rotation(turn * Quat::from_rotation_x(-FRAC_PI_2))
        .with_scale(Vec3::new(length, SHOT_WIDTH, 1.0));
    let left = SHOT;
    let streak = world.spawn((at, streak, Passing { left }));
    let thin = Tween::new("Transform", "scale.y", SHOT_WIDTH, SHOT_WIDTH / 4.0, left);
    ease(world, streak, Curve::Linear, Ease::Out, thin);
    let fade = Tween::new("Circle", "color.w", 1.0, 0.0, left);
    ease(world, streak, Curve::Quad, Ease::In, fade);

    let muzzle = ParticleEmitter {
        color: [
            Vec4::new(2.5, 9.0, 14.0, 1.0),
            Vec4::new(0.5, 2.0, 4.0, 0.0),
        ],
        ..glow(0.9)
    };
    burst(world, above(start, SHOT_HEIGHT), Quat::IDENTITY, muzzle);
    // Back along the shot and up, clear of the enemy.
    let out = Vec3::new(-way.x, 1.0, -way.y).normalize();
    let out = Quat::from_rotation_arc(Vec3::Y, out);
    burst(world, above(end, SHOT_HEIGHT), out, sparks());

    // An enemy's own color is its shape's, a child of it. This multiplies it.
    let bright = Vec4::new(9.0, 9.0, 9.0, 1.0);
    world.insert(hit.foe, Tint(bright)).expect("alive");
    let calm = Tween::new("Tint", "0", bright, Vec4::ONE, FLASH);
    ease(world, hit.foe, Curve::Quad, Ease::Out, calm);

    play(world, sounds, |sounds| sounds.attack, Place::On(hit.unit));
    let landed = Place::At(above(end, SHOT_HEIGHT));
    play(world, sounds, |sounds| sounds.hit, landed);
}

/// Shows the end of what stood at `at`, as x and z: a flash, sparks, debris and smoke.
fn show_end(world: &mut World, at: Vec2, sounds: Option<Sounds>) {
    let middle = above(at, UNIT_BOX[1] / 2.0);
    let flash = ParticleEmitter {
        lifetime: [0.18, 0.18],
        ..glow(3.4)
    };
    let sparks = ParticleEmitter {
        burst_size: 40,
        lifetime: [0.25, 0.7],
        speed: [3.0, 9.0],
        ..sparks()
    };
    let debris = ParticleEmitter {
        burst_size: 18,
        lifetime: [0.4, 0.8],
        speed: [2.5, 6.5],
        size: [0.3, 0.12],
        stretch: 0.0,
        color: [
            Vec4::new(0.35, 0.04, 0.03, 1.0),
            Vec4::new(0.05, 0.03, 0.03, 1.0),
        ],
        blend: ParticleBlend::Alpha,
        lit: true,
        ..sparks
    };
    let smoke = ParticleEmitter {
        rate: 0.0,
        burst_size: 12,
        burst_count: 1,
        lifetime: [0.6, 1.3],
        speed: [0.4, 1.6],
        shape: EmitterShape::Sphere { radius: 0.4 },
        acceleration: Vec3::new(0.0, 1.5, 0.0),
        drag: 1.5,
        size: [0.7, 1.7],
        color: [
            Vec4::new(0.12, 0.11, 0.1, 0.7),
            Vec4::new(0.2, 0.19, 0.18, 0.0),
        ],
        softness: 0.3,
        lit: true,
        ..ParticleEmitter::default()
    };
    for emitter in [smoke, debris, sparks, flash] {
        burst(world, middle, Quat::IDENTITY, emitter);
    }
    play(world, sounds, |sounds| sounds.down, Place::At(middle));
}

/// Puts a one-shot emitter in the world, which goes once its particles are done.
fn burst(world: &mut World, at: DVec3, turn: Quat, emitter: ParticleEmitter) {
    let at = Transform::from_translation(at).with_rotation(turn);
    world.spawn((at, emitter, DespawnWhenDone::default()));
}

/// One soft, still glow, `size` units across, which shrinks as it goes.
fn glow(size: f32) -> ParticleEmitter {
    ParticleEmitter {
        rate: 0.0,
        burst_size: 1,
        burst_count: 1,
        lifetime: [0.08, 0.08],
        speed: [0.0, 0.0],
        shape: EmitterShape::Point,
        size: [size, size * 0.4],
        color: [Vec4::new(5.0, 2.4, 0.7, 1.0), Vec4::new(2.0, 0.5, 0.1, 0.0)],
        // So the ground doesn't cut a large one off.
        softness: size * 0.3,
        blend: ParticleBlend::Additive,
        ..ParticleEmitter::default()
    }
}

/// A burst of sparks along +Y.
fn sparks() -> ParticleEmitter {
    ParticleEmitter {
        rate: 0.0,
        burst_size: 16,
        burst_count: 1,
        lifetime: [0.15, 0.4],
        speed: [2.5, 6.0],
        shape: EmitterShape::Cone {
            angle: 0.9,
            radius: 0.05,
        },
        acceleration: Vec3::new(0.0, -9.81, 0.0),
        drag: 0.5,
        size: [0.2, 0.06],
        stretch: 0.05,
        color: [
            Vec4::new(8.0, 4.0, 1.0, 1.0),
            Vec4::new(2.5, 0.5, 0.05, 0.0),
        ],
        blend: ParticleBlend::Additive,
        ..ParticleEmitter::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> World {
        let mut world = World::default();
        world.register::<RtsCamera>().expect("registers");
        world.register::<Unit>().expect("registers");
        world.register::<Health>().expect("registers");
        world.register::<Attack>().expect("registers");
        world.register::<Route>().expect("registers");
        world.register::<Enemy>().expect("registers");
        world.register::<Obstacle>().expect("registers");
        world.register::<Passing>().expect("registers");
        world
    }

    fn unit(world: &mut World, at: Vec2) -> Entity {
        let unit = Unit {
            speed: 6.0,
            radius: 0.5,
            selected: false,
            moving: false,
            target: at,
            stalled: 0,
        };
        let at = Transform::from_xyz(f64::from(at.x), 0.0, f64::from(at.y));
        world.spawn((unit, at))
    }

    /// Runs `play`'s ticks `count` times from tick 0, each taking what the layer queued since the
    /// last, as a run's ticks do.
    fn run(play: &mut Play, world: &mut World, count: u64) {
        for number in 0..count {
            tick(play, world, Tick { number });
        }
    }

    fn tick(play: &mut Play, world: &mut World, tick: Tick) {
        play.commands.receive();
        play.tick(world, tick);
    }

    /// The start scene saves to its own bytes, so a `gg scene save` changes only what was edited.
    #[test]
    fn the_scene_saves_as_it_is() {
        Context::assert_start_scene_saves(env!("CARGO_MANIFEST_DIR"), &mut Game::new());
    }

    #[test]
    fn rays_meet_the_ground_and_boxes() {
        let down = Vec3::new(0.0, -1.0, 1.0);
        let hit = ground(&Ray::new(DVec3::new(1.0, 10.0, -10.0), down)).expect("looks down");
        assert!((hit - Vec2::new(1.0, 0.0)).length() < 1e-4, "{hit}");
        assert_eq!(ground(&Ray::new(DVec3::Y, Vec3::Z)), None);
        let ray = (Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y);
        assert!(hit_box(ray, Vec3::ZERO, 0.4, 1.0).is_some());
        assert!(hit_box(ray, Vec3::new(2.0, 0.0, 0.0), 0.4, 1.0).is_none());
    }

    #[test]
    fn quads_hold_what_is_inside_either_way_round() {
        let square = [Vec2::ZERO, Vec2::X * 4.0, Vec2::splat(4.0), Vec2::Y * 4.0];
        let reversed = [square[3], square[2], square[1], square[0]];
        for quad in [square, reversed] {
            assert!(in_quad(&quad, Vec2::splat(2.0), 0.0));
            assert!(!in_quad(&quad, Vec2::new(5.0, 2.0), 0.0));
            assert!(in_quad(&quad, Vec2::new(4.3, 2.0), 0.5));
        }
    }

    #[test]
    fn selected_units_walk_to_the_order_apart_and_stop() {
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let units: Vec<_> = (0..4)
            .map(|i| unit(&mut world, Vec2::new(i as f32 * 2.0, 5.0)))
            .collect();
        let bystander = unit(&mut world, Vec2::new(-10.0, 5.0));
        game.commands.push(Command::SelectBox {
            corners: [
                Vec2::new(-1.0, 4.0),
                Vec2::new(8.0, 4.0),
                Vec2::new(8.0, 6.0),
                Vec2::new(-1.0, 6.0),
            ],
        });
        game.commands.push(Command::Order {
            to: Vec2::new(0.0, -10.0),
            queue: false,
        });
        run(&mut play, &mut world, 640);
        let still = world.get::<Unit>(bystander).expect("alive");
        assert!(!still.selected && !still.moving);
        let spots: Vec<Vec2> = units
            .iter()
            .map(|&unit| on_ground(world.get::<Transform>(unit).expect("alive")))
            .collect();
        for (nth, spot) in spots.iter().enumerate() {
            assert!(!world.get::<Unit>(units[nth]).expect("alive").moving);
            assert!((*spot - Vec2::new(0.0, -10.0)).length() < 2.0, "{spot}");
            for other in &spots[nth + 1..] {
                assert!((*spot - *other).length() > 1.0, "{spot} {other}");
            }
        }
    }

    #[test]
    fn the_camera_pans_and_zooms_within_limits() {
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let rig = RtsCamera {
            focus: Vec2::ZERO,
            distance: 24.0,
            pitch: 0.95,
            pan: Vec2::ZERO,
        };
        let camera = world.spawn((rig, Transform::IDENTITY));
        game.commands.push(Command::Pan { dir: Vec2::Y });
        game.commands.push(Command::Zoom { lines: 100.0 });
        run(&mut play, &mut world, 64);
        let rig = *world.get::<RtsCamera>(camera).expect("alive");
        assert!(rig.focus.y < -1.0 && rig.focus.x == 0.0, "{}", rig.focus);
        assert_eq!(rig.distance, ZOOM[0]);
        // It looks at its focus.
        let at = *world.get::<Transform>(camera).expect("alive");
        let seen = ground(&Ray::new(at.translation, at.forward())).expect("looks down");
        assert!((seen - rig.focus).length() < 1e-3, "{seen}");
    }

    #[test]
    fn units_stop_short_of_targets_they_cannot_reach() {
        assert!(!gave_up(3, 5.0, 0.5) && gave_up(STALL, 5.0, 0.5));
        assert!(gave_up(NEAR_STALL, 0.4, 0.5) && !gave_up(NEAR_STALL, 5.0, 0.5));
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let inside = world.spawn((
            Obstacle { radius: 2.0 },
            Transform::from_xyz(0.0, 0.0, -10.0),
        ));
        let walker = unit(&mut world, Vec2::new(0.0, 0.0));
        let edge = unit(&mut world, Vec2::new(20.0, 0.0));
        for unit in [walker, edge] {
            world.get_mut::<Unit>(unit).expect("alive").selected = true;
        }
        game.commands.push(Command::Order {
            to: Vec2::new(0.0, -10.0),
            queue: false,
        });
        run(&mut play, &mut world, 640);
        let radius = world.get::<Obstacle>(inside).expect("the rock").radius;
        for entity in [walker, edge] {
            let unit = world.get::<Unit>(entity).expect("alive");
            assert!(!unit.moving);
            let at = on_ground(world.get::<Transform>(entity).expect("placed"));
            let distance = at.distance(Vec2::new(0.0, -10.0));
            assert!((distance - (radius + unit.radius)).abs() < 0.01, "{at}");
        }
        // The next order is past the ground's edge.
        game.commands.push(Command::Order {
            to: Vec2::new(40.0, 0.0),
            queue: false,
        });
        run(&mut play, &mut world, 640);
        let at = on_ground(world.get::<Transform>(edge).expect("alive"));
        let unit = world.get::<Unit>(edge).expect("alive");
        assert_eq!(unit.target.x, BOUND);
        assert!(at.x > 20.0 && at.x <= BOUND, "{at}");
        assert!(!unit.moving);
    }

    #[test]
    fn queued_orders_are_walked_in_order() {
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let walker = unit(&mut world, Vec2::ZERO);
        world.insert(walker, Route::default()).expect("alive");
        world.get_mut::<Unit>(walker).expect("alive").selected = true;
        let places = [
            Vec2::new(5.0, 0.0),
            Vec2::new(5.0, 5.0),
            Vec2::new(0.0, 5.0),
        ];
        for (nth, to) in places.into_iter().enumerate() {
            game.commands.push(Command::Order { to, queue: nth > 0 });
        }
        tick(&mut play, &mut world, Tick { number: 0 });
        assert_eq!(world.get::<Route>(walker).expect("alive").points.len(), 2);
        let mut targets = vec![world.get::<Unit>(walker).expect("alive").target];
        for number in 1..640 {
            tick(&mut play, &mut world, Tick { number });
            let target = world.get::<Unit>(walker).expect("alive").target;
            if targets.last() != Some(&target) {
                targets.push(target);
            }
        }
        assert_eq!(targets, places);
        let end = on_ground(world.get::<Transform>(walker).expect("alive"));
        assert!(end.distance(places[2]) < 0.1, "{end}");
    }

    #[test]
    fn selected_units_hit_the_nearest_enemy_and_the_dead_are_removed() {
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let hero = unit(&mut world, Vec2::ZERO);
        let bystander = unit(&mut world, Vec2::new(0.0, 1.5));
        let attack = Attack {
            range: 5.0,
            damage: 30.0,
            cooldown: 4,
            wait: 0,
        };
        let health = Health {
            current: 50.0,
            max: 50.0,
        };
        for unit in [hero, bystander] {
            world.insert(unit, attack).expect("alive");
            world.insert(unit, health).expect("alive");
        }
        let enemy = |world: &mut World, z: f64| {
            world.spawn((Enemy, health, Transform::from_xyz(0.0, 0.0, z)))
        };
        // Both are in range. Spawn the nearer one second so the first match is wrong.
        let next = enemy(&mut world, -4.5);
        let near = enemy(&mut world, -3.0);
        let far = enemy(&mut world, -9.0);
        world.get_mut::<Unit>(hero).expect("alive").selected = true;
        run(&mut play, &mut world, 1);
        assert_eq!(world.get::<Health>(near).expect("alive").current, 20.0);
        assert_eq!(world.get::<Health>(next).expect("alive").current, 50.0);
        assert_eq!(world.get::<Attack>(bystander).expect("alive").wait, 0);
        let cooldown = u64::from(attack.cooldown);
        run(&mut play, &mut world, cooldown);
        assert!(!world.contains(near), "30 damage twice takes 50 health");
        assert_eq!(world.get::<Health>(next).expect("alive").current, 50.0);
        run(&mut play, &mut world, 2 * cooldown);
        assert!(!world.contains(next), "the second target is now nearest");
        run(&mut play, &mut world, cooldown);
        assert_eq!(world.get::<Health>(far).expect("alive").current, 50.0);
        assert_eq!(world.get::<Health>(bystander), Some(&health));
    }

    /// The rings and streaks in the world, each with its place.
    fn passing(world: &World) -> Vec<(Circle, Transform)> {
        (world.query::<(&Passing, &Circle, &Transform)>())
            .map(|(_, circle, at)| (*circle, *at))
            .collect()
    }

    fn emitters(world: &World) -> usize {
        world.query::<&ParticleEmitter>().count()
    }

    #[test]
    fn every_attack_shows_and_so_does_the_end_of_what_it_kills() {
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let hero = unit(&mut world, Vec2::new(1.0, 2.0));
        let attack = Attack {
            range: 6.0,
            damage: 30.0,
            cooldown: 64,
            wait: 0,
        };
        world.insert(hero, attack).expect("alive");
        let health = Health {
            current: 50.0,
            max: 50.0,
        };
        let foe = world.spawn((Enemy, health, Transform::from_xyz(4.0, 0.0, -2.0)));
        run(&mut play, &mut world, 1);
        assert_eq!((passing(&world).len(), emitters(&world)), (0, 0));

        world.get_mut::<Unit>(hero).expect("alive").selected = true;
        run(&mut play, &mut world, 1);
        // The unit and the enemy are 5 apart, and the streak joins their sides.
        let shown = passing(&world);
        let [(_, streak)] = shown[..] else {
            panic!("one streak, not {}", shown.len());
        };
        let half = (streak.rotation * Vec3::X * streak.scale.x / 2.0).as_dvec3();
        let ends = [streak.translation - half, streak.translation + half];
        let way = Vec2::new(0.6, -0.8) * UNIT_BOX[0];
        let sides = [Vec2::new(1.0, 2.0) + way, Vec2::new(4.0, -2.0) - way];
        for (end, side) in ends.into_iter().zip(sides) {
            assert!((end - above(side, SHOT_HEIGHT)).length() < 1e-4, "{end}");
        }
        assert!((streak.rotation * Vec3::Z - Vec3::Y).length() < 1e-4);
        assert!(world.get::<Tint>(foe).expect("it flashes").0.x > 1.0);
        assert_eq!(emitters(&world), 2, "a muzzle's flash and sparks");

        // All of it is over before the next attack.
        run(&mut play, &mut world, 63);
        assert_eq!((passing(&world).len(), emitters(&world)), (0, 0));
        assert_eq!(world.get::<Tint>(foe), Some(&Tint(Vec4::ONE)));

        run(&mut play, &mut world, 1);
        assert!(!world.contains(foe));
        assert_eq!(emitters(&world), 2 + 4, "the attack's and the end's");
        run(&mut play, &mut world, 128);
        assert_eq!((passing(&world).len(), emitters(&world)), (0, 0));
    }

    #[test]
    fn every_order_shows_where_and_how_it_was_taken() {
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let walker = unit(&mut world, Vec2::new(-20.0, 0.0));
        let order = |to: Vec2, queue| game.commands.push(Command::Order { to, queue });
        let place = Vec2::new(20.0, 5.0);
        order(place, false);
        run(&mut play, &mut world, 1);
        assert_eq!(passing(&world).len(), 0, "nothing is selected to take it");

        world.get_mut::<Unit>(walker).expect("alive").selected = true;
        let mut colors = Vec::new();
        // One that it sets off on, as many as its route takes, and one more.
        for nth in 0..ROUTE_MAX + 2 {
            order(place, nth > 0);
            run(&mut play, &mut world, 1);
            let (ring, at) = *passing(&world).last().expect("a ring");
            assert_eq!(on_ground(&at), place);
            assert_eq!(at.scale, Vec3::splat(RING[0]), "it starts wide");
            if colors.last() != Some(&ring.color) {
                colors.push(ring.color);
            }
            run(&mut play, &mut world, 40);
            assert_eq!(passing(&world).len(), 0, "it goes");
        }
        assert_eq!(colors.len(), 3, "sent, queued and refused differ");
        let route = world.get::<Route>(walker).expect("queued");
        assert_eq!(route.points, [place; ROUTE_MAX]);
        order(Vec2::new(90.0, 0.0), false);
        run(&mut play, &mut world, 1);
        let (_, at) = *passing(&world).last().expect("a ring");
        assert_eq!(on_ground(&at), Vec2::new(BOUND, 0.0), "where they go");
    }

    #[test]
    fn select_many_selects_exactly_those() {
        let mut world = world();
        let game = Game::new();
        let mut play = game.play();
        let a = unit(&mut world, Vec2::ZERO);
        let b = unit(&mut world, Vec2::X * 3.0);
        game.commands.push(Command::SelectMany { units: vec![b] });
        run(&mut play, &mut world, 1);
        assert!(!world.get::<Unit>(a).expect("alive").selected);
        assert!(world.get::<Unit>(b).expect("alive").selected);
    }
}
