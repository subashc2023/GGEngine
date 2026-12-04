//! Sounds painted: brush strokes over a sound's spectrogram, made sound again by Griffin-Lim.
//! Development builds only.
//!
//! A stroke raises or lowers the level under its brush in the frames of a short-time Fourier
//! transform: [`N`] samples a frame, a quarter of a frame apart, Hann-windowed.
//!
//! - Bins under no brush keep their values, so the sound away from the strokes stays as it was,
//!   within rounding.
//! - Bins under one get the level painted, with phases fast Griffin-Lim finds (Perraudin, Balazs
//!   and Søndergaard, 2013): [`ITERATIONS`] rounds of making the frames a signal, taking its
//!   frames again and setting the levels painted.
//! - Its cost grows with the strokes' length in time, not the sound's.
//!
//! The result is alike everywhere: math through libm, starting phases from each bin's number, and
//! frames spread over threads whose order changes nothing.

use std::panic;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use gg_core::math::libm::{atan2f, cosf, floor, log2f, powf, sinf, sqrtf};
use kira::Frame;

use super::spectrogram::{DecodedSound, Fft};

/// Samples a frame of the transform takes: 43 ms at 48 kHz, as the spectrogram's whole sound.
const N: usize = 2048;

/// Samples between frames.
const HOP: usize = N / 4;

/// The frames that overlap a sample.
const COVER: i64 = (N / HOP) as i64;

/// Hann's squares summed over the frames that overlap a sample, a quarter of a frame apart:
/// the same at every sample, so a frame's samples need no other weighting.
const OVERLAP: f32 = 1.5;

/// Rounds of Griffin-Lim, and how far each round carries on as the last moved (the paper's
/// alpha).
const ITERATIONS: usize = 32;
const MOMENTUM: f32 = 0.99;

/// Half a bin's spectrum: bins 0 to N / 2.
const BINS: usize = N / 2 + 1;

/// A brush: its size and what it does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoundBrush {
    /// Half its width in seconds, and half its height in octaves. Its middle half paints fully,
    /// and its edge fades out.
    pub seconds: f64,
    pub octaves: f32,
    /// The level painted, in dBFS, as a spectrogram reads it: a full-scale sine's peak is 0. An
    /// eraser ignores it.
    pub level_db: f32,
    /// Lowers the level under it, to silence at its middle, instead of raising it.
    pub erase: bool,
}

/// A stroke of a brush through points of time and frequency.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundStroke {
    pub brush: SoundBrush,
    /// Where it went, in order: seconds from the sound's start, and Hz.
    pub points: Vec<(f64, f32)>,
}

impl DecodedSound {
    /// The sound with `strokes` painted over its spectrogram in order, the same length and rate.
    ///
    /// A stroke raises each bin under its brush to the brush's level, or erases it. Parts of
    /// strokes beyond the sound paint nothing. A sound alike in both channels stays so.
    pub fn painted(&self, strokes: &[SoundStroke]) -> DecodedSound {
        let frames = &self.data.frames;
        let rate = self.data.sample_rate;
        let Some(changed) = changed_frames(strokes, rate, frames.len()) else {
            return self.clone();
        };
        let channel = |left: bool| -> Vec<f32> {
            let pick = |frame: &Frame| if left { frame.left } else { frame.right };
            frames.iter().map(pick).collect()
        };
        let mono = frames.iter().all(|frame| frame.left == frame.right);
        let painting = Painting::new(strokes, rate, changed);
        let left = painting.paint(&channel(true));
        let right = if mono {
            left.clone()
        } else {
            painting.paint(&channel(false))
        };
        let mut painted = self.clone();
        painted.data.frames = (left.into_iter().zip(right))
            .map(|(left, right)| Frame { left, right })
            .collect();
        painted
    }
}

