//! What a frame of the flagship's whole costs on this machine, drawn as a colony and factory game
//! would draw it, headless on its GPU.
//!
//! Run the probe in release, where its numbers mean something:
//!
//! ```sh
//! cargo test --release -p gg-engine --lib flagship_frames_probe -- --ignored --nocapture
//! ```
//!
//! It reports the engine's own frame timing (`engine.perf`) for each view in [`VIEWS`]: the
//! frames' percentiles, each part's 95th percentile, and the most instances a frame drew.
//!
//! - The whole is [`Scale::FULL`]'s, or [`Scale::SMALL`]'s with `GG_FLAGSHIP=small`, as the
//!   flagship's probe takes it. It draws a sprite for each machine and colonist, each line's
//!   items ([`ItemLooks`]) and the tile world's tiles. It has no `Environment`, as 2D games mostly
//!   don't, so nothing is tonemapped or antialiased.
//! - Frames come [`FRAMES_A_TICK`] to a tick, as at 1,024 frames a second. So most frames draw
//!   between ticks, and every 16th runs one: the 99th percentile is a frame that ticks.
//! - [`WARM_UP`] ticks run first, then [`KEPT`] frames: the frames `engine.perf`'s percentiles
//!   cover. Its means cover the warm-up too, so the probe reports none.
//! - Each view runs in a child process of this test binary, because a process starts the log and
//!   the job system once. The child prints its run's `engine.perf` event, read from its JSON log.
//! - Views are 1920 by 1080, without validation, on every core.

use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};

use gg_core::Result;
use gg_core::math::{DVec3, Vec4};

use super::{Scale, Whole, load_mod, register};
use crate::perf::KEPT;
use crate::{
    App, Camera, Context, Data, Entity, ItemLooks, Layer, Machine, Mods, Projection, Sprite, Tick,
    Ticker, Ticks, Transform, Walker, World,
};

/// Frames a tick.
const FRAMES_A_TICK: u32 = 16;
/// Ticks before the frames measured.
const WARM_UP: u32 = 64;
/// Names the view a child process runs.
const VIEW_ENV: &str = "GG_FLAGSHIP_FRAMES_VIEW";
/// The child test, by its path.
const CHILD: &str = "flagship::frames::flagship_frames_view";
/// Starts the line a child prints its `engine.perf` event on.
const PERF: &str = "engine.perf ";
/// The app's name, which its logs' names start with.
const NAME: &str = "flagship-frames";

/// A view the probe measures.
struct View {
    key: &'static str,
    /// Whether it draws the whole. Without it, the frame holds only a camera: the engine's floor.
    whole: bool,
    /// The camera's middle and height, in world units.
    at: [f64; 2],
    height: f32,
}

/// The views, each in a process of its own.
static VIEWS: [View; 4] = [
    View {
        key: "empty",
        whole: false,
        at: [0.0, 0.0],
        height: 40.0,
    },
    // The colony's rooms, as close as a player sees them.
    View {
        key: "colony",
        whole: true,
        at: [1_024.0, -1_024.0],
        height: 40.0,
    },
    // The factory's loops as close, then four times as far each way: 360 loops.
    View {
        key: "factory",
        whole: true,
        at: [1_024.0, -16_540.0],
        height: 40.0,
    },
    View {
        key: "factory_far",
        whole: true,
        at: [1_024.0, -16_540.0],
        height: 160.0,
    },
];

/// The probe's game: the whole, ticked as the flagship's game ticks it, seen through one camera.
struct Probe {
    view: &'static View,
    /// The mod, kept alive for its data, which machines craft by.
    mods: Option<Mods>,
    data: Option<Data>,
    whole: Option<Whole>,
}

impl Layer for Probe {
    fn load(&mut self, cx: &mut Context) -> Result<()> {
        if self.view.whole {
            register(cx.world_mut());
            let mods = load_mod(cx);
            self.data = Some(mods.data());
            self.mods = Some(mods);
        }
        Ok(())
    }

    fn attach(&mut self, cx: &mut Context) {
        let world = cx.world_mut();
        let [x, y] = self.view.at;
        let camera = Camera {
            projection: Projection::Orthographic {
                height: self.view.height,
                near: 0.1,
                far: 100.0,
            },
            primary: true,
        };
        world.spawn((Transform::from_translation(DVec3::new(x, y, 10.0)), camera));
        if self.view.whole {
            let scale = match std::env::var("GG_FLAGSHIP").as_deref() {
                Ok("small") => Scale::SMALL,
                _ => Scale::FULL,
            };
            self.whole = Some(Whole::spawn(world, scale));
            dress(world);
        }
    }

    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::new(Stepping {
            _mods: self.mods.take(),
            data: self.data.take()?,
            whole: self.whole.take()?,
        }))
    }
}

/// [`Probe`]'s ticker, which steps the whole.
struct Stepping {
    /// The mod, kept alive for its data, which machines craft by.
    _mods: Option<Mods>,
    data: Data,
    whole: Whole,
}

impl Ticker for Stepping {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        self.whole.steps(world, &self.data, tick.number);
    }
}

