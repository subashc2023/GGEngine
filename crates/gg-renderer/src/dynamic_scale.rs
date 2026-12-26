//! Keeps frames to their time by drawing the view smaller while the GPU takes too long
//! ([`RenderData::frame_time`](crate::RenderData::frame_time)).
//!
//! Much of a view's cost goes with its pixels. So a frame's GPU time says about what scale would keep to
//! it, and at the least scale the frames take as long as they take. What passes keep over frames
//! outlives a change of scale: their images are as big as the most the view is drawn at (`Viewing::most`
//! in `frame.rs`).

use std::time::{Duration, Instant};

/// Scales are multiples of this, or the most or least.
const STEP: f32 = 0.05;

/// The least scale, as a share of the most and in all: what temporal antialiasing still draws sharp
/// edges from.
const LEAST_SHARE: f32 = 2.0 / 3.0;
const LEAST: f32 = 0.5;

/// The frames a scale is timed over. The middle one's GPU time counts, so a hitch's doesn't.
const TIMED: usize = 15;

/// Frames that the GPU has yet to time as one begins: its time is of the frame this many before.
const BEHIND: u64 = 3;

/// The share of its time that a frame may take the GPU before the view is drawn smaller, and the share
/// that a new scale aims at.
const MOST_TAKEN: f32 = 0.95;
const AIMED: f32 = 0.85;

/// How much later than their time frames may come, as a share of it. A display's own frames are never
/// that much apart from its rate.
///
/// Their mean counts. Under vertical sync, most frames that take the GPU a little too long still come a
/// refresh apart, and a few two: at 60 a second the middle one is late only from 25 ms on.
const LATE: f32 = 1.02;

/// How many times its time a frame that does much besides its view has to take the GPU to count.
///
/// What it does besides may take it past its time, as probes do after a cut: 14 ms in Sponza became 17
/// to 20. A view as slow as this is too slow without it, as Bistro at 30 ms, which became 45 to 56.
const BURSTING: f32 = 1.5;

/// How many timings in a row have to leave room before the view is drawn larger, where it's sure to
/// keep to its time, and where it may not: a second and two at 60 frames a second.
///
/// Up to three quarters of a frame's time doesn't go with its pixels, as in Sponza at a scale of 0.5 of
/// a Retina screen. So a step that may not keep to the time often does, and is tried. Each that didn't
/// doubles the wait for the next, up to a minute's.
const SURE: u32 = 4;
const TRIED: u32 = 8;
const TRIED_LONGEST: u32 = 256;

/// The scale that a view's frames keep to their time at.
#[derive(Debug, Default)]
pub(crate) struct DynamicScale {
    /// The most it may be drawn at, and the scale it's drawn at now.
    most: f32,
    scale: f32,
    /// The last frames that drew the view, by number, the scale they drew at, and whether they did much
    /// besides.
    drew: [(u64, f32, bool); BEHIND as usize],
    /// When the last frame began.
    began: Option<Instant>,
    /// Milliseconds that frames at this scale took the GPU, and those from each one's beginning to the
    /// next's, of the first `timed`.
    took: [f32; TIMED],
    apart: [f32; TIMED],
    timed: usize,
    /// How many timings in a row left room for a larger scale, and how many that takes where the scale
    /// may be too large.
    roomy: u32,
    wait: u32,
    /// Timings since the view was last drawn larger, if it hasn't been drawn smaller since.
    since: u32,
}

