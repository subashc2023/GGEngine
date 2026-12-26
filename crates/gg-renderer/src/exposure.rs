//! Exposure that adapts to what the game's view sees, as eyes adapt between sunlight and shade.
//!
//! Compute passes meter the view's light each frame from a histogram of its luminance
//! (`shaders/exposure.slang`). They run after antialiasing and before bloom. The frame two later
//! reads the result back as it begins, so no frame waits. On the CPU, that frame's exposure moves
//! from the last one's toward what the meter calls for, as [`AutoExposure`] says. Every reader
//! takes that exposure as a fixed one.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::libm::{exp2f, log2f};
use gg_core::{Result, label};
use gg_gpu::{BufferId, ComputePipeline, Device, Frame, Graph, ImageId, PassId};

pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/exposure.spv"));

/// The histogram's bins, the bins per stop, and the first bin's log2 luminance (2^-12 cd/m²):
/// `BINS`, `PER_STOP` and `LOWEST` in `shaders/exposure.slang`. Only the tests read the last two.
const BINS: u64 = 256;
#[cfg(test)]
const PER_STOP: f32 = 8.0;
#[cfg(test)]
const LOWEST: f32 = -12.0;

/// Pixels across and down per histogram workgroup: `GROUP` in `shaders/exposure.slang`.
const GROUP: u32 = 16;

/// The most frames whose meterings are taken at once while their light settles. A cut's takes some
/// 45, and light that a flickering lamp keeps changing never does.
const MOST_SETTLING: u64 = 64;

/// The names of the buffers frames read the meter back from: the game's view's and a tool's
/// viewport's. The two adapt separately: see
/// [`RenderData::from_viewport`](crate::RenderData::from_viewport).
pub(crate) const METERED: [&str; 2] = ["exposure metered", "exposure metered by a viewport"];

/// The stops between the EV100 a reflected-light meter calls for and the log2 of the luminance it
/// meters, in cd/m².
///
/// It's log2(100 / 12.5), for ISO 100 and K = 12.5, after Lagarde and de Rousiers (2014).
const METER: f32 = 3.0;

/// What lit shading multiplies light by at exposure value `ev100`.
///
/// It's 1 over the largest luminance that doesn't saturate a camera there, 1.2 × 2^EV100, like
/// Frostbite and Filament (Lagarde and de Rousiers, "Moving Frostbite to Physically Based
/// Rendering", 2014).
pub fn light_scale(ev100: f32) -> f32 {
    1.0 / (1.2 * exp2f(ev100))
}

/// The inverse of [`light_scale`].
fn exposure_value(scale: f32) -> f32 {
    -log2f(1.2 * scale)
}

/// What colors kept from a frame exposed at `then` are multiplied by to match a frame exposed at
/// `now`.
///
/// The colors kept are antialiasing's history, reflections' colors and the fog's volume. The factor
/// is `now` over `then`, or 1 where that isn't positive and finite.
pub(crate) fn rescale(now: f32, then: f32) -> f32 {
    Some(now / then)
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(1.0)
}

/// How the game's view's exposure adapts to what it sees, given to
/// [`RenderData::auto_exposure`](crate::RenderData::auto_exposure).
///
/// Each frame meters the view's light like Unreal's histogram: 2^-12 cd/m² (darker than
/// starlight) to 2^20, in eighths of a stop. It leaves out what's darker, black included. The
/// meter takes the mean log2 luminance of the pixels between two percentiles. A reflected-light
/// meter of ISO 100 and K = 12.5 calls for an exposure value of log2(luminance × 100 / 12.5). The
/// exposure moves toward that, less the compensation and kept between `min` and `max`, at its own
/// speeds up and down. Unlit things (sprites, text, unlit materials and particles, clear color) show
/// their colors at any exposure and are excluded from metering.
///
/// It takes each metering at once until the view's models have streamed and its bounced light has
/// settled, at most 64 frames: from its first frame, and again from a cut
/// ([`RenderData::cut`](crate::RenderData::cut)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoExposure {
    /// The lowest EV100 it adapts to. What calls for lower shows darker. 0 by default, about a
    /// street at night, so a moonlit world shows as dark as it is.
    pub min: f32,
    /// The highest EV100 it adapts to. What calls for higher shows brighter. 18 by default, past
    /// snow in sunlight.
    pub max: f32,
    /// Stops brighter than the meter calls for, like a camera's exposure compensation. 1 is twice
    /// as bright, -1 half. 0 by default.
    pub compensation: f32,
    /// How fast the exposure value rises toward a brighter view's, in stops a second. 3 by default,
    /// like Unreal's, because eyes adapt to light within seconds.
    pub speed_up: f32,
    /// How fast it falls toward a darker view's. 1 by default, like Unreal's, because eyes adapt to
    /// dark slower.
    pub speed_down: f32,
    /// The luminance percentile, as a fraction, below which pixels aren't metered. 0.1 by default,
    /// which leaves out the darkest tenth, like Unreal.
    pub low_percentile: f32,
    /// The percentile above which pixels aren't metered. 0.9 by default.
    pub high_percentile: f32,
}

