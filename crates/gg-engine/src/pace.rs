//! When a frame reads its input: as late as it can and still show on time.
//!
//! Left to run as far ahead as they can, the main thread, the render thread and the GPU each hold
//! a frame while the display shows another. So a picture shows input about four frames old. Where
//! both threads' work is short beside a frame, that line of frames gains nothing. The main thread
//! then rests before it reads the next frame's input ([`Pace::hands`]), until:
//!
//! - The render thread has rendered the frame handed over.
//! - The GPU has finished the frame before that one, and the display has let go of an image
//!   ([`Renderer::await_next`](gg_renderer::Renderer::await_next)).
//! - What the GPU has left of the frame handed over is about the time both threads take.
//!
//! Then the picture shows input one to two frames old, at the same rate. On an M5 Max, the GPU
//! finished Sponza's frames of 25 ms 101 ms after their input was read, and 29 ms with the rest.
//!
//! Where the threads' work fills most of a frame, frames don't rest, because the threads must then
//! work side by side.

use std::time::{Duration, Instant};

use crate::render_thread::Rendered;

/// Frames rest once the threads' work has taken less than this part of a frame...
const SHORT: f64 = 0.6;
/// ...for this many frames in a row.
const SHORT_FRAMES: u32 = 30;
/// They stop once it has taken more than this part of a frame...
const LONG: f64 = 0.85;
/// ...for this many frames in a row.
const LONG_FRAMES: u32 = 4;

/// The frames whose times foretell the next frame's.
const KEPT: usize = 8;
/// What a frame started late keeps for what's foretold wrong: a part of the GPU's time, and more.
const SPARE: (f64, Duration) = (0.05, Duration::from_millis(1));

/// Decides whether frames rest, and for how long.
#[derive(Debug, Default)]
pub(crate) struct Pace {
    /// Whether frames may rest. An embedded run's don't, because each waits for the GPU and for
    /// its client already. Nor do those that a step spaces, whose times aren't what they took.
    pub(crate) may_rest: bool,
    rests: bool,
    /// How many frames in a row, to the latest, said to do the other thing.
    against: u32,
    /// When the frame under way started, and was handed over.
    started: Option<Instant>,
    handed: Option<Instant>,
    /// How long the frame under way waited for the renderer.
    waited: Duration,
    frame: Took,
    /// The threads' and the GPU's times of the last frames, in no order.
    cpu: [Duration; KEPT],
    gpu: [Duration; KEPT],
    next: usize,
}

/// What a frame took, without waits.
#[derive(Clone, Copy, Debug, Default)]
struct Took {
    /// From the last frame's start to this one's. Zero after a pause.
    period: Duration,
    /// The main thread, before it handed the frame over.
    before: Duration,
    /// The main thread, after it handed over the last frame, such as while its ticks ended.
    after: Duration,
    /// The render thread, on the last frame.
    render: Duration,
    /// The GPU, on the last frame whose time came back. Zero if none did.
    gpu: Duration,
}

impl Pace {
    /// Notes that a frame starts, `period` after the last.
    pub(crate) fn starts(&mut self, period: Duration) {
        self.started = Some(Instant::now());
        self.waited = Duration::ZERO;
        self.frame.period = period;
    }

    /// Notes that the frame waited `waited` for the renderer, which came back with `rendered`.
    pub(crate) fn took_back(&mut self, waited: Duration, rendered: Option<&Rendered>) {
        self.waited += waited;
        if let Some(rendered) = rendered {
            self.frame.render = rendered.render.saturating_sub(rendered.wait);
            self.frame.gpu = rendered.gpu.unwrap_or_default();
        }
    }

    /// Notes that the frame is handed over. Returns how long after the GPU finishes the frame
    /// before it the next is to start, or `None` for the next to start at once.
    pub(crate) fn hands(&mut self) -> Option<Duration> {
        let now = Instant::now();
        self.handed = Some(now);
        let took = self.started.map_or(Duration::ZERO, |started| now - started);
        self.frame.before = took.saturating_sub(self.waited);
        if !self.may_rest {
            return None;
        }
        self.decide()
    }

    /// Notes that the main thread is done with the frame. Returns whether it's to rest.
    pub(crate) fn ends(&mut self) -> bool {
        self.frame.after = (self.handed).map_or(Duration::ZERO, |handed| handed.elapsed());
        self.rests
    }