/// Gives the whole what a game draws: a sprite for each machine and colonist, over the tiles, and
/// its lines' items' looks.
fn dress(world: &mut World) {
    let sprite = |color| Sprite {
        color,
        ..Sprite::default()
    };
    let machines: Vec<Entity> = (world.query::<(Entity, &Machine)>())
        .map(|(entity, _)| entity)
        .collect();
    let colonists: Vec<Entity> = (world.query::<(Entity, &Walker)>())
        .map(|(entity, _)| entity)
        .collect();
    for (entities, color, z) in [
        (machines, Vec4::new(0.55, 0.6, 0.7, 1.0), 0.1),
        (colonists, Vec4::new(1.0, 0.78, 0.2, 1.0), 0.2),
    ] {
        for entity in entities {
            world.insert(entity, sprite(color)).expect("alive");
            // Walking sets only X and Y, so the depth stays.
            let transform = world.get_mut::<Transform>(entity).expect("alive");
            transform.translation.z = z;
        }
    }
    let ore = sprite(Vec4::new(0.6, 0.4, 0.3, 1.0));
    let plate = sprite(Vec4::new(0.8, 0.8, 0.9, 1.0));
    world.spawn((ItemLooks {
        size: 0.25,
        sprites: vec![ore, plate],
    },));
}

/// The `engine.perf` event in this process's newest log in `dir`.
///
/// Other apps' logs can share the folder, and a PID can be an earlier run's, so the newest counts.
fn perf_event(dir: &Path) -> String {
    let ending = format!("-{}.jsonl", std::process::id());
    let log = fs::read_dir(dir)
        .expect("the logs' folder")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str());
            name.is_some_and(|name| name.starts_with(NAME) && name.ends_with(&ending))
        })
        .max()
        .expect("the run's log");
    let text = fs::read_to_string(&log).expect("the log");
    let event = text
        .lines()
        .find(|line| line.contains("\"code\":\"engine.perf\""));
    event.expect("an engine.perf event").to_owned()
}

#[test]
#[ignore = "one view of flagship_frames_probe, which runs it in a process of its own"]
fn flagship_frames_view() {
    let Ok(key) = std::env::var(VIEW_ENV) else {
        return;
    };
    let view = VIEWS.iter().find(|view| view.key == key).expect("a view");
    let probe = Probe {
        view,
        mods: None,
        data: None,
        whole: None,
    };
    let app = App::new(NAME)
        .seeded(7)
        .headless_step(Tick::DT / FRAMES_A_TICK)
        .layer(probe);
    let frames = ((WARM_UP * FRAMES_A_TICK) as usize + KEPT).to_string();
    let args = [
        "--headless",
        "--no-api",
        "--no-validation",
        "--size",
        "1920x1080",
        "--frames",
        &frames,
    ];
    assert_eq!(
        crate::run_with(app, args),
        ExitCode::SUCCESS,
        "the run failed, as its log says"
    );
    println!("{PERF}{}", perf_event(&crate::log_dir(NAME)));
}

#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn flagship_frames_probe() {
    let exe = std::env::current_exe().expect("the test's path");
    println!(
        "{FRAMES_A_TICK} frames a tick, {WARM_UP} ticks warm, {KEPT} frames measured, 1920x1080; \
         frames' times in ms, then their parts' at the 95th percentile"
    );
    let columns = [
        "view", "fps p50", "p50", "p95", "p99", "ticks", "update", "ui", "handoff", "render",
        "wait", "gpu",
    ];
    let header: Vec<String> = columns.iter().map(|name| format!("{name:>11}")).collect();
    println!("{} {:>10}", header.join(" "), "instances");
    for view in &VIEWS {
        let output = Command::new(&exe)
            .args([CHILD, "--exact", "--ignored", "--nocapture"])
            .args(["--test-threads", "1"])
            .env(VIEW_ENV, view.key)
            .output()
            .expect("the view's process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        // The test harness prints the test's name first, on the same line.
        let event = stdout
            .lines()
            .find_map(|line| Some(line.split_once(PERF)?.1));
        let Some(event) = event else {
            panic!(
                "the view {} printed no engine.perf ({}):\n{}",
                view.key,
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let perf: serde_json::Value = serde_json::from_str(event).expect("the event's JSON");
        let ms = |field: &str| perf[field].as_f64().unwrap_or(f64::NAN);
        let p50 = ms("frame_ms_p50");
        let mut row = vec![
            format!("{:>11}", view.key),
            format!("{:>11.0}", 1_000.0 / p50),
        ];
        let fields = [
            "frame_ms_p50",
            "frame_ms_p95",
            "frame_ms_p99",
            "ticks_ms_p95",
            "update_ms_p95",
            "ui_ms_p95",
            "handoff_ms_p95",
            "render_ms_p95",
            "wait_ms_p95",
            "gpu_ms_p95",
        ];
        row.extend(fields.map(|field| format!("{:>11.3}", ms(field))));
        let instances = perf["instances_max"].as_u64().unwrap_or(0);
        println!("{} {instances:>10}", row.join(" "));
    }
}