impl Default for AutoExposure {
    fn default() -> Self {
        Self {
            min: 0.0,
            max: 18.0,
            compensation: 0.0,
            speed_up: 3.0,
            speed_down: 1.0,
            low_percentile: 0.1,
            high_percentile: 0.9,
        }
    }
}

impl AutoExposure {
    /// Returns it as the renderer adapts by it.
    ///
    /// - Fields except the speeds are finite, or else the default's.
    /// - `max` is at least `min`.
    /// - The speeds are at least 0, and an infinite one moves at once.
    /// - The percentiles are within 0..1, the high at least the low.
    fn bounded(self) -> Self {
        let base = Self::default();
        let finite = |value: f32, or: f32| if value.is_finite() { value } else { or };
        let min = finite(self.min, base.min);
        let low_percentile = finite(self.low_percentile, base.low_percentile).clamp(0.0, 1.0);
        let high_percentile = finite(self.high_percentile, base.high_percentile);
        Self {
            min,
            max: finite(self.max, base.max).max(min),
            compensation: finite(self.compensation, base.compensation),
            // `max` takes the number where the other is NaN.
            speed_up: self.speed_up.max(0.0),
            speed_down: self.speed_down.max(0.0),
            low_percentile,
            high_percentile: high_percentile.clamp(low_percentile, 1.0),
        }
    }

    /// `ev100` kept between `min` and `max`, or `min` for NaN.
    fn clamped(&self, ev100: f32) -> f32 {
        if ev100.is_nan() {
            return self.min;
        }
        ev100.clamp(self.min, self.max)
    }

    /// The exposure value the meter calls for, before the compensation, for a metered mean log2
    /// luminance `metered`.
    ///
    /// It's kept within the bounds plus the compensation. So less the compensation, it's within
    /// the bounds.
    fn called(&self, metered: f32) -> f32 {
        let compensation = self.compensation;
        (metered + METER).clamp(self.min + compensation, self.max + compensation)
    }

    /// What's shown of `called`: less the compensation, within the bounds.
    fn shown(&self, called: f32) -> f32 {
        self.clamped(called - self.compensation)
    }
}

/// `Push` in `shaders/exposure.slang`, field for field, for every pass.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct ExposurePush {
    bins: u64,
    metered: u64,
    size: [u32; 2],
    colors: u32,
    unexposed: f32,
    low: f32,
    high: f32,
    lit: u32,
    unused: u32,
}

const _: () = {
    assert!(offset_of!(ExposurePush, bins) == 0);
    assert!(offset_of!(ExposurePush, metered) == 8);
    assert!(offset_of!(ExposurePush, size) == 16);
    assert!(offset_of!(ExposurePush, colors) == 24);
    assert!(offset_of!(ExposurePush, unexposed) == 28);
    assert!(offset_of!(ExposurePush, low) == 32);
    assert!(offset_of!(ExposurePush, high) == 36);
    assert!(offset_of!(ExposurePush, lit) == 40);
    assert!(offset_of!(ExposurePush, unused) == 44);
    assert!(size_of::<ExposurePush>() == 48);
    assert!(size_of::<ExposurePush>() <= 128);
};

/// Meters the view: a pipeline per pass.
pub(crate) struct ExposurePass {
    clear: ComputePipeline,
    histogram: ComputePipeline,
    average: ComputePipeline,
}

/// A frame's metering in its graph.
///
/// It holds the view's colors, lit-pixel mask and size, the histogram and result buffers, and the
/// passes. The passes clear the histogram, count lit pixels into it, average it and read that back.
pub(crate) struct Plan {
    colors: ImageId,
    lit: ImageId,
    size: [u32; 2],
    bins: BufferId,
    metered: BufferId,
    clear: PassId,
    histogram: PassId,
    average: PassId,
    read: PassId,
}