    /// What [`hands`](Self::hands) returns, by the frame's times.
    fn decide(&mut self) -> Option<Duration> {
        let Took {
            period,
            before,
            after,
            render,
            gpu,
        } = self.frame;
        // While frames rest, the render thread works after the main thread, beside its end.
        let work = before + render.max(after);
        if !period.is_zero() {
            let part = work.as_secs_f64() / period.as_secs_f64();
            let (against, enough) = match self.rests {
                true => (part > LONG, LONG_FRAMES),
                false => (part < SHORT, SHORT_FRAMES),
            };
            self.against = if against { self.against + 1 } else { 0 };
            if self.against >= enough {
                self.against = 0;
                self.rests = !self.rests;
            }
        }
        self.cpu[self.next] = before + render;
        self.gpu[self.next] = gpu;
        self.next = (self.next + 1) % KEPT;
        self.rests.then(|| {
            let cpu = self.cpu.iter().max().copied().unwrap_or_default();
            let gpu = self.gpu.iter().min().copied().unwrap_or_default();
            gpu.mul_f64(1.0 - SPARE.0).saturating_sub(cpu + SPARE.1)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run's frames, in milliseconds, by the times each part takes.
    struct Model {
        /// The main thread's, the render thread's and the GPU's time on a frame.
        main: f64,
        render: f64,
        gpu: f64,
        /// Between a display's refreshes, for frames that wait for them.
        refresh: Option<f64>,
    }

    impl Model {
        /// Runs `frames` frames as `pace` says. Returns the last 200's mean time from start to
        /// start, and from reading input to the GPU's end, or to showing where frames wait for the
        /// display.
        fn run(&self, pace: &mut Pace, frames: usize) -> (f64, f64) {
            let ms = |ms: f64| Duration::from_secs_f64(ms / 1e3);
            let (mut started, mut finished, mut shown) = (vec![], Vec::<f64>::new(), vec![]);
            // When the main thread is free, when the render thread hands the renderer back, and
            // what the frame before it was told.
            let (mut free, mut back, mut rest) = (0.0_f64, 0.0_f64, None::<Duration>);
            for frame in 0..frames {
                // An image is free once the frame two before shows, of the swapchain's three.
                let image = |shown: &[f64]| match self.refresh {
                    Some(_) if frame >= 3 => shown[frame - 2],
                    _ => 0.0,
                };
                let slot = if frame >= 2 { finished[frame - 2] } else { 0.0 };
                if let Some(late) = rest {
                    let waits = slot > back;
                    free = free.max(back).max(slot).max(image(&shown));
                    if waits {
                        free = free.max(slot + late.as_secs_f64() * 1e3);
                    }
                }
                let start = free;
                let period = started.last().map_or(0.0, |last| start - last);
                started.push(start);
                let handed = (start + self.main).max(back);
                pace.frame = Took {
                    period: ms(period),
                    before: ms(self.main),
                    after: Duration::ZERO,
                    render: ms(self.render),
                    gpu: ms(self.gpu),
                };
                rest = pace.may_rest.then(|| pace.decide()).flatten();
                free = handed;
                back = handed.max(slot).max(image(&shown)) + self.render;
                let end = back.max(finished.last().copied().unwrap_or(0.0)) + self.gpu;
                finished.push(end);
                if let Some(refresh) = self.refresh {
                    let next = (end / refresh).floor() * refresh + refresh;
                    let last = shown.last().map_or(0.0, |last| last + refresh);
                    shown.push(next.max(last));
                }
            }
            let ends = if self.refresh.is_some() {
                &shown
            } else {
                &finished
            };
            let last = frames - 200..frames;
            let old: f64 = last.clone().map(|i| ends[i] - started[i]).sum();
            let time = started[frames - 1] - started[frames - 201];
            (time / 200.0, old / 200.0)
        }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.02 * b
    }

    /// Where the GPU or the display is the limit, a picture shows input 1.4 frames or 2 refreshes
    /// old, from 4, at the same rate.
    #[test]
    fn frames_read_their_input_late_at_the_same_rate() {
        for (gpu, refresh, old, late) in [
            (24.0, None, 95.0, 29.0),
            (8.0, None, 30.5, 11.0),
            // Lighter than a refresh, then heavier.
            (5.0, Some(8.333), 32.8, 16.7),
            (24.0, Some(8.333), 95.0, 34.0),
        ] {
            let model = Model {
                main: 0.5,
                render: 1.0,
                gpu,
                refresh,
            };
            let [(rate, first), (rested, then)] = [false, true].map(|may_rest| {
                let mut pace = Pace {
                    may_rest,
                    ..Pace::default()
                };
                model.run(&mut pace, 1000)
            });
            assert!(near(first, old), "{gpu}: {first}");
            assert!(then < late, "{gpu}: {then}");
            assert!(near(rate, gpu.max(refresh.unwrap_or(0.0))), "{gpu}: {rate}");
            assert!(near(rested, rate), "{gpu}: {rested} from {rate}");
        }
    }

    /// Where both threads' work fills a frame, they work side by side, and the rate stays the
    /// longest part's. Frames that rested stop once it does.
    #[test]
    fn frames_with_long_work_on_both_threads_do_not_rest() {
        let model = |main, render| Model {
            main,
            render,
            gpu: 6.0,
            refresh: None,
        };
        let mut pace = Pace {
            may_rest: true,
            ..Pace::default()
        };
        let (rate, _) = model(4.0, 4.0).run(&mut pace, 1000);
        assert!(near(rate, 6.0) && !pace.rests, "{rate}");
        model(1.0, 1.0).run(&mut pace, 1000);
        assert!(pace.rests);
        let (rate, _) = model(4.0, 5.0).run(&mut pace, 1000);
        assert!(near(rate, 6.0) && !pace.rests, "{rate}");
    }

    /// Frames go on resting where one now and then is long, and stop once several in a row are.
    #[test]
    fn only_long_frames_in_a_row_end_the_rest() {
        let mut pace = Pace::default();
        let frame = |pace: &mut Pace, work: u64| {
            pace.frame = Took {
                period: Duration::from_millis(16),
                before: Duration::from_millis(work),
                ..Took::default()
            };
            pace.decide()
        };
        for _ in 0..SHORT_FRAMES {
            frame(&mut pace, 1);
        }
        for i in 0..100 {
            assert!(frame(&mut pace, if i % 5 == 0 { 40 } else { 1 }).is_some());
        }
        for _ in 0..LONG_FRAMES {
            frame(&mut pace, 40);
        }
        assert_eq!(frame(&mut pace, 40), None);
    }
}
