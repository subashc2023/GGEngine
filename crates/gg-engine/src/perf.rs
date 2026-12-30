//! The engine's own frame timing.
//!
//! [`PerfPanel`] shows it in development builds. Each run that doesn't end in an error sums it up
//! in its `engine.perf` event. It is always on and costs a few clock reads a frame.

use std::time::Duration;

#[cfg(feature = "dev")]
use gg_api::view::Times;
pub(crate) use gg_core::log::millis;

use crate::Layer;
use crate::render_thread::Rendered;
#[cfg(feature = "dev")]
use crate::{Context, DevUi};

/// The number of frames the percentiles cover: the last 16,384, or 68 s at 240 fps.
///
/// Means and maxima cover the whole run. The kept frames take 1,280 KiB from the first frame
/// measured.
pub(crate) const KEPT: usize = 16_384;

/// The most of a frame's stages on the GPU that are measured.
const STAGES: usize = 16;

/// The GPU time of a frame's stages, unnamed past those it has. Shipped games time none.
pub(crate) type StageTimes = [(&'static str, Duration); STAGES];

/// `times`, up to as many as are measured.
pub(crate) fn stage_times(times: &[(&'static str, Duration)]) -> StageTimes {
    std::array::from_fn(|i| times.get(i).copied().unwrap_or_default())
}

/// The GPU time of one of the frames' stages, in nanoseconds.
struct Stage {
    name: &'static str,
    /// Over the whole run.
    sum: u64,
    /// Over the second under way.
    now: u64,
    /// Over the last whole second.
    last: u64,
}

/// Frames' times summed over a second of frames.
#[derive(Clone, Copy, Default)]
struct Second {
    frames: u64,
    /// Those whose GPU time came back.
    gpu_frames: u64,
    frame: u64,
    gpu: u64,
}

/// The fewest frames the graph shows, at one pixel each.
///
/// Each bar is as many whole pixels wide as still leaves room for that many bars.
#[cfg(feature = "dev")]
const GRAPHED: usize = 240;

/// One frame's times, in nanoseconds.
///
/// It holds the frame's main-thread time, from its start to the next frame's start, in parts. It
/// also holds the render it took back. That render is the frame before's, and it ran beside this
/// frame on the render thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sample {
    pub(crate) frame: u64,
    /// Ticks, each with the copy of the world that drawing takes.
    pub(crate) ticks: u64,
    /// Layer updates and drawing the world, between ticks.
    pub(crate) update: u64,
    /// Layers' and egui's UI, with tessellation.
    pub(crate) ui: u64,
    /// Waiting for the render thread to finish the frame before. Where frames rest before they
    /// read their input ([`Pace`](crate::pace::Pace)), waiting for the next to be able to start.
    pub(crate) handoff: u64,
    /// Waiting for the next frame to be due under
    /// [`Context::set_max_fps`](crate::Context::set_max_fps), or for an embedded run's client to
    /// take the last frame.
    pub(crate) limit: u64,
    /// Rendering the frame before, with submission and present, without its waits.
    pub(crate) render: u64,
    /// The render's waits for the GPU and for the display to release an image.
    pub(crate) wait: u64,
    /// The part of the render that copies the game's view to the client it's published to.
    pub(crate) publish: u64,
    /// GPU time of the frame two before, as [`Renderer::gpu_time`](gg_renderer::Renderer::gpu_time)
    /// says. It is 0 where none came back.
    pub(crate) gpu: u64,
    /// Instanced draws in the game's view.
    pub(crate) draws: u64,
    pub(crate) instances: u64,
    pub(crate) triangles: u64,
}

impl Sample {
    /// The time of what happens between frames: torn-off windows, gamepad polling, OS events.
    ///
    /// It is the frame minus its ticks, update, UI, handoff and wait for the cap.
    #[cfg(any(feature = "dev", test))]
    pub(crate) fn other(&self) -> u64 {
        let parts = self.ticks + self.update + self.ui + self.handoff + self.limit;
        self.frame.saturating_sub(parts)
    }

    /// Sets each field to `f` of its own value and `other`'s value.
    fn merge(&mut self, other: &Sample, f: impl Fn(u64, u64) -> u64) {
        self.frame = f(self.frame, other.frame);
        self.ticks = f(self.ticks, other.ticks);
        self.update = f(self.update, other.update);
        self.ui = f(self.ui, other.ui);
        self.handoff = f(self.handoff, other.handoff);
        self.limit = f(self.limit, other.limit);
        self.render = f(self.render, other.render);
        self.wait = f(self.wait, other.wait);
        self.publish = f(self.publish, other.publish);
        self.gpu = f(self.gpu, other.gpu);
        self.draws = f(self.draws, other.draws);
        self.instances = f(self.instances, other.instances);
        self.triangles = f(self.triangles, other.triangles);
    }
}

/// A run's frames so far.
///
/// The main loop reports each frame's start and parts. A frame is measured with the render it took
/// back, once the next frame starts or the run ends. A frame that took no render back, such as the
/// first, isn't measured. The first frame that took one back is kept apart, because its render
/// made the pipelines and uploaded the first meshes and textures.
#[derive(Default)]
pub(crate) struct Perf {
    /// The frames measured. Once there are `KEPT`, each new frame overwrites the oldest.
    kept: Vec<Sample>,
    /// Where the next frame goes once `kept` is full: the oldest frame's slot.
    next: usize,
    /// The frame under way.
    pending: Option<Sample>,
    /// The GPU's time that came back last, 0 if none did with the last render.
    last_gpu: u64,
    /// What the frame under way took, where the run measures it apart from the `dt` its frames
    /// step by ([`measure_as`](Self::measure_as)).
    took: Option<Duration>,
    /// The first frame's time.
    first: Option<u64>,
    measured: u64,
    /// The measured frames whose GPU time came back.
    gpu_measured: u64,
    sum: Sample,
    max: Sample,
    /// The GPU time of the stages of the render the frame under way took back.
    pending_stages: Option<StageTimes>,
    /// The frames' stages on the GPU, in the order a frame runs them.
    stages: Vec<Stage>,
    /// The second under way, and the last whole one.
    now: Second,
    last: Second,
}

impl Perf {
    /// Starts a frame `dt` after the last one, and measures the last one.
    ///
    /// A zero `dt` drops the last frame instead, because its time would count the pause. The first
    /// frame and the first frame after a pause have a zero `dt`.
    pub(crate) fn start_frame(&mut self, dt: Duration) {
        let took = self.took.take().unwrap_or(dt);
        self.end(took);
        self.pending = Some(Sample::default());
    }

    /// Has the next [`start_frame`](Self::start_frame) measure the frame under way as taking
    /// `took`, not its `dt`. A headless run whose frames step a set time apart
    /// ([`App::headless_step`](crate::App::headless_step)) measures them as they took.
    pub(crate) fn measure_as(&mut self, took: Duration) {
        self.took = Some(took);
    }

    /// How long the last frame whose time came back took the GPU.
    pub(crate) fn last_gpu(&self) -> Option<Duration> {
        (self.last_gpu > 0).then(|| Duration::from_nanos(self.last_gpu))
    }

    /// Has the last frame have taken the GPU `gpu`, for a test without one.
    #[cfg(test)]
    pub(crate) fn took(&mut self, gpu: Duration) {
        self.last_gpu = nanos(gpu);
    }

    pub(crate) fn ran(&mut self, ticks: Duration, update: Duration, ui: Duration) {
        if let Some(sample) = &mut self.pending {
            sample.ticks = nanos(ticks);
            sample.update = nanos(update);
            sample.ui = nanos(ui);
        }
    }

    /// Records tessellation, the wait `handoff` for the render thread, and that thread's render.
    ///
    /// A frame isn't measured if no render came back, or if its render presented nothing or failed.
    pub(crate) fn rendered(
        &mut self,
        tessellate: Duration,
        handoff: Duration,
        rendered: Option<&Rendered>,
    ) {
        let Some(rendered) = rendered.filter(|rendered| matches!(rendered.presented, Ok(true)))
        else {
            self.pending = None;
            return;
        };
        if let Some(sample) = &mut self.pending {
            sample.ui += nanos(tessellate);
            sample.handoff = nanos(handoff);
            sample.render = nanos(rendered.render.saturating_sub(rendered.wait));
            sample.wait = nanos(rendered.wait);
            sample.publish = nanos(rendered.publish);
            sample.gpu = rendered.gpu.map_or(0, nanos);
            self.pending_stages = Some(rendered.stages);
            self.last_gpu = sample.gpu;
            sample.draws = rendered.drawn.draws as u64;
            sample.instances = rendered.drawn.instances as u64;
            sample.triangles = rendered.drawn.triangles as u64;
        }
    }

    /// Adds `rest`, once the frame is handed over, to its waits for the render thread.
    pub(crate) fn rested(&mut self, rest: Duration) {
        if let Some(sample) = &mut self.pending {
            sample.handoff += nanos(rest);
        }
    }

    /// Adds `limit` to the frame's waits to be due.
    pub(crate) fn limited(&mut self, limit: Duration) {
        if let Some(sample) = &mut self.pending {
            sample.limit += nanos(limit);
        }
    }

    /// Ends the run `last` after the last frame started, and measures that frame.
    pub(crate) fn finish(&mut self, last: Duration) {
        self.end(last);
    }

    /// Measures the frame under way, which took `time`, unless `time` is zero.
    fn end(&mut self, time: Duration) {
        let stages = self.pending_stages.take();
        let Some(mut sample) = self.pending.take() else {
            return;
        };
        if time.is_zero() {
            return;
        }
        sample.frame = nanos(time);
        if self.first.is_none() {
            self.first = Some(sample.frame);
            return;
        }
        self.add(sample);
        self.add_stages(&sample, &stages.unwrap_or_default());
    }

    /// Adds `sample`, just measured, and the GPU time of its stages to the second under way.
    fn add_stages(&mut self, sample: &Sample, stages: &StageTimes) {
        self.now.frames += 1;
        self.now.gpu_frames += u64::from(sample.gpu > 0);
        self.now.frame += sample.frame;
        self.now.gpu += sample.gpu;
        // A stage new to the run goes after the one before it in its frame.
        let mut next = 0;
        for &(name, time) in stages.iter().take_while(|(name, _)| !name.is_empty()) {
            let found = self.stages.iter().position(|stage| stage.name == name);
            let at = found.unwrap_or_else(|| {
                self.stages
                    .reserve(STAGES.saturating_sub(self.stages.len()));
                let stage = Stage {
                    name,
                    sum: 0,
                    now: 0,
                    last: 0,
                };
                self.stages.insert(next, stage);
                next
            });
            self.stages[at].sum += nanos(time);
            self.stages[at].now += nanos(time);
            next = at + 1;
        }
        if self.now.frame >= 1_000_000_000 {
            self.last = std::mem::take(&mut self.now);
            for stage in &mut self.stages {
                stage.last = std::mem::take(&mut stage.now);
            }
        }
    }

    /// The mean times of the last whole second's frames, for tools. `None` before a second of
    /// frames was measured.
    #[cfg(feature = "dev")]
    pub(crate) fn last_second(&self) -> Option<gg_api::FrameTimes> {
        let Second {
            frames,
            gpu_frames,
            frame,
            gpu,
        } = self.last;
        let mean = |sum: u64, frames: u64| ms(sum as f64 / frames as f64);
        let stages = self.stages.iter().filter(|stage| stage.last > 0);
        (frames > 0).then(|| gg_api::FrameTimes {
            frames,
            frame_ms: mean(frame, frames),
            gpu_ms: (gpu_frames > 0).then(|| mean(gpu, gpu_frames)),
            gpu_stages: stages
                .map(|stage| gg_api::StageTime {
                    stage: stage.name.to_owned(),
                    ms: mean(stage.last, gpu_frames),
                })
                .collect(),
        })
    }

    /// Measures `times`, a frame of another process, as that process measured it.
    #[cfg(feature = "dev")]
    pub(crate) fn add_times(&mut self, times: &Times) {
        self.add(Sample {
            frame: times.frame,
            ticks: times.ticks,
            update: times.update,
            ui: times.ui,
            handoff: times.handoff,
            limit: times.limit,
            render: times.render,
            wait: times.wait,
            publish: times.publish,
            gpu: times.gpu,
            draws: times.draws,
            instances: times.instances,
            triangles: times.triangles,
        });
    }

    /// Keeps `sample`, a whole frame.
    fn add(&mut self, sample: Sample) {
        if self.kept.len() < KEPT {
            self.kept.reserve_exact(KEPT - self.kept.len());
            self.kept.push(sample);
        } else {
            self.kept[self.next] = sample;
            self.next = (self.next + 1) % KEPT;
        }
        self.measured += 1;
        self.gpu_measured += u64::from(sample.gpu > 0);
        self.sum.merge(&sample, |a, b| a + b);
        self.max.merge(&sample, u64::max);
    }

    /// Kept frames, newest first.
    #[cfg(any(feature = "dev", test))]
    pub(crate) fn recent(&self) -> impl Iterator<Item = &Sample> {
        let (newer, older) = self.kept.split_at(self.next);
        newer.iter().rev().chain(older.iter().rev())
    }

    /// The frame measured last, for a client's panel. `None` before a frame is measured.
    #[cfg(feature = "dev")]
    pub(crate) fn times(&self) -> Option<Times> {
        let s = self.recent().next()?;
        Some(Times {
            number: self.measured,
            frame: s.frame,
            ticks: s.ticks,
            update: s.update,
            ui: s.ui,
            handoff: s.handoff,
            limit: s.limit,
            render: s.render,
            wait: s.wait,
            publish: s.publish,
            gpu: s.gpu,
            draws: s.draws,
            instances: s.instances,
            triangles: s.triangles,
        })
    }

    /// The mean GPU time of each stage in milliseconds, such as `culling 0.21, shadows 0.7`. A
    /// frame without a stage counts as taking none of it. `None` where no stage was timed.
    fn stages_text(&self) -> Option<String> {
        let stages = self.stages.iter().map(|stage| {
            let mean = ms(stage.sum as f64 / self.gpu_measured as f64);
            format!("{} {mean}", stage.name)
        });
        let stages: Vec<String> = stages.collect();
        (!stages.is_empty()).then(|| stages.join(", "))
    }

    /// The run summed up, in milliseconds.
    pub(crate) fn summary(&self) -> Summary {
        let stats = |field: fn(&Sample) -> u64| {
            let kept = self.kept.iter().map(field).collect();
            Stats::of(kept, field(&self.sum), self.measured, field(&self.max))
        };
        // Frames with GPU time only.
        let gpu = {
            let kept = self.kept.iter().map(|s| s.gpu).filter(|&gpu| gpu > 0);
            Stats::of(
                kept.collect(),
                self.sum.gpu,
                self.gpu_measured,
                self.max.gpu,
            )
        };
        Summary {
            measured: self.measured,
            percentile_frames: self.kept.len(),
            first_frame: self.first.map(|first| ms(first as f64)),
            frame: stats(|s| s.frame),
            ticks: stats(|s| s.ticks),
            update: stats(|s| s.update),
            ui: stats(|s| s.ui),
            handoff: stats(|s| s.handoff),
            limit: stats(|s| s.limit),
            render: stats(|s| s.render),
            wait: stats(|s| s.wait),
            publish: stats(|s| s.publish),
            gpu,
            gpu_stages: self.stages_text(),
            draws_max: self.max.draws,
            instances_max: self.max.instances,
            triangles_max: self.max.triangles,
        }
    }
}

/// A run summed up in milliseconds, as its `engine.perf` event logs it.
/// A value is `None` where no frame was measured.
#[derive(Debug, PartialEq)]
pub(crate) struct Summary {
    /// The count of frames measured. Means and maxima cover these frames.
    pub(crate) measured: u64,
    /// The count of frames percentiles cover: the last measured, up to `KEPT`.
    pub(crate) percentile_frames: usize,
    pub(crate) first_frame: Option<f64>,
    pub(crate) frame: Stats,
    pub(crate) ticks: Stats,
    pub(crate) update: Stats,
    pub(crate) ui: Stats,
    pub(crate) handoff: Stats,
    pub(crate) limit: Stats,
    pub(crate) render: Stats,
    pub(crate) wait: Stats,
    pub(crate) publish: Stats,
    /// Covers only the frames whose GPU time came back.
    pub(crate) gpu: Stats,
    /// The mean GPU time of each stage of those frames.
    pub(crate) gpu_stages: Option<String>,
    pub(crate) draws_max: u64,
    pub(crate) instances_max: u64,
    pub(crate) triangles_max: u64,
}

/// One part of the frames, in milliseconds.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Stats {
    pub(crate) p50: Option<f64>,
    pub(crate) p95: Option<f64>,
    pub(crate) p99: Option<f64>,
    pub(crate) mean: Option<f64>,
    pub(crate) max: Option<f64>,
}

impl Stats {
    /// Percentiles of `kept`, in nanoseconds, and the mean of `count` frames totaling `sum`.
    ///
    /// The longest frame took `max`. All fields are `None` if no frame was measured.
    fn of(mut kept: Vec<u64>, sum: u64, count: u64, max: u64) -> Self {
        if count == 0 || kept.is_empty() {
            return Self::default();
        }
        kept.sort_unstable();
        // Nearest rank: the smallest value at or above `percent` of the values.
        let at = |percent: usize| {
            let rank = (percent * kept.len()).div_ceil(100);
            Some(ms(kept[rank - 1] as f64))
        };
        Self {
            p50: at(50),
            p95: at(95),
            p99: at(99),
            mean: Some(ms(sum as f64 / count as f64)),
            max: Some(ms(max as f64)),
        }
    }
}

/// `nanos` in milliseconds, rounded to the microsecond.
fn ms(nanos: f64) -> f64 {
    (nanos / 1e3).round() / 1e3
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// The Performance panel: `.overlay(gg_engine::PerfPanel)`.
///
/// Shows the last second's frame time and rate, a graph of recent frames by part, and where the
/// second went. In an app that shows a game's frames ([`Context::show_frame_times`]), it shows the
/// game's frames first. It does nothing without `dev`, because there is no UI without `dev`.
pub struct PerfPanel;

#[cfg(feature = "dev")]
impl Layer for PerfPanel {
    fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) {
        let game = cx.dev.game_perf.as_ref().map(|(perf, _)| perf);
        let (own, app) = (&cx.frame.perf, cx.session.own.app);
        ui.panel("Performance", |ui| {
            // A new panel floats smaller than its contents.
            egui::ScrollArea::vertical().show(ui, |ui| contents(own, app, game, ui));
        });
    }
}

/// Shows the panel's contents: `own`, this run's frames.
///
/// In app `app` showing a game's frames ([`Context::show_frame_times`]), it shows `game`'s frames
/// first, with a switch to `own`.
#[cfg(feature = "dev")]
fn contents(own: &Perf, app: &str, game: Option<&Perf>, ui: &mut egui::Ui) {
    let Some(game) = game else {
        return show(own, ui);
    };
    let id = ui.make_persistent_id("game's frames");
    let mut games = ui.data(|data| data.get_temp(id)).unwrap_or(true);
    ui.horizontal(|ui| {
        let tip = "The game's frames, as it measures them";
        ui.selectable_value(&mut games, true, "Game")
            .on_hover_text(tip);
        let tip = format!("The {app}'s own frames");
        ui.selectable_value(&mut games, false, app)
            .on_hover_text(tip);
    });
    ui.data_mut(|data| data.insert_temp(id, games));
    // The graph holds what's hovered by its own count of frames.
    ui.push_id(games, |ui| show(if games { game } else { own }, ui));
}

#[cfg(not(feature = "dev"))]
impl Layer for PerfPanel {}

/// Reads a part's time from a sample.
#[cfg(feature = "dev")]
type Time = fn(&Sample) -> u64;

/// A part of a frame the panel shows.
///
/// It has a short name, a tooltip, a reading, and graph colors for light and dark backgrounds. The
/// name is short because the times beside it must fit a narrow panel.
#[cfg(feature = "dev")]
struct Part {
    name: &'static str,
    tip: &'static str,
    time: Time,
    light: egui::Color32,
    dark: egui::Color32,
}

#[cfg(feature = "dev")]
impl Part {
    fn color(&self, visuals: &egui::Visuals) -> egui::Color32 {
        if visuals.dark_mode {
            self.dark
        } else {
            self.light
        }
    }
}

/// The main thread's parts, stacked from the bottom: work, then the wait in gray.
///
/// Neighbors' colors stay distinct under protanopia and deuteranopia on egui's light and dark
/// backgrounds. That is why UI sits between Ticks and Update: UI's orange beside Other's amber
/// isn't distinct. Recheck the colors on adding a part.
#[cfg(feature = "dev")]
const PARTS: [Part; 5] = [
    Part {
        name: "Ticks",
        tip: "The simulation's ticks, on the main thread",
        time: |s| s.ticks,
        light: egui::Color32::from_rgb(0x1b, 0xaf, 0x7a),
        dark: egui::Color32::from_rgb(0x19, 0x9e, 0x70),
    },
    Part {
        name: "UI",
        tip: "The layers' UI and egui's, and tessellating it, on the main thread",
        time: |s| s.ui,
        light: egui::Color32::from_rgb(0xeb, 0x68, 0x34),
        dark: egui::Color32::from_rgb(0xd9, 0x59, 0x26),
    },
    Part {
        name: "Update",
        tip: "The layers' updates and drawing the world, on the main thread",
        time: |s| s.update,
        light: egui::Color32::from_rgb(0x2a, 0x78, 0xd6),
        dark: egui::Color32::from_rgb(0x39, 0x87, 0xe5),
    },
    Part {
        name: "Other",
        tip: "The rest of the main thread's frame: the OS's events, the gamepads, torn-off windows",
        time: Sample::other,
        light: egui::Color32::from_rgb(0xed, 0xa1, 0x00),
        dark: egui::Color32::from_rgb(0xc9, 0x85, 0x00),
    },
    Part {
        name: "Handoff",
        tip: "The main thread waiting for the render thread, the GPU and the display",
        time: |s| s.handoff,
        light: egui::Color32::from_rgb(0xc3, 0xc2, 0xb7),
        dark: egui::Color32::from_rgb(0x38, 0x38, 0x35),
    },
];

/// The render thread's time on the frame before, and the GPU's time on the frame two before.
///
/// The panel lists them. The graph doesn't stack them, because they overlap the main thread's
/// parts.
#[cfg(feature = "dev")]
const RENDERING: [(&str, &str, Time); 3] = [
    (
        "Render",
        "The render thread rendering the frame before, but its waits",
        |s| s.render,
    ),
    (
        "Render wait",
        "The render thread waiting for the GPU and the display",
        |s| s.wait,
    ),
    (
        "GPU",
        "The GPU's time on the frame's passes, two frames before",
        |s| s.gpu,
    ),
];

#[cfg(feature = "dev")]
const FRAME_TIP: &str = "The whole frame on the main thread, from its start to the next's";

#[cfg(feature = "dev")]
const LIMIT_TIP: &str = "The main thread waiting for the next frame to be due under the frame rate limit, or, in a \
     tool, for the tool to show the last; the graph leaves it empty";

#[cfg(feature = "dev")]
#[derive(Clone, Copy, Default)]
struct Total {
    sum: u64,
    max: u64,
}

#[cfg(feature = "dev")]
impl Total {
    fn add(&mut self, time: u64) {
        self.sum += time;
        self.max = self.max.max(time);
    }
}

#[cfg(feature = "dev")]
fn show(perf: &Perf, ui: &mut egui::Ui) {
    let Some(last) = perf.recent().next() else {
        ui.label("No frames measured yet");
        return;
    };
    // The text covers the last second, which is steadier than the last frame at high rates.
    // The graph shows each frame.
    let mut frames = 0;
    let mut frame = Total::default();
    let mut parts = [Total::default(); PARTS.len()];
    let mut limit = Total::default();
    let mut rendering = [Total::default(); RENDERING.len()];
    for sample in perf.recent() {
        if frame.sum >= 1_000_000_000 {
            break;
        }
        frames += 1;
        frame.add(sample.frame);
        for (total, part) in parts.iter_mut().zip(&PARTS) {
            total.add((part.time)(sample));
        }
        limit.add(sample.limit);
        for (total, (.., time)) in rendering.iter_mut().zip(&RENDERING) {
            total.add(time(sample));
        }
    }
    let mean_ms = frame.sum as f64 / frames as f64 / 1e6;
    ui.label(format!(
        "{mean_ms:.2} ms a frame, {:.0} fps, {}",
        1000.0 / mean_ms,
        draws_text(last)
    ));
    ui.add_space(4.0);
    graph(perf, ui);
    ui.add_space(4.0);
    parts_grid("performance parts")
        .striped(true)
        .show(ui, |ui| {
            row_name(ui, None, &format!("{frames} frames"))
                .on_hover_text("The frames of the last second");
            // Over the numbers' ends.
            for name in ["Mean", "Max"] {
                let right = egui::Layout::right_to_left(egui::Align::Center);
                ui.with_layout(right, |ui| ui.label(name));
            }
            ui.end_row();
            let row = |ui: &mut egui::Ui, color, (name, tip): (&str, &str), total: Total| {
                row_name(ui, color, name).on_hover_text(tip);
                ui.label(millis_text(total.sum as f64 / frames as f64));
                ui.label(millis_text(total.max as f64));
                ui.end_row();
            };
            row(ui, None, ("Frame", FRAME_TIP), frame);
            for (part, total) in PARTS.iter().zip(parts) {
                let color = part.color(ui.visuals());
                row(ui, Some(color), (part.name, part.tip), total);
            }
            // While frames are capped.
            if limit.max > 0 {
                row(ui, None, ("Limit", LIMIT_TIP), limit);
            }
            for (&(name, tip, _), total) in RENDERING.iter().zip(rendering) {
                row(ui, None, (name, tip), total);
            }
            // The parts of the last, over the last whole second.
            for stage in perf.stages.iter().filter(|stage| stage.last > 0) {
                row_name(ui, None, &format!("   {}", stage.name));
                ui.label(millis_text(stage.last as f64 / perf.last.gpu_frames as f64));
                ui.end_row();
            }
        });
}

/// Draws recent frames as bars, newest on the right, split into parts.
///
/// The graph's top is twice the frames' mean, so one long frame doesn't flatten the rest. Longer
/// frames are cut off under a text-colored line. The wait for the cap is left empty above a bar.
/// Hovering holds the graph still and shows the hovered frame's parts.
#[cfg(feature = "dev")]
fn graph(perf: &Perf, ui: &mut egui::Ui) {
    let size = egui::vec2(ui.available_width(), 64.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let bars = Bars::new(rect, ui.pixels_per_point());
    // Frames measured since the pointer came over are skipped, to hold the frames shown then.
    // They are skipped until the ring would overwrite the held frames (68 s at 240 fps).
    let held = if response.hovered() {
        ui.data_mut(|data| {
            let since = data.get_temp_mut_or_insert_with(response.id, || perf.measured);
            if (perf.measured - *since) as usize + bars.count > KEPT {
                *since = perf.measured;
            }
            (perf.measured - *since) as usize
        })
    } else {
        ui.data_mut(|data| data.remove::<u64>(response.id));
        0
    };
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);
    let frames = || perf.recent().skip(held).take(bars.count);
    let (count, sum) = frames().fold((0.0, 0.0), |(count, sum), sample| {
        (count + 1.0, sum + sample.frame as f32)
    });
    // At least a millisecond high.
    let top = (2.0 * sum / count).max(1e6);
    // One mesh, which egui doesn't anti-alias. Anti-aliasing would blur thin bars together.
    let mut mesh = egui::Mesh::default();
    for (i, sample) in frames().enumerate() {
        let mut bottom = rect.bottom();
        for part in &PARTS {
            let height = (part.time)(sample) as f32 / top * rect.height();
            let above = (bottom - height).max(rect.top());
            let bar = egui::Rect::from_x_y_ranges(bars.across(i), above..=bottom);
            mesh.add_colored_rect(bar, part.color(visuals));
            bottom = above;
        }
        if sample.frame as f32 > top {
            let cut = egui::Rect::from_x_y_ranges(bars.across(i), rect.top()..=rect.top() + 2.0);
            mesh.add_colored_rect(cut, visuals.strong_text_color());
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    // 60 and 30 fps.
    for line in [1e9 / 60.0, 1e9 / 30.0] {
        if line < top {
            let y = rect.bottom() - line / top * rect.height();
            painter.hline(rect.x_range(), y, (1.0, visuals.weak_text_color()));
        }
    }
    let paused = if response.hovered() { ", paused" } else { "" };
    // On a ground of its own, clear of the bars and the lines it may be over.
    let said = painter.layout_no_wrap(
        format!("{:.1} ms{paused}", top / 1e6),
        egui::FontId::monospace(10.0),
        visuals.text_color(),
    );
    let place = egui::Rect::from_min_size(rect.min, said.size() + egui::vec2(8.0, 4.0));
    painter.rect_filled(place, 0.0, visuals.extreme_bg_color);
    painter.galley(place.min + egui::vec2(4.0, 2.0), said, visuals.text_color());
    if let Some(i) = response.hover_pos().and_then(|pointer| bars.at(pointer.x))
        && let Some(sample) = frames().nth(i)
    {
        // Drawn on the panel's painter, because the graph's clip would cut the outline.
        let hovered = egui::Rect::from_x_y_ranges(bars.across(i), rect.y_range());
        let stroke = (1.0, visuals.strong_text_color());
        ui.painter()
            .rect_stroke(hovered, 0.0, stroke, egui::StrokeKind::Outside);
        response.on_hover_ui_at_pointer(|ui| frame_tooltip(ui, sample));
    }
}

/// The graph's bars, each at least one whole pixel wide.
///
/// The bars aren't anti-aliased, so a bar between pixels would change width as it scrolls, or
/// vanish.
#[cfg(feature = "dev")]
struct Bars {
    /// The newest bar's right edge, in points.
    right: f32,
    /// Bar width, in points.
    width: f32,
    count: usize,
}

#[cfg(feature = "dev")]
impl Bars {
    fn new(rect: egui::Rect, pixels_per_point: f32) -> Self {
        let pixels = (rect.width() * pixels_per_point).floor();
        let bar = (pixels / GRAPHED as f32).floor().max(1.0);
        Self {
            right: (rect.right() * pixels_per_point).floor() / pixels_per_point,
            width: bar / pixels_per_point,
            count: (pixels / bar) as usize,
        }
    }

    /// The `i`th newest bar's x range.
    fn across(&self, i: usize) -> std::ops::RangeInclusive<f32> {
        let right = self.right - i as f32 * self.width;
        right - self.width..=right
    }

    /// The bar at `x`, as the count of bars newer than it.
    fn at(&self, x: f32) -> Option<usize> {
        let i = ((self.right - x) / self.width).floor();
        (0.0..self.count as f32).contains(&i).then_some(i as usize)
    }
}

#[cfg(feature = "dev")]
fn draws_text(sample: &Sample) -> String {
    let Sample {
        draws,
        instances,
        triangles,
        ..
    } = sample;
    format!("{draws} draws of {instances} instances, {triangles} triangles")
}

#[cfg(feature = "dev")]
fn frame_tooltip(ui: &mut egui::Ui, sample: &Sample) {
    parts_grid("performance frame").show(ui, |ui| {
        let row = |ui: &mut egui::Ui, color, name: &str, time: u64| {
            row_name(ui, color, name);
            ui.label(millis_text(time as f64));
            ui.end_row();
        };
        row(ui, None, "Frame", sample.frame);
        for part in &PARTS {
            let color = part.color(ui.visuals());
            row(ui, Some(color), part.name, (part.time)(sample));
        }
        if sample.limit > 0 {
            row(ui, None, "Limit", sample.limit);
        }
        for (name, _, time) in &RENDERING {
            row(ui, None, name, time(sample));
        }
    });
    ui.label(draws_text(sample));
}

/// A grid of the parts' rows, with columns only as wide as their text, so that three fit the
/// narrow panel they're in. egui's are 40 points or more.
#[cfg(feature = "dev")]
fn parts_grid(id: &str) -> egui::Grid {
    egui::Grid::new(id)
        .min_col_width(0.0)
        .spacing(egui::vec2(8.0, 4.0))
}

/// Adds a row's first cell: a `color` square and the name.
///
/// Rows the graph doesn't stack have the square's room. Returns the name's label.
#[cfg(feature = "dev")]
fn row_name(ui: &mut egui::Ui, color: Option<egui::Color32>, name: &str) -> egui::Response {
    ui.horizontal(|ui| {
        let (square, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        if let Some(color) = color {
            ui.painter().rect_filled(square, 2.0, color);
        }
        ui.label(name)
    })
    .inner
}

/// `nanos` in milliseconds, to the microsecond.
///
/// Figure spaces, which are digit-wide, pad the missing digits before the point. A column then
/// lines up at the point and holds still.
#[cfg(feature = "dev")]
fn millis_text(nanos: f64) -> String {
    format!("{:\u{2007}>7.3} ms", nanos / 1e6)
}

#[cfg(test)]
mod tests {
    use gg_renderer::DrawCounts;

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn rendered(render: Duration, wait: Duration, drawn: DrawCounts, presented: bool) -> Rendered {
        Rendered {
            presented: Ok(presented),
            render,
            wait,
            publish: Duration::ZERO,
            drawn,
            gpu: None,
            stages: StageTimes::default(),
            adapted: None,
        }
    }

    /// Runs empty presented frames of `times` milliseconds, then ends.
    fn run(times: &[u64]) -> Perf {
        let mut perf = Perf::default();
        let mut dt = Duration::ZERO;
        let presented = rendered(Duration::ZERO, Duration::ZERO, DrawCounts::default(), true);
        for &time in times {
            perf.start_frame(dt);
            perf.ran(Duration::ZERO, Duration::ZERO, Duration::ZERO);
            perf.rendered(Duration::ZERO, Duration::ZERO, Some(&presented));
            dt = Duration::from_millis(time);
        }
        perf.finish(dt);
        perf
    }

    #[test]
    fn percentiles_are_nearest_rank_and_the_first_frame_is_apart() {
        // Exact ranks at 100 frames, then fractional ranks that round up at 101.
        for (count, ranks, mean) in [
            (100, [50.0, 95.0, 99.0], 50.5),
            (101, [51.0, 96.0, 100.0], 51.0),
        ] {
            let summary = run(&iter_first(1000, (1..=count).rev())).summary();
            assert_eq!(summary.first_frame, Some(1000.0));
            assert_eq!(summary.measured, count);
            assert_eq!(summary.percentile_frames, count as usize);
            let frame = summary.frame;
            assert_eq!([frame.p50, frame.p95, frame.p99], ranks.map(Some));
            assert_eq!(frame.max, Some(count as f64));
            assert_eq!(frame.mean, Some(mean));
        }
    }

    fn iter_first(first: u64, rest: impl IntoIterator<Item = u64>) -> Vec<u64> {
        std::iter::once(first).chain(rest).collect()
    }

    /// Frames that step a set time apart are measured as they took, not as their step.
    #[test]
    fn frames_measured_apart_from_their_step_count_what_they_took() {
        let mut perf = Perf::default();
        let presented = rendered(Duration::ZERO, Duration::ZERO, DrawCounts::default(), true);
        let step = Duration::from_micros(977);
        for took in [0, 4, 2, 3] {
            perf.measure_as(took * MS);
            perf.start_frame(step);
            perf.rendered(Duration::ZERO, Duration::ZERO, Some(&presented));
        }
        perf.finish(6 * MS);
        let summary = perf.summary();
        assert_eq!(summary.first_frame, Some(4.0));
        assert_eq!(
            (summary.frame.p50, summary.frame.max),
            (Some(3.0), Some(6.0))
        );
    }

    #[test]
    fn short_runs_have_what_they_measured() {
        let none = run(&[]).summary();
        assert_eq!(none.first_frame, None);
        assert_eq!(none.measured, 0);
        assert_eq!(none.frame, Stats::default());

        let one = run(&[5]).summary();
        assert_eq!(one.first_frame, Some(5.0));
        assert_eq!(one.measured, 0);
        assert_eq!(one.frame.p50, None);

        let two = run(&[5, 7]).summary();
        assert_eq!(two.measured, 1);
        assert_eq!((two.frame.p50, two.frame.p99), (Some(7.0), Some(7.0)));
    }

    #[test]
    fn pauses_and_frames_without_a_render_that_presented_go_unmeasured() {
        let mut perf = Perf::default();
        let present = |perf: &mut Perf, presented| {
            let drew = DrawCounts {
                draws: 1,
                instances: 1,
                triangles: 12,
            };
            let render = rendered(MS, Duration::ZERO, drew, presented);
            perf.rendered(Duration::ZERO, Duration::ZERO, Some(&render));
        };
        // The first frame has no render, so the next is the first measured.
        perf.start_frame(Duration::ZERO);
        perf.rendered(Duration::ZERO, Duration::ZERO, None);
        perf.start_frame(5 * MS);
        present(&mut perf, true);
        perf.start_frame(10 * MS);
        // A pause (window restored) drops the frame before it.
        present(&mut perf, true);
        perf.start_frame(Duration::ZERO);
        // A frame whose render presented nothing.
        present(&mut perf, false);
        perf.start_frame(30 * MS);
        present(&mut perf, true);
        perf.finish(20 * MS);
        let summary = perf.summary();
        assert_eq!(summary.first_frame, Some(10.0));
        assert_eq!(summary.measured, 1);
        assert_eq!(summary.frame.max, Some(20.0));
    }

    #[test]
    fn rendering_leaves_out_its_waits_and_the_ui_takes_tessellation() {
        let mut perf = Perf::default();
        let none = DrawCounts::default();
        let nothing = rendered(Duration::ZERO, Duration::ZERO, none, true);
        perf.start_frame(Duration::ZERO);
        perf.rendered(Duration::ZERO, Duration::ZERO, Some(&nothing));
        perf.start_frame(MS);
        perf.ran(MS, 2 * MS, 3 * MS);
        let drew = DrawCounts {
            draws: 7,
            instances: 900,
            triangles: 1800,
        };
        let render = Rendered {
            publish: 3 * MS,
            gpu: Some(8 * MS),
            stages: StageTimes::default(),
            ..rendered(10 * MS, 4 * MS, drew, true)
        };
        perf.rendered(MS, 5 * MS, Some(&render));
        perf.start_frame(30 * MS);

        // Waiting for the cap adds up across waits. A render shorter than its waits contributes
        // no rendering time.
        perf.ran(MS, MS, MS);
        let waits = rendered(MS, 4 * MS, none, true);
        perf.rendered(Duration::ZERO, MS, Some(&waits));
        perf.limited(5 * MS);
        perf.limited(7 * MS);
        perf.finish(17 * MS);

        let newest: Vec<Sample> = perf.recent().copied().collect();
        let ms = |ms: u64| ms * 1_000_000;
        assert_eq!(
            newest,
            [
                Sample {
                    frame: ms(17),
                    ticks: ms(1),
                    update: ms(1),
                    ui: ms(1),
                    handoff: ms(1),
                    limit: ms(12),
                    wait: ms(4),
                    ..Sample::default()
                },
                Sample {
                    frame: ms(30),
                    ticks: ms(1),
                    update: ms(2),
                    ui: ms(4),
                    handoff: ms(5),
                    limit: 0,
                    render: ms(6),
                    wait: ms(4),
                    publish: ms(3),
                    gpu: ms(8),
                    draws: 7,
                    instances: 900,
                    triangles: 1800,
                },
            ]
        );
        // Render parts overlap the main thread's. The cap takes its own share of the frame.
        assert_eq!(newest[0].other(), ms(1));
        assert_eq!(newest[1].other(), ms(18));
        let summary = perf.summary();
        let maxima = (summary.draws_max, summary.instances_max);
        assert_eq!((maxima, summary.triangles_max), ((7, 900), 1800));
        assert_eq!(
            (summary.limit.mean, summary.limit.max),
            (Some(6.0), Some(12.0))
        );
        assert_eq!(
            (summary.publish.mean, summary.publish.max),
            (Some(1.5), Some(3.0))
        );
    }

    /// The first frame and missing samples stay out of GPU statistics.
    #[test]
    fn gpu_times_cover_the_frames_they_came_back_for() {
        let mut perf = Perf::default();
        let none = DrawCounts::default();
        for gpu in [Some(20 * MS), None, Some(2 * MS), Some(4 * MS), None] {
            perf.start_frame(MS);
            let render = Rendered {
                gpu,
                ..rendered(Duration::ZERO, Duration::ZERO, none, true)
            };
            perf.rendered(Duration::ZERO, Duration::ZERO, Some(&render));
            assert_eq!(perf.last_gpu(), gpu);
        }
        perf.finish(MS);
        let summary = perf.summary();
        assert_eq!(summary.measured, 4);
        let gpu = summary.gpu;
        assert_eq!(
            (gpu.mean, gpu.max, gpu.p50),
            (Some(3.0), Some(4.0), Some(2.0))
        );
        assert_eq!(Perf::default().summary().gpu, Stats::default());
    }

    /// Each stage's time covers the frames whose GPU time came back, over the run and over the last
    /// whole second.
    #[test]
    fn gpu_stages_are_measured_over_the_run_and_the_last_second() {
        let mut perf = Perf::default();
        // The first frame isn't measured. Then a second of frames that soon draw shadows, one in two
        // timed, and a second of frames that draw none.
        for frame in 0..=20 {
            perf.start_frame(if frame == 0 { Duration::ZERO } else { 100 * MS });
            let mut stages = StageTimes::default();
            let timed = frame % 2 == 0;
            if timed {
                stages[0] = ("culling", MS);
                stages[1] = ("post", 2 * MS);
                if (3..=10).contains(&frame) {
                    stages[1] = ("shadows", 5 * MS);
                    stages[2] = ("post", 2 * MS);
                }
            }
            let render = Rendered {
                gpu: timed.then_some(6 * MS),
                stages,
                ..rendered(MS, Duration::ZERO, DrawCounts::default(), true)
            };
            perf.rendered(Duration::ZERO, Duration::ZERO, Some(&render));
            #[cfg(feature = "dev")]
            if frame == 12 {
                let second = perf.last_second().expect("a second of frames");
                let stages = second.gpu_stages.iter();
                let stages: Vec<_> = stages.map(|s| (s.stage.as_str(), s.ms)).collect();
                assert_eq!((second.frames, second.gpu_ms), (10, Some(6.0)));
                assert_eq!(second.frame_ms, 100.0);
                assert_eq!(stages, [("culling", 1.0), ("shadows", 4.0), ("post", 2.0)]);
            }
        }
        perf.finish(100 * MS);
        let stages = perf.summary().gpu_stages;
        assert_eq!(stages.as_deref(), Some("culling 1, shadows 2, post 2"));
        assert_eq!(run(&[1, 2]).summary().gpu_stages, None);
        #[cfg(feature = "dev")]
        assert_eq!(perf.last_second().expect("another").gpu_stages.len(), 2);
    }

    #[test]
    fn percentiles_cover_the_last_frames_kept_and_the_rest_the_whole_run() {
        // Ten long frames, then enough short ones to push them out of the percentiles.
        let times = iter_first(
            1,
            [1000; 10]
                .into_iter()
                .chain([2])
                .chain(std::iter::repeat_n(1, KEPT - 2))
                .chain([3]),
        );
        let perf = run(&times);
        let summary = perf.summary();
        assert_eq!(summary.measured, KEPT as u64 + 10);
        assert_eq!(summary.percentile_frames, KEPT);
        assert_eq!(summary.frame.p99, Some(1.0));
        assert_eq!(summary.frame.max, Some(1000.0));
        let mean = times[1..].iter().sum::<u64>() as f64 / (times.len() - 1) as f64;
        assert!((summary.frame.mean.expect("mean") - mean).abs() <= 0.0005);
        let expected = times.iter().rev().take(KEPT).map(|ms| ms * 1_000_000);
        assert!(perf.recent().map(|sample| sample.frame).eq(expected));
    }

    #[cfg(feature = "dev")]
    #[test]
    fn bars_are_whole_pixels_and_fill_the_graph() {
        let whole = |points: f32, ppp: f32| (points * ppp - (points * ppp).round()).abs() < 1e-3;
        // Fewer pixels than frames; 1.25 pixels a point; room for two-pixel bars.
        for (width, ppp) in [(100.0, 1.0), (300.0, 1.25), (575.0, 1.0)] {
            let rect = egui::Rect::from_min_size(egui::pos2(10.3, 0.0), egui::vec2(width, 64.0));
            let bars = Bars::new(rect, ppp);
            let pixels = (width * ppp).floor() as usize;
            let bar = (bars.width * ppp).round() as usize;
            assert!(whole(bars.width, ppp) && bar >= 1);
            assert!(whole(bars.right, ppp) && bars.right <= rect.right());
            assert!(bars.count * bar <= pixels && pixels < (bars.count + 1) * bar);
            assert!(bars.count >= GRAPHED.min(pixels));
            let oldest = bars.right - (bars.count as f32 - 0.5) * bars.width;
            for i in 0..bars.count {
                let across = bars.across(i);
                let center = bars.right - (i as f32 + 0.5) * bars.width;
                assert!(across.contains(&center));
                assert!(whole(*across.start(), ppp) && whole(*across.end(), ppp));
                assert_eq!(bars.at(center), Some(i));
            }
            assert_eq!(bars.at(bars.right + 0.1), None);
            assert_eq!(bars.at(oldest - bars.width), None);
        }
    }

    /// The graph and the positions of the labels painted in one pass.
    #[cfg(feature = "dev")]
    fn panel(
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
        draw: impl FnMut(&mut egui::Ui),
    ) -> (egui::Rect, std::collections::BTreeMap<String, egui::Rect>) {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            events,
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, draw);
        output.textures_delta.clear();
        let background = ctx.global_style().visuals.extreme_bg_color;
        let mut graph = None;
        let mut labels = std::collections::BTreeMap::new();
        for shape in crate::testing::painted(&output.shapes) {
            match shape {
                // The first: the graph's label has a ground of the same color, over it.
                egui::Shape::Rect(rect) if rect.fill == background => {
                    graph.get_or_insert(rect.rect);
                }
                egui::Shape::Text(text) => {
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    labels.insert(text.galley.text().to_owned(), rect);
                }
                _ => {}
            }
        }
        (graph.expect("the performance graph"), labels)
    }

    #[cfg(feature = "dev")]
    #[test]
    fn hovering_over_a_bar_holds_the_graph_and_shows_its_frame() {
        // The sixth newest frame has 42 draws. Two frames later its place holds 23.
        let mut perf = Perf::default();
        let frame = |perf: &mut Perf, draws| {
            let drew = DrawCounts {
                draws,
                instances: draws * 100,
                triangles: draws * 200,
            };
            perf.ran(Duration::ZERO, MS, MS);
            let render = rendered(2 * MS, MS, drew, true);
            perf.rendered(Duration::ZERO, Duration::ZERO, Some(&render));
            perf.start_frame(4 * MS);
        };
        perf.start_frame(Duration::ZERO);
        for i in 0..=20 {
            let draws = match i {
                15 => 42,
                17 => 23,
                _ => 1,
            };
            frame(&mut perf, draws);
        }
        let ctx = crate::egui_context();
        let pass = |perf: &Perf, time, events| panel(&ctx, time, events, |ui| show(perf, ui));
        let (graph, _) = pass(&perf, 0.0, vec![]);
        let bars = Bars::new(graph, ctx.pixels_per_point());
        let at = egui::pos2(bars.right - 5.5 * bars.width, graph.center().y);
        let hover = || vec![egui::Event::PointerMoved(at)];
        pass(&perf, 1.0, hover());
        frame(&mut perf, 1);
        pass(&perf, 2.0, vec![]);
        frame(&mut perf, 1);
        let (_, held) = pass(&perf, 3.0, vec![]);
        assert!(held.contains_key("8.0 ms, paused"));
        assert!(held.contains_key("42 draws of 4200 instances, 8400 triangles"));

        pass(
            &perf,
            4.0,
            vec![egui::Event::PointerMoved(egui::Pos2::ZERO)],
        );
        let (_, resumed) = pass(&perf, 4.5, vec![]);
        assert!(resumed.contains_key("8.0 ms"), "{resumed:?}");
        pass(&perf, 5.0, hover());
        pass(&perf, 6.0, vec![]);
        let (_, held) = pass(&perf, 7.0, vec![]);
        assert!(
            held.contains_key("23 draws of 2300 instances, 4600 triangles"),
            "{held:?}"
        );
    }

    #[cfg(feature = "dev")]
    #[test]
    fn the_top_line_averages_the_last_second() {
        // 2 ms frames then a 12 ms one. The last second is the newest 495 frames.
        let times = iter_first(1, std::iter::repeat_n(2, 1000).chain([12]));
        let perf = run(&times);
        let (_, labels) = panel(&crate::egui_context(), 0.0, vec![], |ui| show(&perf, ui));
        let line = "2.02 ms a frame, 495 fps, 0 draws of 0 instances, 0 triangles";
        // The mean and the maximum use figure spaces to line up at the point.
        for text in [
            line,
            "495 frames",
            "\u{2007}\u{2007}2.020 ms",
            "\u{2007}12.000 ms",
        ] {
            assert!(labels.contains_key(text), "{text} missing from {labels:?}");
        }
    }

    /// The panel shows the game's frames first and keeps each switch choice across frames.
    #[cfg(feature = "dev")]
    #[test]
    fn the_panel_shows_the_games_frames_first_and_the_apps_a_click_away() {
        let own = run(&iter_first(1, std::iter::repeat_n(2, 100)));
        let mut game = Perf::default();
        for number in 1..=100 {
            let times = Times {
                number,
                frame: 5_000_000,
                ticks: 400_000,
                update: 500_000,
                ui: 600_000,
                handoff: 700_000,
                limit: 800_000,
                render: 900_000,
                publish: 100_000,
                wait: 200_000,
                gpu: 300_000,
                draws: number,
                instances: 150,
                triangles: 300,
            };
            game.add_times(&times);
            assert_eq!(game.times(), Some(times));
        }
        let ctx = crate::egui_context();
        let pass = |time, events| {
            panel(&ctx, time, events, |ui| {
                contents(&own, "Editor", Some(&game), ui)
            })
            .1
        };
        let mut labels = pass(0.0, vec![]);
        let played = "5.00 ms a frame, 200 fps, 100 draws of 150 instances, 300 triangles";
        let editor = "2.00 ms a frame, 500 fps, 0 draws of 0 instances, 0 triangles";
        assert!(labels.contains_key(played));
        for (time, switch, line) in [(1.0, "Editor", editor), (3.0, "Game", played)] {
            let pos = labels[switch].center();
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            pass(
                time,
                vec![egui::Event::PointerMoved(pos), click(true), click(false)],
            );
            labels = pass(time + 1.0, vec![]);
            assert!(labels.contains_key(line), "{switch} shows {labels:?}");
            assert_eq!(labels.contains_key("Limit"), switch == "Game");
        }
    }
}