/// The frames whose window a stroke's brush reaches within the sound of `len` samples, first and
/// last, if any. Frame `k` is centered on sample `k * HOP`.
fn changed_frames(strokes: &[SoundStroke], rate: u32, len: usize) -> Option<[i64; 2]> {
    let rate = f64::from(rate);
    let reach = strokes
        .iter()
        .filter(|stroke| sized(stroke))
        .filter_map(|stroke| {
            let times = stroke.points.iter().map(|&(seconds, _)| seconds);
            let first = times.clone().reduce(f64::min)? - stroke.brush.seconds;
            let last = times.reduce(f64::max)? + stroke.brush.seconds;
            Some([first, last])
        });
    let [first, last] = reach.reduce(|[a, b], [c, d]| [a.min(c), b.max(d)])?;
    let [first, last] = [first * rate, last * rate].map(|at| at.clamp(0.0, len as f64));
    if last <= first {
        return None;
    }
    let [half, hop] = [N / 2, HOP].map(|samples| samples as f64);
    // The first frame ending after `first`, and the last starting before `last`.
    let from = floor((first - half) / hop) as i64 + 1;
    let to = -(floor(-(last + half) / hop) as i64) - 1;
    (from <= to).then_some([from, to])
}

/// Strokes over frames of the transform, ready to paint a channel.
struct Painting<'a> {
    strokes: &'a [SoundStroke],
    rate: f32,
    /// The frames strokes reach, first and last.
    changed: [i64; 2],
    fft: Fft,
}

/// A bin's value, complex as `(re, im)`.
type Bin = (f32, f32);

impl<'a> Painting<'a> {
    fn new(strokes: &'a [SoundStroke], rate: u32, changed: [i64; 2]) -> Self {
        Self {
            strokes,
            rate: rate as f32,
            changed,
            fft: Fft::new(N),
        }
    }

    /// The frames strokes reach.
    fn count(&self) -> usize {
        (self.changed[1] - self.changed[0] + 1) as usize
    }

    /// The first sample of the span the changed frames cover, which may be before the sound.
    fn start(&self) -> i64 {
        self.changed[0] * HOP as i64 - (N / 2) as i64
    }

    /// `samples` painted.
    fn paint(&self, samples: &[f32]) -> Vec<f32> {
        let count = self.count();
        let start = self.start();
        let span = (count - 1) * HOP + N;
        let inside = |at: usize| {
            usize::try_from(start + at as i64)
                .ok()
                .filter(|&at| at < samples.len())
        };
        let x: Vec<f32> = (0..span)
            .map(|at| inside(at).map_or(0.0, |at| samples[at]))
            .collect();
        // What the frames beside the changed ones add, as they were: each sample of a frame,
        // windowed twice, as its transform and inverse give it back.
        let mut base = vec![0.0; span];
        for frame in (1..COVER).flat_map(|k| [self.changed[0] - k, self.changed[1] + k]) {
            let offset = (frame - self.changed[0]) * HOP as i64;
            for (at, &window) in self.fft.hann.iter().enumerate() {
                if let Ok(at) = usize::try_from(offset + at as i64)
                    && at < span
                {
                    base[at] += x[at] * window * window / OVERLAP;
                }
            }
        }
        let original = each(count, |frame| self.analyzed(&x, frame));
        let targets = each(count, |frame| self.target(frame, &original[frame]));
        // Each changed bin starts at its original phase, or where there was silence, at one that
        // turns as a sine at the bin's frequency would, offset by the bin's number.
        let start_phase = |frame: usize, bin: usize, value: Bin| {
            if value.0 != 0.0 || value.1 != 0.0 {
                atan2f(value.1, value.0)
            } else {
                let golden = (bin as f32 * 0.618_034).fract();
                let turns = ((bin * frame) % 4) as f32;
                core::f32::consts::TAU * golden + core::f32::consts::FRAC_PI_2 * turns
            }
        };
        let mut previous: Vec<Vec<Bin>> = (0..count)
            .map(|frame| {
                (0..BINS)
                    .map(|bin| match targets[frame][bin] {
                        Some(level) => {
                            let phase = start_phase(frame, bin, original[frame][bin]);
                            (level * cosf(phase), level * sinf(phase))
                        }
                        None => original[frame][bin],
                    })
                    .collect()
            })
            .collect();
        let mut carried = previous.clone();
        for _ in 0..ITERATIONS {
            let signal = self.synthesized(&base, &carried, samples.len());
            let projected = each(count, |frame| {
                let analyzed = self.analyzed(&signal, frame);
                (0..BINS)
                    .map(|bin| match targets[frame][bin] {
                        Some(level) => {
                            let (re, im) = analyzed[bin];
                            let size = sqrtf(re * re + im * im);
                            if size > 0.0 {
                                (re * level / size, im * level / size)
                            } else {
                                let (re, im) = carried[frame][bin];
                                let size = sqrtf(re * re + im * im).max(f32::MIN_POSITIVE);
                                (re * level / size, im * level / size)
                            }
                        }
                        None => original[frame][bin],
                    })
                    .collect::<Vec<Bin>>()
            });
            for ((carry, now), before) in carried.iter_mut().zip(&projected).zip(&previous) {
                for ((carry, &now), &before) in carry.iter_mut().zip(now).zip(before) {
                    *carry = (
                        now.0 + MOMENTUM * (now.0 - before.0),
                        now.1 + MOMENTUM * (now.1 - before.1),
                    );
                }
            }
            previous = projected;
        }
        let signal = self.synthesized(&base, &previous, samples.len());
        let mut painted = samples.to_vec();
        for (at, value) in signal.into_iter().enumerate() {
            if let Some(at) = inside(at) {
                painted[at] = value;
            }
        }
        painted
    }

