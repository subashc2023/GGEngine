//! The engine's development app.
//!
//! A swarm of up to 100,000 sprites drifts on the job system's threads. It measures how fast the
//! engine simulates and draws. Over the swarm, a grid loads from its scene file. Development builds
//! apply the scene file as it's saved.

use std::f32::consts::TAU;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

use gg_engine::egui::{self, ViewportCommand, ViewportId};
use gg_engine::math::{self, EulerRot};
use gg_engine::prelude::*;
use gg_engine::{DevUi, OrthographicCameraController, Viewpoint};
use tracing::info;

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The sandbox app, which `main` runs and its recordings replay.
fn app() -> App {
    let app = App::new("Sandbox").root(env!("CARGO_MANIFEST_DIR"));
    let app = app.custom_title_bar();
    app.layer(Sandbox::new()).dev_panels()
}

/// The swarm's depth, behind the grid's 0.2 in its scene. The camera sees from 1 behind it to 1 in
/// front.
const SWARM_Z: f32 = 0.1;

const SWARM_MAX: u32 = 100_000;

/// A tenth of the swarm in debug builds, because their unoptimized code would draw it all slowly.
const SWARM_START: u32 = if cfg!(debug_assertions) {
    SWARM_MAX / 10
} else {
    SWARM_MAX
};

/// The swarm's field, centered on the origin. It's a little larger than the first view, so sprites
/// wrap out of sight.
const FIELD: Vec2 = Vec2::new(8.0, 4.5);