impl DynamicScale {
    /// Starts over at the most, as for a view that keeps to no time.
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }

    /// The scale it's drawn at, `most` at most, by the frames before.
    pub(crate) fn last(&self, most: f32) -> f32 {
        if self.most == most { self.scale } else { most }
    }

    /// The scale that frame `number` draws the view at, `most` at most, for frames to take `target`.
    ///
    /// It begins at `now`, and `gpu` is the GPU time of the frame [`BEHIND`] before it, if known.
    /// `bursts` is whether the frame before did much that those after won't, so that its time says
    /// little of the scale ([`BURSTING`]).
    pub(crate) fn next(
        &mut self,
        number: u64,
        most: f32,
        target: Duration,
        gpu: Option<Duration>,
        now: Instant,
        bursts: bool,
    ) -> f32 {
        if self.most != most {
            self.forget();
            (self.most, self.scale) = (most, most);
            (self.wait, self.since) = (TRIED, u32::MAX);
        }
        let began = self.began.replace(now);
        let apart = began.map(|began| millis(now.saturating_duration_since(began)));
        self.drew[BEHIND as usize - 1].2 = bursts;
        let timed = (self.drew.iter()).find(|&&(drew, ..)| drew + BEHIND == number);
        if let (Some(&(_, scale, burst)), Some(apart), Some(gpu)) = (timed, apart, gpu)
            && scale == self.scale
            && (!(burst || bursts) || millis(gpu) > BURSTING * millis(target))
        {
            self.took[self.timed] = millis(gpu);
            self.apart[self.timed] = apart;
            self.timed += 1;
        }
        if self.timed == TIMED {
            self.timed = 0;
            let scale = self.fitting(millis(target));
            if scale != self.scale {
                (self.scale, self.roomy) = (scale, 0);
            }
        }
        self.drew.rotate_left(1);
        self.drew[BEHIND as usize - 1] = (number, self.scale, false);
        self.scale
    }

    /// The scale that suits the frames just timed, for them to take `target` milliseconds.
    fn fitting(&mut self, target: f32) -> f32 {
        self.took.sort_unstable_by(f32::total_cmp);
        let took = self.took[TIMED / 2];
        let apart = self.apart.iter().sum::<f32>() / TIMED as f32;
        // As if all of the time went with the pixels. A part doesn't, so a smaller scale may not do
        // and the next timing takes it further, and a larger one is sure to.
        let fits = self.scale * (AIMED * target / took.max(1.0e-3)).sqrt();
        let least = (self.most * LEAST_SHARE).max(LEAST).min(self.most);
        self.since = self.since.saturating_add(1);
        // A GPU with little to do may slow its clock. So frames that come in time take no less for long
        // GPU times.
        if took > MOST_TAKEN * target && apart > LATE * target {
            if self.since < TRIED {
                self.wait = (2 * self.wait).min(TRIED_LONGEST);
            }
            (self.roomy, self.since) = (0, u32::MAX);
            return stepped(fits.min(self.scale - STEP)).clamp(least, self.scale);
        }
        if self.since == TRIED {
            self.wait = TRIED;
        }
        if took > AIMED * target || self.scale == self.most {
            self.roomy = 0;
            return self.scale;
        }
        self.roomy += 1;
        let (sure, tried) = (stepped(fits), stepped(self.scale + STEP));
        let larger = if self.roomy >= SURE && sure > self.scale {
            sure
        } else if self.roomy >= self.wait {
            tried
        } else {
            return self.scale;
        };
        self.since = 0;
        larger.min(self.most)
    }
}

/// The multiple of [`STEP`] at `scale` or next below it.
fn stepped(scale: f32) -> f32 {
    (scale / STEP + 1.0e-3).floor() * STEP
}