    /// Changed frame `frame`'s half spectrum, of the span's samples `x`.
    fn analyzed(&self, x: &[f32], frame: usize) -> Vec<Bin> {
        let from = frame * HOP;
        let mut values: Vec<Bin> = (x[from..from + N].iter().zip(&self.fft.hann))
            .map(|(&sample, &window)| (sample * window, 0.0))
            .collect();
        self.fft.transform(&mut values);
        values.truncate(BINS);
        values
    }

    /// The span's samples the changed frames `frames` and the frames beside them make, where the
    /// sound of `len` samples has them, and silence before and after it.
    fn synthesized(&self, base: &[f32], frames: &[Vec<Bin>], len: usize) -> Vec<f32> {
        let windowed = each(frames.len(), |frame| {
            // The whole spectrum, its upper half mirrored, conjugated for an inverse transform.
            let half = &frames[frame];
            let mut values: Vec<Bin> = (0..N)
                .map(|bin| {
                    if bin < BINS {
                        (half[bin].0, -half[bin].1)
                    } else {
                        half[N - bin]
                    }
                })
                .collect();
            self.fft.transform(&mut values);
            let scale = 1.0 / (N as f32 * OVERLAP);
            (values.iter().zip(&self.fft.hann))
                .map(|(&(re, _), &window)| re * window * scale)
                .collect::<Vec<f32>>()
        });
        let mut signal = base.to_vec();
        for (frame, samples) in windowed.iter().enumerate() {
            for (to, &sample) in signal[frame * HOP..].iter_mut().zip(samples) {
                *to += sample;
            }
        }
        let start = self.start();
        for (at, sample) in signal.iter_mut().enumerate() {
            let at = start + at as i64;
            if at < 0 || at >= len as i64 {
                *sample = 0.0;
            }
        }
        signal
    }