impl ExposurePass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(Self {
            clear: pipeline("exposure clear", c"clear_main")?,
            histogram: pipeline("exposure histogram", c"histogram_main")?,
            average: pipeline("exposure average", c"average_main")?,
        })
    }

    /// Declares in `graph` the metering of `colors` gated by `lit`, and the readback.
    ///
    /// [`Frame::buffer_read`] gives the readback by [`METERED`]'s name for the game's view, or for
    /// a tool's viewport if `from_viewport`.
    pub(crate) fn plan(
        graph: &mut Graph,
        colors: ImageId,
        lit: ImageId,
        size: [u32; 2],
        from_viewport: bool,
    ) -> Plan {
        // Three uint32 words per bin: pixel count, then 64-bit fractional sum (low, high).
        let bins = graph.buffer("exposure histogram", BINS * 12);
        let metered = graph.buffer(METERED[usize::from(from_viewport)], 8);
        let clear = (graph.compute(label!("exposure clear")).write_buffer(bins)).add();
        let histogram = (graph.compute(label!("exposure histogram")))
            .sample(colors)
            .sample(lit)
            .write_buffer(bins)
            .add();
        let average = (graph.compute(label!("exposure average")))
            .read_buffer(bins)
            .write_buffer(metered)
            .add();
        let read = graph.read_back(label!("read exposure"), metered);
        Plan {
            colors,
            lit,
            size,
            bins,
            metered,
            clear,
            histogram,
            average,
            read,
        }
    }

    /// Records `plan`'s metering of a frame whose lit shading multiplied light by `scale`, between
    /// `auto_exposure`'s percentiles.
    pub(crate) fn record(
        &self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        scale: f32,
        auto_exposure: &AutoExposure,
    ) -> Result<()> {
        let auto_exposure = auto_exposure.bounded();
        let push = |pass: &gg_gpu::Compute<'_, '_>, colors, lit| ExposurePush {
            bins: pass.address(plan.bins),
            metered: 0,
            size: plan.size,
            colors,
            unexposed: 1.0 / scale,
            low: auto_exposure.low_percentile,
            high: auto_exposure.high_percentile,
            lit,
            unused: 0,
        };
        let mut pass = frame.compute(plan.clear);
        pass.set_pipeline(&self.clear);
        pass.push_constants(bytemuck::bytes_of(&push(&pass, 0, 0)));
        pass.dispatch([1, 1, 1]);
        drop(pass);
        let mut pass = frame.compute(plan.histogram);
        let colors = pass.sampled(plan.colors);
        let lit = pass.sampled(plan.lit);
        pass.set_pipeline(&self.histogram);
        pass.push_constants(bytemuck::bytes_of(&push(&pass, colors, lit)));
        let [width, height] = plan.size;
        pass.dispatch([width.div_ceil(GROUP), height.div_ceil(GROUP), 1]);
        drop(pass);
        let mut pass = frame.compute(plan.average);
        let averaged = ExposurePush {
            metered: pass.address(plan.metered),
            ..push(&pass, 0, 0)
        };
        pass.set_pipeline(&self.average);
        pass.push_constants(bytemuck::bytes_of(&averaged));
        pass.dispatch([1, 1, 1]);
        drop(pass);
        frame.read_back(plan.read)
    }
}

/// A readback by [`METERED`]: the metering frame's number, and its mean log2 luminance, if it
/// metered any of the view.
pub(crate) fn metered((frame, read): (u64, &[u8])) -> Option<(u64, f32)> {
    let (words, _) = read.as_chunks::<4>();
    let [mean, counted] = *words.first_chunk::<2>()?;
    let [mean, counted] = [mean, counted].map(f32::from_ne_bytes);
    (counted > 0.0).then_some((frame, mean))
}

/// Adapts an exposure from frame to frame.
///
/// Only the CPU reads the bounds, compensation and speeds. They aren't kept but read each frame,
/// so changing them leaves out no metering.
#[derive(Debug, Default)]
pub(crate) struct Adapting {
    percentiles: Option<[f32; 2]>,
    /// The first frame whose metering counts.
    since: u64,
    /// The last metering that counts: its frame, and its mean.
    metered: Option<(u64, f32)>,
    fresh: bool,
    /// The first frame from `since` on lit by settled light, once one was. Meterings are taken at
    /// once until one of it or a later frame has been.
    settled: Option<u64>,
    taken: bool,
    called: f32,
    time: f32,
    /// The exposure value called for that adapting starts from, in place of the scale's, until it
    /// starts.
    from: Option<f32>,
}