fn millis(time: Duration) -> f32 {
    time.as_secs_f32() * 1.0e3
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Duration = Duration::from_micros(16_667);

    /// Frames of a view, each `fixed` milliseconds and `by_pixels` more at a scale of 1, on a display that
    /// shows one every `shown` milliseconds at most, or at once.
    struct Frames {
        held: DynamicScale,
        number: u64,
        now: Instant,
        took: Vec<f32>,
        shown: f32,
        /// What each frame takes the GPU besides, which is none of the view's, and whether the last did.
        burst: f32,
        bursts: bool,
        /// When the GPU finished the last frame, and when the display showed the two before the next,
        /// in milliseconds.
        done: f64,
        displayed: [f64; 2],
    }

    impl Frames {
        fn new(shown: f32) -> Self {
            Self {
                held: DynamicScale::default(),
                number: 0,
                now: Instant::now(),
                took: Vec::new(),
                shown,
                burst: 0.0,
                bursts: false,
                done: 0.0,
                displayed: [0.0; 2],
            }
        }

        /// The scales that `frames` more frames draw at, `most` at most.
        fn run(&mut self, frames: usize, most: f32, fixed: f32, by_pixels: f32) -> Vec<f32> {
            (0..frames)
                .map(|_| {
                    self.number += 1;
                    let known = self.took.len().checked_sub(BEHIND as usize);
                    let gpu = known.map(|at| Duration::from_secs_f32(self.took[at] / 1.0e3));
                    let (bursts, now) = (self.bursts, self.now);
                    let scale = (self.held).next(self.number, most, TARGET, gpu, now, bursts);
                    self.bursts = self.burst > 0.0;
                    let took = fixed + by_pixels * scale * scale + self.burst;
                    self.took.push(took);
                    let apart = self.apart(took);
                    self.now += Duration::from_secs_f64(apart / 1.0e3);
                    scale
                })
                .collect()
        }

        /// How long after the last a frame that takes the GPU `took` comes, in milliseconds. Of a
        /// swapchain's three images, the GPU draws into one while another waits for the display.
        fn apart(&mut self, took: f32) -> f64 {
            if self.shown == 0.0 {
                return f64::from(took);
            }
            let [before, last] = self.displayed;
            let refresh = f64::from(self.shown);
            self.done = self.done.max(before) + f64::from(took);
            let refreshes = (self.done / refresh)
                .ceil()
                .max((last / refresh).round() + 1.0);
            self.displayed = [last, refreshes * refresh];
            self.displayed[1] - last
        }
    }

    fn changes(scales: &[f32]) -> usize {
        scales.windows(2).filter(|pair| pair[0] != pair[1]).count()
    }

    /// A view that takes too long is drawn at the largest scale that keeps to the time, or the least,
    /// within a second, and stays there. It's back at the most once the view is light again.
    #[test]
    fn a_heavy_view_is_drawn_smaller_until_its_light_again() {
        for (most, fixed, by_pixels, settles) in [
            (0.75, 6.0, 20.0, 0.65),
            (0.75, 15.0, 41.0, 0.5),
            (1.0, 3.0, 20.0, 0.75),
            (1.0, 10.0, 60.0, 2.0 / 3.0),
            // At a scale of the player's own below the least, it stays.
            (0.4, 20.0, 60.0, 0.4),
        ] {
            let mut frames = Frames::new(0.0);
            let scales = frames.run(300, most, fixed, by_pixels);
            assert_eq!(scales[0], most);
            let last = scales[60];
            assert!((last - settles).abs() < 1.0e-3, "{last}, not {settles}");
            assert!(
                scales[60..].iter().all(|&scale| scale == last),
                "{scales:?}"
            );
            let light = frames.run(300, most, 2.0, 4.0);
            assert_eq!(light[299], most);
            assert!(
                light[..40].iter().all(|&scale| scale == last),
                "not at once"
            );
        }
    }

    /// Frames that take the GPU a little too long are late a few at a time on a display, and the view is
    /// drawn smaller for them too.
    #[test]
    fn a_view_that_misses_a_few_refreshes_is_drawn_smaller() {
        for shown in [0.0, 16.68, 8.34] {
            for took in [17.5, 19.0, 21.0, 24.0] {
                let mut frames = Frames::new(shown);
                let scales = frames.run(120, 0.75, 4.0, (took - 4.0) / 0.75 / 0.75);
                let last = scales[119];
                assert!(last < 0.75, "{took} ms, shown every {shown}: {last}");
            }
        }
    }

    /// A view whose frames come in time keeps its scale, however long the GPU takes over them, and so
    /// does one whose frames wait for the CPU.
    #[test]
    fn frames_in_time_and_frames_the_cpu_holds_up_stay_sharp() {
        let mut shown = Frames::new(16.68);
        assert_eq!(changes(&shown.run(300, 0.75, 16.2, 0.1)), 0);
        let mut late = Frames::new(30.0);
        assert_eq!(changes(&late.run(300, 0.75, 6.0, 8.0)), 0);
    }

    /// Whatever part of a view's time goes with its pixels, and on displays of 60 and 120 frames a
    /// second and without waiting for one, no view changes back and forth more than once in a minute.
    /// One that was heavy ends as sharp as its time lets it.
    #[test]
    fn no_view_changes_back_and_forth() {
        const MINUTE: usize = 60 * 60;
        for shown in [0.0, 16.68, 8.34] {
            for (fixed, by_pixels) in (0..8).flat_map(|a| (0..15).map(move |b| (a, b))) {
                let (fixed, by_pixels) = (3.0 * fixed as f32, 4.0 * by_pixels as f32);
                let what = format!("{fixed} and {by_pixels} ms, shown every {shown}");
                let mut frames = Frames::new(shown);
                assert!(
                    changes(&frames.run(100, 0.75, fixed, by_pixels)) <= 3,
                    "{what}"
                );
                frames.run(100, 0.75, 40.0, 40.0);
                let scales = frames.run(4 * MINUTE, 0.75, fixed, by_pixels);
                let last = &scales[3 * MINUTE..];
                assert!(changes(last) <= 2, "{what}: {} changes", changes(last));
                let scale = last.iter().copied().fold(1.0, f32::min);
                let sharper = (scale + STEP).min(0.75);
                let took = fixed + by_pixels * sharper * sharper;
                assert!(scale == 0.75 || took > 14.0, "{what}: {scale}");
            }
        }
    }

    /// Frames that didn't draw the view say nothing of it.
    #[test]
    fn frames_that_drew_no_view_arent_counted() {
        let mut held = DynamicScale::default();
        let mut now = Instant::now();
        let slow = Some(Duration::from_millis(40));
        // Every fourth frame, as if those between showed a kept view.
        for number in (1..200).map(|frame| frame * 4) {
            now += Duration::from_millis(40);
            assert_eq!(held.next(number, 0.75, TARGET, slow, now, false), 0.75);
        }
    }

    /// A view that keeps to its time stays sharp through a burst of work that isn't its own, as probes'
    /// after a cut, and through what follows. One that misses it by little is drawn smaller within a second
    /// of the burst's end, and one that misses it by far while it lasts.
    #[test]
    fn a_burst_isnt_taken_for_the_cost_of_pixels() {
        for shown in [0.0, 16.68, 8.34] {
            for before in 0..20 {
                let mut light = Frames::new(shown);
                // 16.1 ms, just in time.
                light.run(100 + before, 0.75, 6.0, 18.0);
                light.burst = 6.0;
                assert_eq!(changes(&light.run(50, 0.75, 6.0, 18.0)), 0);
                light.burst = 0.0;
                assert_eq!(changes(&light.run(300, 0.75, 6.0, 18.0)), 0, "{before}");
            }
            let mut heavy = Frames::new(shown);
            heavy.burst = 2.0;
            assert_eq!(heavy.run(50, 0.75, 6.0, 30.0)[49], 0.75);
            heavy.burst = 0.0;
            assert!(heavy.run(60, 0.75, 6.0, 30.0)[59] < 0.75);
            let mut heaviest = Frames::new(shown);
            heaviest.burst = 15.0;
            assert!(heaviest.run(50, 0.75, 6.0, 45.0)[49] < 0.75);
        }
    }
}