    /// Changed frame `frame`'s levels, bin by bin, where the strokes change them from
    /// `original`'s: `None` where they don't.
    fn target(&self, frame: usize, original: &[Bin]) -> Vec<Option<f32>> {
        let seconds = ((self.changed[0] + frame as i64) * HOP as i64) as f64 / f64::from(self.rate);
        let mut levels: Vec<f32> = (original.iter())
            .map(|&(re, im)| sqrtf(re * re + im * im))
            .collect();
        let mut touched = false;
        let [hop, bin_hz] = [HOP as f32 / self.rate, self.rate / N as f32];
        for stroke in self.strokes.iter().filter(|stroke| sized(stroke)) {
            let brush = stroke.brush;
            // A full-scale sine's bin has the window's sum over 2 as its magnitude.
            let painted = powf(10.0, brush.level_db / 20.0) * self.fft.sum / 2.0;
            // What the stroke reaches, so bins beyond it are passed by quickly.
            let times = stroke.points.iter().map(|&(seconds, _)| seconds);
            let reach = f64::from(hop) / 2.0 + brush.seconds;
            let first = times.clone().fold(f64::INFINITY, f64::min) - reach;
            let last = times.fold(f64::NEG_INFINITY, f64::max) + reach;
            if !(first..=last).contains(&seconds) {
                continue;
            }
            let pitches = stroke.points.iter().map(|&(_, hz)| hz);
            let lowest = pitches.clone().fold(f32::INFINITY, f32::min) / powf(2.0, brush.octaves);
            let highest = pitches.fold(0.0, f32::max) * powf(2.0, brush.octaves);
            for (bin, level) in levels.iter_mut().enumerate().skip(1) {
                let hz = bin as f32 * bin_hz;
                if hz + bin_hz / 2.0 < lowest || hz - bin_hz / 2.0 > highest {
                    continue;
                }
                // The most it paints of the bin's and the frame's own span, so a brush narrower
                // than a bin or a frame's step still reaches the nearest.
                let weight = [-0.5, 0.0, 0.5]
                    .into_iter()
                    .flat_map(|along| [-0.5, 0.0, 0.5].map(|up| (along, up)))
                    .map(|(along, up): (f32, f32)| {
                        let at = seconds + f64::from(along * hop);
                        weight(stroke, at, (hz + up * bin_hz).max(bin_hz / 2.0))
                    })
                    .fold(0.0, f32::max);
                if weight <= 0.0 {
                    continue;
                }
                touched = true;
                *level = if brush.erase {
                    *level * (1.0 - weight)
                } else {
                    level.max(painted * weight)
                };
            }
        }
        // Bins left as they were keep their values exactly.
        let least = self.fft.sum * 1e-7;
        (levels.iter().zip(original))
            .map(|(&level, &(re, im))| {
                let was = sqrtf(re * re + im * im);
                (touched && (level - was).abs() > least).then_some(level)
            })
            .collect()
    }
}

/// Whether `stroke`'s brush has a size, without which it paints nothing.
fn sized(stroke: &SoundStroke) -> bool {
    stroke.brush.seconds > 0.0 && stroke.brush.octaves > 0.0
}

/// How much `stroke`'s brush paints at `seconds` and `hz`: 1 within half its size of its path,
/// fading to 0 at its edge.
fn weight(stroke: &SoundStroke, seconds: f64, hz: f32) -> f32 {
    let brush = stroke.brush;
    // Brush sizes across, in place of seconds and octaves.
    let place = |(seconds, hz): (f64, f32)| -> (f32, f32) {
        ((seconds / brush.seconds) as f32, log2f(hz) / brush.octaves)
    };
    let (x, y) = place((seconds, hz));
    let mut points = stroke.points.iter().map(|&point| place(point));
    let Some(first) = points.next() else {
        return 0.0;
    };
    let distance = |(ax, ay): (f32, f32), (bx, by): (f32, f32)| {
        let (dx, dy) = (bx - ax, by - ay);
        let length = dx * dx + dy * dy;
        let along = if length > 0.0 {
            (((x - ax) * dx + (y - ay) * dy) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (nx, ny) = (ax + along * dx - x, ay + along * dy - y);
        sqrtf(nx * nx + ny * ny)
    };
    let mut nearest = distance(first, first);
    let mut last = first;
    for point in points {
        nearest = nearest.min(distance(last, point));
        last = point;
    }
    if nearest <= 0.5 {
        1.0
    } else if nearest < 1.0 {
        0.5 + 0.5 * cosf(core::f32::consts::PI * (nearest - 0.5) * 2.0)
    } else {
        0.0
    }
}

/// `make` of each of `count` items, in order, made on all cores but one.
fn each<T: Send>(count: usize, make: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let cores = thread::available_parallelism().map_or(1, |cores| cores.get());
    let threads = cores.saturating_sub(1).clamp(1, count.max(1));
    let next = AtomicUsize::new(0);
    let mut made: Vec<Option<T>> = (0..count).map(|_| None).collect();
    thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut found = Vec::new();
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        if at >= count {
                            break found;
                        }
                        found.push((at, make(at)));
                    }
                })
            })
            .collect();
        for handle in handles {
            let found = handle
                .join()
                .unwrap_or_else(|payload| panic::resume_unwind(payload));
            for (at, item) in found {
                made[at] = Some(item);
            }
        }
    });
    made.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests;