impl Adapting {
    /// The exposure value called for, before the compensation, while it adapts.
    pub(crate) fn adapted(&self) -> Option<f32> {
        self.percentiles.map(|_| self.called)
    }

    /// What lit shading takes light by at the exposure adapted so far, within `auto_exposure`'s
    /// bounds and less its compensation. `None` before it adapts.
    pub(crate) fn scale(&self, auto_exposure: Option<AutoExposure>) -> Option<f32> {
        let (called, auto_exposure) = (self.adapted()?, auto_exposure?.bounded());
        Some(light_scale(auto_exposure.shown(called)))
    }

    /// Has it adapt anew from exposure value `called`, before the compensation.
    pub(crate) fn adapt_from(&mut self, called: f32) {
        *self = Self {
            time: self.time,
            from: Some(called),
            ..Self::default()
        };
    }

    /// Takes frame `frame`'s mean, if adapting and the frame metered by the current percentiles.
    pub(crate) fn meter(&mut self, frame: u64, mean: f32) {
        if self.percentiles.is_some() && frame >= self.since {
            self.metered = Some((frame, mean));
            self.fresh = true;
        }
    }

    /// What lit shading multiplies light by in frame `number`, at `time` seconds: `scale`, unless
    /// `auto_exposure` adapts it. `cut` says whether the view cut to this frame's, and `settling`
    /// whether the last frame's models were streaming or its bounced light settling.
    ///
    /// When it adapts, the exposure value called for, before the compensation, moves toward the
    /// last mean's. It moves by at most a speed's stops a second, and never past the last mean's.
    /// It shows less the compensation, within the bounds. It starts at `scale`'s value, or at
    /// [`adapt_from`](Self::adapt_from)'s. It takes means metered by its percentiles at once until
    /// it has taken one of settled light, also after they change, and after a cut. A room's first
    /// frame after a cut has none of its bounced light, and moving on from there would take seconds.
    /// Until the first of them it moves toward the last mean of those before, but a cut's hold.
    pub(crate) fn step(
        &mut self,
        auto_exposure: Option<AutoExposure>,
        scale: f32,
        number: u64,
        time: f32,
        cut: bool,
        settling: bool,
    ) -> f32 {
        // A NaN's max is the number, 0.
        let dt = (time - self.time).max(0.0);
        self.time = time;
        let Some(auto_exposure) = auto_exposure.map(AutoExposure::bounded) else {
            *self = Self {
                time,
                from: self.from,
                ..Self::default()
            };
            return scale;
        };
        let compensation = auto_exposure.compensation;
        let percentiles = [auto_exposure.low_percentile, auto_exposure.high_percentile];
        if cut && self.percentiles.is_some() {
            self.adapt_from(self.called);
        }
        match self.percentiles {
            None => {
                let from = self.from.unwrap_or(exposure_value(scale) + compensation);
                *self = Self {
                    percentiles: Some(percentiles),
                    since: number,
                    called: from,
                    time,
                    ..Self::default()
                };
            }
            Some(before) if before != percentiles => {
                self.percentiles = Some(percentiles);
                self.since = number;
                self.fresh = false;
                self.settled = None;
                self.taken = false;
            }
            Some(_) => {
                let waits = settling && number <= self.since + MOST_SETTLING;
                if self.settled.is_none() && !waits && number > self.since {
                    self.settled = Some(number - 1);
                }
            }
        }
        if let Some((frame, mean)) = self.metered {
            let target = auto_exposure.called(mean);
            self.called = if self.fresh && !self.taken {
                self.fresh = false;
                self.taken = self.settled.is_some_and(|settled| frame >= settled);
                target
            } else {
                // No time moves nothing, where an infinite speed times 0 would be NaN.
                let reach = |speed: f32| if dt > 0.0 { speed * dt } else { 0.0 };
                let (down, up) = (
                    reach(auto_exposure.speed_down),
                    reach(auto_exposure.speed_up),
                );
                self.called + (target - self.called).clamp(-down, up)
            };
        }
        light_scale(auto_exposure.shown(self.called))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log2 luminance in the middle of bin `bin`.
    fn middle(bin: u32) -> f32 {
        LOWEST + (bin as f32 + 0.5) / PER_STOP
    }

    /// An auto exposure that moves 2 stops a second up and 1 down, between -4 and 20.
    const WIDE: AutoExposure = AutoExposure {
        min: -4.0,
        max: 20.0,
        compensation: 0.0,
        speed_up: 2.0,
        speed_down: 1.0,
        low_percentile: 0.1,
        high_percentile: 0.9,
    };

    /// The exposure values `adapting` shades frames at under `auto_exposure`, from frame `number`,
    /// a tenth of a second apart from `time`. `metered[i]` is what frame `number + i - 2` metered,
    /// if anything.
    fn shown(
        adapting: &mut Adapting,
        auto_exposure: Option<AutoExposure>,
        number: u64,
        time: f32,
        metered: &[Option<f32>],
    ) -> Vec<f32> {
        let frames: Vec<_> = metered.iter().map(|&mean| (auto_exposure, mean)).collect();
        shown_each(adapting, number, time, &frames)
    }

    /// Like [`shown`], with each frame under its own auto exposure. `frames[i]` is its auto
    /// exposure and what frame `number + i - 2` metered, if anything.
    fn shown_each(
        adapting: &mut Adapting,
        number: u64,
        time: f32,
        frames: &[(Option<AutoExposure>, Option<f32>)],
    ) -> Vec<f32> {
        (frames.iter().enumerate())
            .map(|(i, &(auto_exposure, metered))| {
                let frame = number + i as u64;
                if let Some(mean) = metered {
                    adapting.meter(frame - 2, mean);
                }
                let at = time + 0.1 * i as f32;
                let scale = light_scale(15.0);
                exposure_value(adapting.step(auto_exposure, scale, frame, at, false, false))
            })
            .collect()
    }

    fn assert_near(got: &[f32], want: &[f32]) {
        assert_eq!(got.len(), want.len(), "{got:?} against {want:?}");
        let near = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4);
        assert!(near, "{got:?} against {want:?}");
    }