/// An unturned camera over `center`, seeing `height` units top to bottom.
fn overlooking(center: Vec2, height: f32) -> Viewpoint {
    Viewpoint {
        position: center.extend(0.0).as_dvec3(),
        projection: Projection::Orthographic {
            height,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    }
}

/// The swarm's sprites: a 4 by 4 sheet's cells, row by row.
struct SwarmShapes {
    shapes: [Sprite; 16],
}

/// One of the swarm's sprites. Its motion is picked once from its index.
#[derive(Clone, Copy, Component)]
struct Drifter {
    /// Its place in the swarm, from 0. The swarm shrinks from its last drifter.
    index: u32,
    /// Where it starts, from the field's bottom left.
    start: Vec2,
    /// In units a second.
    velocity: Vec2,
    /// Its turn at the start.
    #[reflect(degrees)]
    turn: f32,
    /// Its turn per second.
    #[reflect(degrees)]
    spin: f32,
    /// Its width, in units.
    size: f32,
}

impl Drifter {
    /// The drifter at `index`, and which of the sheet's shapes it shows, counted row by row.
    fn new(index: u32) -> (Self, usize) {
        let pick = |salt| pick(index, salt);
        let direction = Vec2::from_angle(pick(0) * TAU);
        let drifter = Self {
            index,
            start: Vec2::new(pick(2), pick(3)) * FIELD,
            velocity: direction * (0.05 + 0.25 * pick(4)),
            turn: pick(5) * TAU,
            spin: (pick(6) - 0.5) * 4.0,
            size: 0.05 + 0.07 * pick(7),
        };
        (drifter, (pick(1) * 16.0) as usize % 16)
    }

    /// Where it is `t` seconds after the swarm starts.
    /// Place and turn wrap in `f64` before they're narrowed, so the swarm moves just as smoothly no
    /// matter how long it has run.
    fn transform(&self, t: f64) -> Transform {
        let wrap = |start: f32, speed: f32, every: f32| {
            (f64::from(start) + f64::from(speed) * t).rem_euclid(f64::from(every)) as f32
        };
        let at = Vec2::new(
            wrap(self.start.x, self.velocity.x, FIELD.x),
            wrap(self.start.y, self.velocity.y, FIELD.y),
        ) - FIELD / 2.0;
        Transform {
            translation: at.extend(SWARM_Z).as_dvec3(),
            rotation: Quat::from_rotation_z(wrap(self.turn, self.spin, TAU)),
            scale: Vec3::splat(self.size),
        }
    }
}

/// One of the grid's squares. Its sprite takes the color.
#[derive(Clone, Copy, Component)]
struct GridCell {
    /// The grid's first color or its second, alternating like a checkerboard's.
    #[reflect(max = 1)]
    color: u32,
}

fn register(world: &mut World) -> Result<(), Error> {
    world.register_all::<(Drifter, GridCell)>()
}

/// The sandbox's scene `name`: `grid.ron` is the grid, 10 by 10 squares 2 units across.
fn scene(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scenes")
        .join(name)
}

/// The grid's squares.
fn grid(world: &World) -> Vec<Entity> {
    let cells = world.query::<(Entity, &GridCell)>();
    cells.map(|(cell, _)| cell).collect()
}

/// Saves the grid to `scenes/grid.ron` through [`gg_engine::ecs::write_scene`], so a save cut
/// short leaves the last grid whole.
fn save_grid(world: &World) -> Result<(), Error> {
    let text = world.save_scene(&grid(world))?;
    gg_engine::ecs::write_scene(&scene("grid.ron"), &text)
}

/// The text of `scenes/grid.ron`, or `None` after logging why it can't be read.
fn read_grid() -> Option<String> {
    let path = scene("grid.ron");
    match gg_engine::ecs::read_scene(&path) {
        Ok(text) => Some(text),
        Err(error) => {
            gg_engine::log_error!(error, path = %path.display(), "{error:#}");
            None
        }
    }
}

/// Replaces the grid with `text`, read from `scenes/grid.ron`, colored in `colors`. A refused grid
/// is logged, and the old one stays.
fn reload_grid(world: &mut World, text: &str, colors: [[f32; 3]; 2]) {
    match replace_grid(world, text) {
        Ok(()) => color_grid(world, colors),
        Err(refused) => {
            let path = scene("grid.ron");
            let path = path.display();
            gg_engine::log_error!(refused, %path, "{path}:{refused:#}; the grid stays as it was");
        }
    }
}

/// Replaces the grid with the scene `text`.
/// If `text` is refused, the old grid loads back. It keeps its IDs, so the Inspector's pick holds.
fn replace_grid(world: &mut World, text: &str) -> Result<(), Error> {
    let cells = grid(world);
    let kept = world
        .save_scene(&cells)
        .expect("the grid saves, since its squares refer to nothing outside it");
    for cell in cells {
        // A square that's another square's descendant was despawned with it.
        if world.contains(cell) {
            world.despawn(cell).expect("the square is alive");
        }
    }
    let loaded = world.load_scene(text);
    if loaded.is_err() {
        world
            .load_scene(&kept)
            .expect("the grid saved a moment ago loads again");
    }
    loaded.map(drop)
}

/// Moves each drifter to where it is at `t`, on the job system's threads.
/// The drifters that wrap go in `wrapped`. Their interpolation is reset so they don't draw on their
/// way across.
fn drift(world: &mut World, t: f64, wrapped: &mut Mutex<Vec<Entity>>) {
    let _zone = gg_engine::zone!();
    // Kept for its memory and its lock. macOS's std makes the lock when it's first taken. The jobs
    // find the drifters in any order, which only drawing reads.
    let found = &*wrapped;
    world
        .query_mut::<(Entity, &Drifter, &mut Transform)>()
        .par_for_each(|(entity, drifter, transform)| {
            let to = drifter.transform(t);
            if wraps(transform, &to) {
                let found = found.lock();
                found.expect("no job panics holding it").push(entity);
            }
            *transform = to;
        });
    let wrapped = wrapped.get_mut().expect("no job panicked holding it");
    for &entity in wrapped.iter() {
        let reset = world.reset_interpolation(entity);
        reset.expect("a drifter just moved is alive");
    }
}

/// Whether a drifter moving from `from` to `to` in a tick wrapped, or was moved, across the field.
/// A tick moves it far less than half the field.
fn wraps(from: &Transform, to: &Transform) -> bool {
    let moved = (to.translation - from.translation)
        .truncate()
        .abs()
        .as_vec2();
    moved.cmpgt(FIELD / 2.0).any()
}

/// Colors the grid's squares in `colors`, in linear RGB.
fn color_grid(world: &mut World, colors: [[f32; 3]; 2]) {
    for (cell, sprite) in world.query_mut::<(&GridCell, &mut Sprite)>() {
        sprite.color = Vec3::from(colors[cell.color as usize]).extend(1.0);
    }
}

/// A number in [0, 1) that `index` and `salt` pick, the same every time: lowbias32's top 24 bits as
/// a fraction.
fn pick(index: u32, salt: u32) -> f32 {
    let x = math::lowbias32(index ^ salt.wrapping_mul(0x9e37_79b9));
    (x >> 8) as f32 / (1 << 24) as f32
}

/// The sandbox's layer.
///
/// The swarm and the grid are entities, so the world holds the whole simulation: a snapshot
/// restores it, and a recording of the commands replays it. The camera turns too, by the keys
/// [`OrthographicCameraController`] gives. The layer logs the key, mouse and pad presses that reach
/// it. Presses on panels don't reach it.
struct Sandbox {
    /// The grid's two colors, in linear RGB.
    grid_colors: [[f32; 3]; 2],
    camera: OrthographicCameraController,
    /// The swarm's size, as its panel says.
    swarm: u32,
    /// What the panels and the File menu changed since the last tick.
    commands: Queue<Command>,
    /// The ticks, from the load until the run takes them.
    play: Option<Play>,
}

/// The sandbox's ticks: the commands, then the swarm's drift.
struct Play {
    commands: Queued<Command>,
    scene: SwarmShapes,
    /// A tick's wrapped drifters, kept for the vector's memory and the lock. Empty between ticks.
    wrapped: Mutex<Vec<Entity>>,
}

impl Play {
    fn new(commands: Queued<Command>, scene: SwarmShapes) -> Self {
        Self {
            commands,
            scene,
            wrapped: Mutex::new(Vec::new()),
        }
    }

    /// Leaves one drifter for each index below `swarm`, even after hierarchy or index edits.
    /// New drifters are placed where they'd be at `t`.
    fn resize_swarm(&self, world: &mut World, swarm: u32, t: f64) {
        let _zone = gg_engine::zone!();
        let swarm = swarm.min(SWARM_MAX);
        let mut present = vec![false; swarm as usize];
        let drifters = world.query::<(Entity, &Drifter)>();
        let mut gone: Vec<(u32, Entity)> = drifters
            .filter(|(_, drifter)| {
                drifter.index >= swarm
                    || std::mem::replace(&mut present[drifter.index as usize], true)
            })
            .map(|(entity, drifter)| (drifter.index, entity))
            .collect();
        // The last first. Removing a parent also takes its descendants, even ones we kept.
        gone.sort_unstable_by(|a, b| b.cmp(a));
        for (_, entity) in gone {
            if world.contains(entity) {
                world.despawn(entity).expect("still alive");
            }
        }
        present.fill(false);
        for drifter in world.query::<&Drifter>() {
            present[drifter.index as usize] = true;
        }
        let missing = (0..swarm).filter(|&index| !present[index as usize]);
        world.spawn_batch(missing.map(|index| {
            let (drifter, shape) = Drifter::new(index);
            (drifter.transform(t), self.scene.shapes[shape], drifter)
        }));
    }
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        let _zone = gg_engine::zone!();
        let t = tick.time().as_secs_f64();
        // Only the last size: a slider dragged between two ticks queues several.
        let mut swarm = None;
        for command in self.commands.drain() {
            match command {
                Command::Swarm(count) => swarm = Some(count),
                Command::GridColors(colors) => color_grid(world, colors),
                Command::ReloadGrid { text, colors } => reload_grid(world, &text, colors),
            }
        }
        if let Some(swarm) = swarm {
            self.resize_swarm(world, swarm, t);
        }
        drift(world, t, &mut self.wrapped);
        let wrapped = self.wrapped.get_mut();
        wrapped.expect("no job panicked holding it").clear();
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// A change the panels and File menu make to the world.
/// It applies at the next tick, before the tick's systems. Recordings keep these commands.
#[derive(Reflect)]
enum Command {
    /// Spawns or despawns drifters until the swarm has this many.
    Swarm(u32),
    /// Colors the grid's squares in these, in linear RGB.
    GridColors([[f32; 3]; 2]),
    /// Replaces the grid with `text`, colored in `colors`.
    /// Both are taken at the menu's click: `text` from the grid's scene, `colors` from the panel.
    ReloadGrid { text: String, colors: [[f32; 3]; 2] },
}

impl Sandbox {
    fn new() -> Self {
        let mut camera = OrthographicCameraController::new(overlooking(Vec2::ZERO, 3.0));
        camera.rotation = true;
        Self {
            // Blue and red.
            grid_colors: [[0.2, 0.3, 0.8], [0.8, 0.2, 0.3]],
            camera,
            swarm: SWARM_START,
            commands: Queue::new(),
            play: None,
        }
    }
}

impl Layer for Sandbox {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let shapes = cx.add_sprite_sheet("sheet", assets.join("sheet.png"), [32, 32])?;
        let scene = SwarmShapes {
            shapes: std::array::from_fn(|i| shapes.sprite([i as u32 % 4, i as u32 / 4], [1, 1])),
        };
        self.play = Some(Play::new(self.commands.queued(), scene));
        register(cx.world_mut())
    }

    fn attach(&mut self, cx: &mut Context) {
        // Development builds watch the grid and apply its saves.
        if let Err(error) = cx.load_scene_file(scene("grid.ron")) {
            cx.fail(error);
            return;
        }
        color_grid(cx.world_mut(), self.grid_colors);
        // Sent at the first tick, so recordings hold the swarm's size. The size differs by build.
        self.commands.push(Command::Swarm(self.swarm));
    }

    /// Takes the panels' values from the world a snapshot brought back.
    fn restored(&mut self, cx: &mut Context) {
        let world = cx.world();
        self.swarm = world.query::<&Drifter>().count() as u32;
        // Each color is its squares' most common, so one square recolored in the Inspector doesn't
        // count.
        let mut counts: [Vec<([f32; 3], u32)>; 2] = Default::default();
        for (cell, sprite) in world.query::<(&GridCell, &Sprite)>() {
            let seen = sprite.color.truncate().to_array();
            let counted = &mut counts[cell.color as usize];
            match counted.iter_mut().find(|(color, _)| *color == seen) {
                Some((_, count)) => *count += 1,
                None => counted.push((seen, 1)),
            }
        }
        for (color, counted) in self.grid_colors.iter_mut().zip(&counts) {
            if let Some(&(most, _)) = counted.iter().max_by_key(|&&(_, count)| count) {
                *color = most;
            }
        }
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.play.take().map(Ticks::new)
    }

    fn update(&mut self, cx: &mut Context, dt: Duration) {
        self.camera.update(cx, dt);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        self.camera.event(cx, event)?;
        match *event {
            Event::Key {
                key,
                pressed: true,
                repeat: false,
            } => info!(?key, "Key pressed"),
            Event::MouseButton {
                button,
                pressed: true,
            } => info!(?button, "Mouse button pressed"),
            Event::PadButton {
                pad,
                button,
                pressed: true,
            } => info!(pad = pad.0, ?button, "Gamepad button pressed"),
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) {
        let (mut save, mut reload) = (false, false);
        ui.menu("File", |ui| {
            save = ui.button("Save the grid").clicked();
            reload = ui.button("Reload the grid").clicked();
            if ui.button("Quit").clicked() {
                ui.ctx()
                    .send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
            }
        });
        // Once the menu has closed.
        if save && let Err(error) = save_grid(cx.world()) {
            gg_engine::log_error!(error);
        }
        // Read now, so the tick goes only by its commands. The grid is colored as the panel says.
        if reload && let Some(text) = read_grid() {
            let colors = self.grid_colors;
            self.commands.push(Command::ReloadGrid { text, colors });
        }
        ui.panel("Stats", |ui| {
            let camera = self.camera.viewpoint;
            let [x, y, z] = camera.position.to_array();
            let (turn, _, _) = camera.rotation.to_euler(EulerRot::ZYX);
            let turn = math::to_degrees(turn).rem_euclid(360.0);
            let height = match camera.projection {
                Projection::Orthographic { height, .. } => height,
                Projection::Perspective { .. } => f32::NAN,
            };
            ui.label(format!(
                "Camera at {x:.2}, {y:.2}, {z:.2}, turned {turn:.0}°, {height:.2} units high"
            ));
            ui.label(match cx.input().cursor() {
                Some([x, y]) => format!("Cursor at {x:.0}, {y:.0}"),
                None => "Cursor outside the window".to_owned(),
            });
        });
        ui.panel("Sprites", |ui| {
            let swarm = egui::Slider::new(&mut self.swarm, 0..=SWARM_MAX).logarithmic(true);
            if ui.add(swarm.text("In the swarm")).changed() {
                self.commands.push(Command::Swarm(self.swarm));
            }
        });
        // Compares the colors, not the buttons' changes. egui's picker alters the colors, even at
        // its first draw. The world takes what the picker makes, as the grid's scene saves them.
        let colors = self.grid_colors;
        ui.panel("Grid", |ui| {
            ui.horizontal(|ui| {
                ui.label("Colors");
                for color in &mut self.grid_colors {
                    ui.color_edit_button_rgb(color);
                }
            });
        });
        if self.grid_colors != colors {
            self.commands.push(Command::GridColors(self.grid_colors));
        }
    }
}

#[cfg(test)]
mod tests;
