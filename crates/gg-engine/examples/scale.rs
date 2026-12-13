//! The flagship's scale probe, drawn: a colony and factory's worth of sprites, ticked and drawn.
//!
//! Run it headless in release, and read the run's `engine.perf` event for frame times and memory:
//!
//! ```sh
//! cargo run --release -p gg-engine --example scale -- --headless --frames 600
//! ```
//!
//! - `GG_SCALE` sets the entities, 1,000,000 by default: a tenth machines, which make things at a
//!   rate, and the rest items moving along lanes 1,000 tiles long, a sprite each.
//! - `GG_SCALE_VIEW=play` sees 40 tiles top to bottom, as a player would. By default the camera
//!   sees the whole world, every sprite in view.
//! - `GG_SCALE_MAP` sets the view pixels per tile below which sprites draw as the map
//!   ([`Context::set_map_view`]), 3 by default; 0 draws every sprite at any zoom.
//! - In a window, the mouse wheel or `=` and `-` zoom, and the arrow keys move the view.
//!
//! The test `scale_probe` times the world's own costs: hash, snapshots and snapshot files.

use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use gg_engine::Viewpoint;
use gg_engine::math::libm::powf;
use gg_engine::prelude::*;
use tracing::info;

gg_engine::codes! {
    /// `GG_SCALE` isn't a whole number.
    SCALE_COUNT = "scale.count";
    /// `GG_SCALE_MAP` isn't a number.
    SCALE_MAP = "scale.map";
}

/// A machine: it makes one of its product each time its progress reaches 1.
#[derive(Clone, Copy, Component)]
struct Machine {
    progress: f32,
    /// Progress a second.
    rate: f32,
    made: u32,
}

/// An item moving along a lane, as a belt's item would if it were an entity.
#[derive(Clone, Copy, Component)]
struct Item {
    /// Its lane's row, which is its y.
    lane: u32,
    /// How far along its lane, in tiles.
    along: f32,
    /// Tiles a second.
    speed: f32,
}

/// A lane's length in tiles, after which its items wrap to its start.
const LANE: f32 = 1_000.0;

fn main() -> ExitCode {
    gg_engine::run(App::new("Scale").layer(Scale::default()))
}

/// A number in [0, 1) that `index` and `salt` pick: lowbias32, its top 24 bits as a fraction.
fn pick(index: u32, salt: u32) -> f32 {
    let x = gg_engine::math::lowbias32(index ^ salt.wrapping_mul(0x9e37_79b9));
    (x >> 8) as f32 / (1 << 24) as f32
}

/// The layer, with where its view looks: its middle, and how many tiles it sees top to bottom.
#[derive(Default)]
struct Scale {
    middle: DVec3,
    height: f32,
}

/// How much a wheel's line or a key's frame zooms the view.
const ZOOM: f32 = 1.1;

impl Layer for Scale {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.world_mut().register_all::<(Machine, Item)>()
    }

    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        let count: u32 = std::env::var("GG_SCALE")
            .map_or(Ok(1_000_000), |n| n.parse())
            .map_err(|_| Error::new(SCALE_COUNT, "`GG_SCALE` takes a whole number"))?;
        let map: f32 = std::env::var("GG_SCALE_MAP")
            .map_or(Ok(3.0), |pixels| pixels.parse())
            .map_err(|_| Error::new(SCALE_MAP, "`GG_SCALE_MAP` takes a number"))?;
        cx.set_map_view((map > 0.0).then_some(map));
        let play = std::env::var("GG_SCALE_VIEW").is_ok_and(|view| view == "play");
        let rows = f64::from(count.div_ceil(1_000));
        let height = if play {
            40.0
        } else {
            rows.max(1_000.0 / 16.0 * 9.0) as f32
        };
        let center = DVec3::new(500.0, rows / 2.0, 10.0);
        (self.middle, self.height) = (center, height);
        let world = cx.world_mut();
        world.spawn((
            Camera {
                projection: Projection::Orthographic {
                    height,
                    near: 0.1,
                    far: 100.0,
                },
                primary: true,
            },
            Transform::from_translation(center),
        ));
        let start = Instant::now();
        let machine = Sprite {
            color: Vec4::new(0.9, 0.6, 0.2, 1.0),
            ..Sprite::default()
        };
        let item = Sprite {
            color: Vec4::new(0.4, 0.7, 1.0, 1.0),
            ..Sprite::default()
        };
        for index in 0..count {
            let at = |x: f32| {
                let at = DVec3::new(f64::from(x), f64::from(index / 1_000), 0.0);
                Transform::from_translation(at).with_scale(Vec3::splat(0.8))
            };
            if index.is_multiple_of(10) {
                let made = Machine {
                    progress: pick(index, 1),
                    rate: 0.2 + pick(index, 2),
                    made: 0,
                };
                world.spawn((at((index % 1_000) as f32), machine, made));
            } else {
                let moving = Item {
                    lane: index / 1_000,
                    along: pick(index, 3) * LANE,
                    speed: 1.0 + pick(index, 4) * 2.0,
                };
                world.spawn((at(moving.along), item, moving));
            }
        }
        let spawned = start.elapsed().as_secs_f64() * 1_000.0;
        info!(count, play, spawned, "Spawned the scale probe's world (ms)");
        Ok(())
    }

    fn update(&mut self, cx: &mut Context, dt: Duration) {
        let input = cx.input();
        let held = |key: Key| f32::from(u8::from(input.key_down(key)));
        let zoom = held(Key::Minus) - held(Key::Equal);
        self.height *= powf(ZOOM, zoom);
        let pan = Vec2::new(
            held(Key::ArrowRight) - held(Key::ArrowLeft),
            held(Key::ArrowUp) - held(Key::ArrowDown),
        );
        let step = pan * self.height * dt.as_secs_f32();
        self.middle += step.extend(0.0).as_dvec3();
        cx.set_viewpoint(Viewpoint {
            position: self.middle,
            rotation: Quat::IDENTITY,
            projection: Projection::Orthographic {
                height: self.height,
                near: 0.1,
                far: 100.0,
            },
        });
    }

    fn event(&mut self, _: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if let Event::Scroll(scroll) = event {
            self.height *= powf(ZOOM, -scroll.lines(1.0));
        }
        ControlFlow::Continue(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(Flow))
    }
}

/// The probe's ticks: the machines make, and the items move along their lanes, on the job
/// system's threads.
struct Flow;

impl Ticker for Flow {
    fn tick(&mut self, world: &mut World, _: Tick) {
        let _zone = gg_engine::zone!();
        let dt = Tick::SECONDS;
        world.query_mut::<&mut Machine>().par_for_each(|machine| {
            machine.progress += machine.rate * dt;
            if machine.progress >= 1.0 {
                machine.progress -= 1.0;
                machine.made += 1;
            }
        });
        world
            .query_mut::<(&mut Item, &mut Transform)>()
            .par_for_each(|(item, at)| {
                item.along = (item.along + item.speed * dt) % LANE;
                at.translation.x = f64::from(item.along);
            });
    }
}