    /// gg-engine's environment tests check the scale's steps.
    #[test]
    fn an_exposure_value_comes_back_from_its_scale() {
        for ev100 in [-6.0, 0.0, 7.5, 15.0, 22.0] {
            assert!((exposure_value(light_scale(ev100)) - ev100).abs() < 1e-5);
        }
    }

    /// log2(L × 100 / 12.5): 15 for a mean luminance of 4,096, a sunny day's.
    #[test]
    fn the_meter_calls_for_its_luminance_less_the_compensation_within_bounds() {
        let settled =
            |auto_exposure: AutoExposure, mean| auto_exposure.shown(auto_exposure.called(mean));
        assert_eq!(settled(WIDE, 12.0), 15.0);
        let brighter = AutoExposure {
            compensation: 1.5,
            ..WIDE
        };
        assert_eq!(brighter.called(12.0), 15.0);
        assert_eq!(settled(brighter, 12.0), 13.5);
        assert_eq!(settled(WIDE, 30.0), 20.0);
        assert_eq!(settled(WIDE, -20.0), -4.0);
        assert_eq!(settled(brighter, -5.0), -3.5);
        assert_eq!(settled(brighter, -6.0), -4.0);
        assert_eq!(brighter.called(-20.0), -2.5);
    }

    /// Adapting anew from an exposure value, frames shade at it until the first metering, not at
    /// the given exposure. A frame that doesn't adapt keeps it for the first that does.
    #[test]
    fn exposure_adapted_from_a_value_starts_there() {
        let mut adapting = Adapting::default();
        adapting.adapt_from(9.0);
        assert_eq!(adapting.adapted(), None, "nothing adapts yet");
        // The given exposure is 15. Frame 4 has 2's, a luminance of 2^7, for 10.
        let frames = [
            (None, None),
            (Some(WIDE), None),
            (Some(WIDE), None),
            (Some(WIDE), Some(7.0)),
        ];
        let got = shown_each(&mut adapting, 1, 0.0, &frames);
        assert_near(&got, &[15.0, 9.0, 9.0, 10.0]);
        assert_eq!(adapting.adapted(), Some(10.0));
        let scale = |auto_exposure| adapting.scale(auto_exposure).map(exposure_value);
        assert_near(&[scale(Some(WIDE)).expect("it adapts")], &[10.0]);
        assert_eq!(scale(None), None, "a frame that doesn't adapt");
    }

    /// Until the first metering, frames shade at the given exposure within the bounds. After it,
    /// down is slower than up, and never past the target.
    #[test]
    fn exposure_jumps_to_its_first_metering_then_moves_at_its_speeds() {
        let mut adapting = Adapting::default();
        let narrow = AutoExposure { max: 12.0, ..WIDE };
        // Frames 1 and 2 have nothing metered back; 3 has 1's, a luminance of 2^7, for 10.
        let got = shown(
            &mut adapting,
            Some(narrow),
            1,
            0.0,
            &[None, None, Some(7.0)],
        );
        assert_near(&got, &[12.0, 12.0, 10.0]);
        // A darker view, for 6: down a tenth of a stop a frame, 1 a second.
        let got = shown(&mut adapting, Some(narrow), 4, 0.3, &[Some(3.0); 3]);
        assert_near(&got, &[9.9, 9.8, 9.7]);
        // A brighter one, for 11: up two tenths a frame, to it and no further.
        let got = shown(&mut adapting, Some(narrow), 7, 0.6, &[Some(8.0); 9]);
        let want = [9.9, 10.1, 10.3, 10.5, 10.7, 10.9, 11.0, 11.0, 11.0];
        assert_near(&got, &want);
        // A frame that metered nothing, or whose metering didn't come back, keeps the target.
        let got = shown(
            &mut adapting,
            Some(narrow),
            16,
            1.5,
            &[Some(3.0), None, None],
        );
        assert_near(&got, &[10.9, 10.8, 10.7]);
        // Time that stands still, or goes back, moves nothing.
        let got = shown(&mut adapting, Some(narrow), 19, 0.0, &[Some(3.0)]);
        assert_near(&got, &[10.7]);
        let got = shown(&mut adapting, Some(narrow), 20, 0.0, &[Some(3.0)]);
        assert_near(&got, &[10.7]);
    }

    /// The bounds, compensation and speeds take effect the frame they change, even when they change
    /// every frame, like a script easing the compensation. The compensation shifts what's shown at
    /// once, and the called-for exposure moves at its speed. A `min` raised past what's shown holds
    /// it there at once.
    #[test]
    fn fields_the_cpu_alone_reads_apply_at_once_and_keep_it_adapting() {
        let mut adapting = Adapting::default();
        let got = shown(&mut adapting, Some(WIDE), 1, 0.0, &[None, None, Some(7.0)]);
        assert_near(&got, &[15.0, 15.0, 10.0]);
        // A darker view, for 6, while the compensation rises a tenth of a stop each frame.
        let eased: Vec<_> = (1..=6)
            .map(|i| {
                let compensation = 0.1 * i as f32;
                (
                    Some(AutoExposure {
                        compensation,
                        ..WIDE
                    }),
                    Some(3.0),
                )
            })
            .collect();
        let got = shown_each(&mut adapting, 4, 0.3, &eased);
        assert_near(&got, &[9.8, 9.6, 9.4, 9.2, 9.0, 8.8]);
        let raised = AutoExposure {
            min: 9.5,
            compensation: 0.6,
            ..WIDE
        };
        let got = shown(&mut adapting, Some(raised), 10, 0.9, &[Some(3.0); 2]);
        assert_near(&got, &[9.5, 9.5]);
    }

    /// Earlier frames' meterings are left out, and meanwhile the exposure moves on toward the last.
    /// Turned off, the exposure is the given one. Turned on again, it starts afresh.
    #[test]
    fn changed_percentiles_wait_for_a_metering_by_them() {
        let mut adapting = Adapting::default();
        let got = shown(&mut adapting, Some(WIDE), 1, 0.0, &[None, None, Some(7.0)]);
        assert_near(&got, &[15.0, 15.0, 10.0]);
        let got = shown(&mut adapting, Some(WIDE), 4, 0.3, &[Some(3.0); 2]);
        assert_near(&got, &[9.9, 9.8]);
        let narrower = AutoExposure {
            low_percentile: 0.3,
            ..WIDE
        };
        // Frame 7 brings frame 5's metering, from before the change at 6, for 4; frame 8 brings
        // 6's, for 8.
        let metered = [Some(3.0), Some(1.0), Some(5.0), Some(5.0)];
        let got = shown(&mut adapting, Some(narrower), 6, 0.5, &metered);
        assert_near(&got, &[9.7, 9.6, 8.0, 8.0]);
        let got = shown(&mut adapting, None, 10, 0.9, &[Some(5.0)]);
        assert_near(&got, &[15.0]);
        let metered = [Some(5.0), Some(5.0), Some(5.0)];
        let got = shown(&mut adapting, Some(WIDE), 11, 1.0, &metered);
        assert_near(&got, &[15.0, 15.0, 8.0]);
    }

    /// A cut holds the exposure for the two frames that no metering of the new view has come back
    /// for, then takes each metering at once while bounced light settles, and one of settled light.
    /// From there it moves at its speeds. Light that never settles counts as settled after
    /// [`MOST_SETTLING`] frames.
    #[test]
    fn a_cut_takes_meterings_at_once_until_light_settles() {
        let scale = light_scale(15.0);
        let mut adapting = Adapting::default();
        // Sunlight, settled at 15. Then a cut at frame 4 to a room whose light fills up until frame
        // 7's, for 5, 6, 7 and 8, and goes on to 7.
        let bright = shown(&mut adapting, Some(WIDE), 1, 0.0, &[None, None, Some(12.0)]);
        assert_near(&bright, &[15.0; 3]);
        let mut frame = |number: u64, mean: f32, cut, settling| {
            adapting.meter(number - 2, mean);
            let time = 0.1 * (number - 1) as f32;
            exposure_value(adapting.step(Some(WIDE), scale, number, time, cut, settling))
        };
        let got = [
            frame(4, 12.0, true, false),
            frame(5, 12.0, false, true),
            frame(6, 2.0, false, true),
            frame(7, 3.0, false, true),
            frame(8, 4.0, false, false),
            frame(9, 5.0, false, false),
            frame(10, 4.0, false, false),
        ];
        assert_near(&got, &[15.0, 15.0, 5.0, 6.0, 7.0, 8.0, 7.9]);
        // Another cut, to light that never settles.
        frame(11, 4.0, true, false);
        frame(12, 4.0, false, true);
        let last = 11 + MOST_SETTLING;
        for number in 13..=last + 2 {
            let mean = (number % 2) as f32;
            assert_near(&[frame(number, mean, false, true)], &[mean + METER]);
        }
        let slowed = frame(last + 3, 12.0, false, true);
        assert!(slowed < 5.0, "{slowed} after light counts as settled");
    }

    /// NaN and infinite fields take the default's. A `max` below `min` is `min`, and negative
    /// speeds are 0. Percentiles stay within 0..1, the high at least the low. An infinite speed
    /// jumps at once.
    #[test]
    fn bounds_keep_an_auto_exposure_adapting() {
        let wild = AutoExposure {
            min: f32::NAN,
            max: -3.0,
            compensation: f32::INFINITY,
            speed_up: -1.0,
            speed_down: f32::NAN,
            low_percentile: 1.5,
            high_percentile: 0.2,
        };
        let bounded = AutoExposure {
            min: 0.0,
            max: 0.0,
            compensation: 0.0,
            speed_up: 0.0,
            speed_down: 0.0,
            low_percentile: 1.0,
            high_percentile: 1.0,
        };
        assert_eq!(wild.bounded(), bounded);
        let instant = AutoExposure {
            speed_up: f32::INFINITY,
            speed_down: f32::INFINITY,
            ..WIDE
        };
        let mut adapting = Adapting::default();
        let metered = [None, None, Some(7.0), Some(1.0), Some(1.0)];
        let got = shown(&mut adapting, Some(instant), 1, 0.0, &metered);
        assert_near(&got, &[15.0, 15.0, 10.0, 4.0, 4.0]);
        // At a speed of 0 nothing moves after the first.
        let still = AutoExposure {
            speed_up: 0.0,
            speed_down: 0.0,
            ..WIDE
        };
        let got = shown(&mut Adapting::default(), Some(still), 1, 0.0, &metered);
        assert_near(&got, &[15.0, 15.0, 10.0, 10.0, 10.0]);
    }

    /// A frame that metered no pixels, or read none, gives nothing.
    #[test]
    fn a_metering_reads_back_as_its_mean_if_it_counted_any() {
        let bytes = |mean: f32, counted: f32| [mean, counted].map(f32::to_ne_bytes).concat();
        assert_eq!(
            metered((3, &bytes(middle(120), 512.0))),
            Some((3, middle(120)))
        );
        assert_eq!(metered((3, &bytes(0.0, 0.0))), None);
        assert_eq!(metered((3, &[])), None);
        assert_eq!(middle(0), -12.0 + 1.0 / 16.0);
    }
}
