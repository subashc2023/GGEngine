//! Fitting a recording: its partials and noise tracked into a short sound file. Development builds
//! only.
//!
//! A fit is a sound file ([`synth`](super::synth)) of sine tones and band-passed noise, written as
//! text an agent can read and edit. The recording is read at 48 kHz, as a sound file renders, in
//! frames of a short-time spectrum.
//!
//! - **Tones** are partials. A frame's peaks that stand 10 dB above the spectrum's local median
//!   link frame to frame into tracks: each to the nearest track within a semitone and 3 bins, the
//!   loudest first. A track waits up to 3 frames for its next peak. The tracks with the most energy
//!   that last 1.5 windows or more become tones, their pitch and level as curves.
//! - **Noise** is what's left: the spectrum without the partials' peaks, kept as tones or not, from
//!   94 Hz up. Its bands split the octaves it covers evenly. Each band is white noise through a
//!   `Band` filter of its edges, its level a curve following the band's power.
//! - **Levels are corrected** three times: the fit renders, is measured as the recording was, and
//!   each tone's and band's level at each frame is scaled by how far it's off. So the window's blur
//!   of a quick attack or release, and the band-pass's skirts, come out.
//!
//! Curves keep the fewest points that stay within 10 cents of the pitch and 2 dB of a tone's level
//! (3 dB of noise's). The fit renders as its recording's mono mix: its pans are 0.

use std::fmt::Write as _;
use std::path::Path;

use gg_core::math::libm::{cosf, exp2f, log2f, log10f, powf};
use gg_core::{Error, Result};

use super::spectrogram::{DecodedSound, Fft};
use super::synth::{MOST_LAYERS, RATE, resampled};
use crate::codes;

/// The samples a frame of the spectrum takes: 43 ms at 48 kHz, its bins 23.4 Hz apart.
const WINDOW: usize = 2048;

/// Frames of the spectrum a window apart: 8 a window, so 5.3 ms.
const HOPS_PER_WINDOW: usize = 8;

/// Samples between frames of the spectrum.
const HOP: usize = WINDOW / HOPS_PER_WINDOW;

/// Hz between bins.
const BIN_HZ: f32 = RATE as f32 / WINDOW as f32;

/// How far a peak stands above the spectrum's median around it, in dB, to count as a partial's.
/// Noise alone passes about once a frame, and its peaks don't link into tracks.
const PEAK_DB: f32 = 10.0;

/// The bins either side of a bin whose median is the spectrum's floor there.
const FLOOR_BINS: usize = 16;

/// The quietest peak a partial has, in dBFS.
const QUIETEST_DB: f32 = -70.0;

/// The most peaks a frame gives, the loudest.
const MOST_PEAKS: usize = 64;

/// How far a peak's pitch may be from its track's last: a semitone, in cents, and at most 3 bins,
/// since noise's chance peaks are a few bins apart high up.
const LINK_CENTS: f32 = 100.0;
const LINK_BINS: usize = 3;

/// The frames a track waits for its next peak before it ends.
const GAP_FRAMES: usize = 3;

/// The shortest a track lasts to become a tone, in windows. Overlapping windows see one chance peak
/// of noise for up to a window.
const SHORTEST_TONE: f32 = 1.5;

/// The bins either side of a tone's peak that its main lobe covers, taken out of the noise.
const LOBE_BINS: usize = 5;

/// The lowest frequency the noise covers, in Hz: half the window's main lobe, 94 Hz. Below it, the
/// window can't tell noise from a tone or from the slow sway of a waveform's middle.
const LOWEST_HZ: f32 = 4.0 * BIN_HZ;

/// Steps of noise's frequency an octave, which its bands are made of.
const STEPS_PER_OCTAVE: f32 = 6.0;

/// How much quieter than its loudest step the noise covers, as a ratio of energy: 50 dB.
const NOISE_RANGE: f64 = 1e-5;

/// How much quieter than the recording's loudest frame noise is kept, as a ratio of mean squares:
/// 60 dB. Quieter noise is 0, so a tone's faint leakage doesn't flicker on and off.
const NOISE_FLOOR: f32 = 1e-6;

/// The share of a frame's power a band of noise has there at least, or it's 0 there: a tone's
/// leakage that its lobe left behind, which the tone would mask.
const NOISE_SHARE: f32 = 1e-3;

/// The frames either side of a frame whose power a band's level averages, half a window, so a
/// frame's chance swings don't each take a point. A window blurs a frame's time as much.
const SMOOTH_FRAMES: usize = HOPS_PER_WINDOW / 2;

/// How much nearer a layer brings the fit, in dB of distance, to stay in it.
const WORTH_DB: f32 = 0.05;

/// How much louder or quieter than the recording a fit may get as a layer leaves it, in dB. A
/// sound shorter than the window fits worst, and the distance alone would leave it silent.
const LOUDNESS_DB: f32 = 3.0;

/// The size of the spectrograms a fit is compared with its recording at, as `spectrogram` draws.
pub(super) const COMPARED: [u32; 2] = [512, 256];

/// How many times the fit renders and its levels are corrected.
const CORRECTIONS: usize = 3;

/// The most a correction scales a level by, up or down, as a ratio of amplitudes, and the most all
/// of them do. A recording's energy no layer can play, such as a band's power that its band-pass
/// spreads elsewhere, would otherwise raise a level without end.
const MOST_CORRECTION: f32 = 4.0;
const MOST_CORRECTIONS: f32 = 8.0;

/// How far a curve strays from what it follows, at most: cents of pitch, and dB of a tone's level
/// and of noise's.
const PITCH_CENTS: f32 = 10.0;
const TONE_DB: f32 = 2.0;
const NOISE_DB: f32 = 3.0;

/// How far under a layer's loudest a level curve reads all levels alike, in dB, so it spends no
/// points on a faint tail's wobbles.
const CURVE_RANGE_DB: f32 = 40.0;

/// The quietest level a curve keeps, in dBFS: quieter is 0.
const SILENT_DB: f32 = -90.0;

/// The longest recording a fit takes, in seconds: a sound file's longest.
const MOST_SECONDS: f64 = 30.0;

/// The width of a line of the fit's text that a curve wraps at.
const LINE_WIDTH: usize = 100;

/// A recording fitted: a sound file's text, and what it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundFit {
    /// The sound file, RON.
    pub text: String,
    pub tones: usize,
    pub bands: usize,
}

impl DecodedSound {
    /// Fits it with a sound file of at most `most_tones` tones and `most_bands` bands of noise,
    /// its first line a comment naming `source`. The module's docs say how.
    ///
    /// # Errors
    ///
    /// - `asset.bad_sound`: it's longer than a sound file may be, 30 s.
    ///
    /// # Panics
    ///
    /// - `most_tones` and `most_bands` come to more than a sound file's layers, 32.
    pub fn fit(&self, most_tones: u32, most_bands: u32, source: &str) -> Result<SoundFit> {
        let zone = gg_core::zone!();
        zone.text(source);
        let layers = most_tones as usize + most_bands as usize;
        assert!(layers <= MOST_LAYERS, "a fit of {layers} layers");
        let seconds = self.seconds();
        if seconds > MOST_SECONDS {
            let message = format!(
                "{source} is {seconds:.1} s long: a fit takes at most {MOST_SECONDS} s, a sound \
                 file's longest"
            );
            return Err(Error::new(codes::ASSET_BAD_SOUND, message));
        }
        let mut target = Spectra::new(self);
        let count = target.count();
        let mut tones = tracked(&mut target);
        // Each frame's partials, kept as tones or not, whose lobes the noise leaves out.
        let mut lobes: Vec<Vec<f32>> = vec![Vec::new(); count];
        for point in tones.iter().flat_map(|tone| &tone.points) {
            lobes[point.frame].push(point.hz);
        }
        tones.truncate(most_tones as usize);
        tones.sort_by_key(|tone| tone.points[0].frame);
        let steps = Steps::new();
        let measured = measure(&mut target, &lobes, &tones, &steps);
        for (tone, amplitudes) in tones.iter_mut().zip(&measured.amplitudes) {
            for (point, &amplitude) in tone.points.iter_mut().zip(amplitudes) {
                point.target = amplitude;
                point.level = amplitude;
            }
        }
        let mut bands = banded(&measured, count, &steps, most_bands as usize);
        let mut kept = Kept {
            tones: vec![true; tones.len()],
            bands: vec![true; bands.len()],
        };
        for _ in 0..CORRECTIONS {
            let text = written(seconds, &tones, &bands, &kept, source);
            let rendered = DecodedSound::decode(Path::new("fit.sound"), text.into_bytes())?;
            let mut spectra = Spectra::new(&rendered);
            let measured = measure(&mut spectra, &lobes, &tones, &steps);
            for (tone, amplitudes) in tones.iter_mut().zip(&measured.amplitudes) {
                for (point, &amplitude) in tone.points.iter_mut().zip(amplitudes) {
                    let level = point.level * corrected(point.target, amplitude);
                    point.level = within(level, point.target);
                }
            }
            for band in &mut bands {
                let power = band.power(&measured, count, &steps);
                let levels = band.levels.iter_mut().zip(&band.first);
                for (((level, &first), &target), power) in levels.zip(&band.target).zip(power) {
                    *level = within(*level * corrected(target.sqrt(), power.sqrt()), first);
                }
            }
        }
        // Each layer, the quietest first, stays only if the fit is nearer with it, or as loud as
        // the recording only with it.
        let mut order: Vec<(f32, Layer)> = (tones.iter().enumerate())
            .map(|(at, tone)| (tone.energy(), Layer::Tone(at)))
            .chain((bands.iter().enumerate()).map(|(at, band)| (band.energy(), Layer::Band(at))))
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        let rendered = |kept: &Kept| {
            let text = written(seconds, &tones, &bands, kept, source);
            DecodedSound::decode(Path::new("fit.sound"), text.into_bytes())
        };
        let whole = rendered(&kept)?;
        let recording = self.drawn(&whole, COMPARED);
        let loudness = recording.image.facts.rms_db;
        // How far the fit is from the recording, and how much louder or quieter.
        let apart = |fit: &DecodedSound| {
            let (image, compared) = fit.compared(&recording);
            (compared.distance_db, (image.facts.rms_db - loudness).abs())
        };
        let (mut nearest, mut louder) = apart(&whole);
        for (_, layer) in order {
            kept.set(layer, false);
            let (distance, off) = apart(&rendered(&kept)?);
            if distance < nearest + WORTH_DB && off <= louder.max(LOUDNESS_DB) {
                nearest = nearest.min(distance);
                louder = off;
            } else {
                kept.set(layer, true);
            }
        }
        Ok(SoundFit {
            text: written(seconds, &tones, &bands, &kept, source),
            tones: kept.tones.iter().filter(|&&kept| kept).count(),
            bands: kept.bands.iter().filter(|&&kept| kept).count(),
        })
    }
}

/// A tone or a band of noise, by its index.
#[derive(Clone, Copy)]
enum Layer {
    Tone(usize),
    Band(usize),
}

/// Which tones and bands of noise a fit keeps.
struct Kept {
    tones: Vec<bool>,
    bands: Vec<bool>,
}

impl Kept {
    fn set(&mut self, layer: Layer, kept: bool) {
        match layer {
            Layer::Tone(at) => self.tones[at] = kept,
            Layer::Band(at) => self.bands[at] = kept,
        }
    }
}

/// The ratio a level scales by to bring `measured` to `target`, amplitudes: none where either is
/// 0, and within [`MOST_CORRECTION`].
fn corrected(target: f32, measured: f32) -> f32 {
    if target > 0.0 && measured > 0.0 {
        (target / measured).clamp(1.0 / MOST_CORRECTION, MOST_CORRECTION)
    } else {
        1.0
    }
}

/// `level`, kept within [`MOST_CORRECTIONS`] of `first`.
fn within(level: f32, first: f32) -> f32 {
    level.clamp(first / MOST_CORRECTIONS, first * MOST_CORRECTIONS)
}

/// A sound's short-time spectrum at [`RATE`], its frames a hop apart, each centered on its hop.
struct Spectra {
    mono: Vec<f32>,
    fft: Fft,
    values: Vec<(f32, f32)>,
    /// The last frame read's power by bin, from 0 Hz to half the rate, and its levels in dBFS.
    power: Vec<f32>,
    levels: Vec<f32>,
}

impl Spectra {
    fn new(sound: &DecodedSound) -> Self {
        let frames = resampled(&sound.data.frames, sound.rate(), RATE);
        let mut mono: Vec<f32> = frames.iter().map(|f| (f.left + f.right) / 2.0).collect();
        // Without its DC offset, which no layer plays, and whose lobe would read as low noise.
        let offset = mono.iter().map(|&s| f64::from(s)).sum::<f64>() / mono.len().max(1) as f64;
        for sample in &mut mono {
            *sample -= offset as f32;
        }
        Self {
            mono,
            // Blackman and Harris's four terms: sidelobes 92 dB down, so a tone's leakage stays
            // out of the noise. Its main lobe is 8 bins wide.
            fft: Fft::windowed(WINDOW, |turn| {
                0.358_75 - 0.488_29 * cosf(turn) + 0.141_28 * cosf(2.0 * turn)
                    - 0.011_68 * cosf(3.0 * turn)
            }),
            values: vec![(0.0, 0.0); WINDOW],
            power: vec![0.0; WINDOW / 2 + 1],
            levels: vec![0.0; WINDOW / 2 + 1],
        }
    }

    /// How many frames cover it: the last centered at or past its end.
    fn count(&self) -> usize {
        self.mono.len().div_ceil(HOP) + 1
    }

    /// Reads frame `frame` into [`power`](Self::power) and [`levels`](Self::levels).
    fn read(&mut self, frame: usize) {
        let begin = (frame * HOP) as isize - (WINDOW / 2) as isize;
        for (offset, slot) in self.values.iter_mut().enumerate() {
            let at = usize::try_from(begin + offset as isize).ok();
            let sample = at.and_then(|at| self.mono.get(at)).copied().unwrap_or(0.0);
            *slot = (sample * self.fft.hann[offset], 0.0);
        }
        self.fft.transform(&mut self.values);
        for ((power, level), &(re, im)) in (self.power.iter_mut())
            .zip(&mut self.levels)
            .zip(&self.values)
        {
            *power = re * re + im * im;
            // A full-scale sine's bin has the window's sum over 2.
            *level = decibels(2.0 * power.sqrt() / self.fft.sum);
        }
    }

    /// The peak between bins at `bin`, a bin louder than those either side: its bin and level, by
    /// a parabola through the three.
    fn peak(&self, bin: usize) -> (f32, f32) {
        let [before, at, after] = [self.levels[bin - 1], self.levels[bin], self.levels[bin + 1]];
        let bend = before - 2.0 * at + after;
        let offset = if bend < 0.0 {
            (0.5 * (before - after) / bend).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        (bin as f32 + offset, at - 0.25 * (before - after) * offset)
    }

    /// A sine's amplitude near `hz` in the last frame read: its loudest bin within
    /// [`LINK_BINS`], between bins.
    fn amplitude_near(&self, hz: f32) -> f32 {
        let bin = (hz / BIN_HZ).round() as usize;
        let from = bin.saturating_sub(LINK_BINS).max(1);
        let to = (bin + LINK_BINS).min(WINDOW / 2 - 1);
        let loudest = (from..=to).max_by(|&a, &b| self.levels[a].total_cmp(&self.levels[b]));
        loudest.map_or(0.0, |bin| {
            let (_, level) = self.peak(bin);
            if level <= SILENT_DB {
                0.0
            } else {
                powf(10.0, level / 20.0)
            }
        })
    }
}

/// The seconds from the start of frame `frame`'s center.
fn seconds_at(frame: usize) -> f32 {
    (frame * HOP) as f32 / RATE as f32
}

/// A tone: a track of peaks, one a frame, in order.
struct Tone {
    points: Vec<Point>,
}

#[derive(Clone, Copy)]
struct Point {
    frame: usize,
    hz: f32,
    /// The recording's amplitude there, and the level the fit gives it.
    target: f32,
    level: f32,
}

impl Tone {
    fn last(&self) -> Point {
        *self.points.last().expect("a tone has a point")
    }

    /// Its energy, in amplitudes squared summed over its frames.
    fn energy(&self) -> f32 {
        (self.points.iter())
            .map(|point| point.level * point.level)
            .sum()
    }
}

/// The tracks of `spectra`'s peaks that last long enough to be partials, those with the most
/// energy first. Their levels are the peaks' amplitudes.
fn tracked(spectra: &mut Spectra) -> Vec<Tone> {
    let half = WINDOW / 2;
    let mut floor = vec![0.0; half + 1];
    let mut around = Vec::with_capacity(2 * FLOOR_BINS + 1);
    let mut tones: Vec<Tone> = Vec::new();
    // Indices into `tones` of those still waiting for peaks.
    let mut active: Vec<usize> = Vec::new();
    let mut peaks = Vec::new();
    for frame in 0..spectra.count() {
        spectra.read(frame);
        let levels = &spectra.levels;
        for (bin, floor) in floor.iter_mut().enumerate() {
            around.clear();
            let from = bin.saturating_sub(FLOOR_BINS);
            around.extend_from_slice(&levels[from..(bin + FLOOR_BINS + 1).min(half + 1)]);
            let middle = around.len() / 2;
            *floor = *around.select_nth_unstable_by(middle, f32::total_cmp).1;
        }
        peaks.clear();
        for bin in 1..half {
            let [before, at, after] = [levels[bin - 1], levels[bin], levels[bin + 1]];
            if at > before && at >= after && at > QUIETEST_DB && at - floor[bin] >= PEAK_DB {
                let (bin, level) = spectra.peak(bin);
                peaks.push((bin * BIN_HZ, powf(10.0, level / 20.0)));
            }
        }
        peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
        peaks.truncate(MOST_PEAKS);
        let linked_from = active.len();
        let mut linked = vec![false; linked_from];
        for &(hz, amplitude) in &peaks {
            let nearest = (0..linked_from)
                .filter(|&at| !linked[at])
                .filter_map(|at| {
                    let last = tones[active[at]].last();
                    let cents = (1_200.0 * log2f(hz / last.hz)).abs();
                    let bins = (hz - last.hz).abs() / BIN_HZ;
                    (cents < LINK_CENTS && bins <= LINK_BINS as f32).then_some((at, cents))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let point = Point {
                frame,
                hz,
                target: amplitude,
                level: amplitude,
            };
            match nearest {
                Some((at, _)) => {
                    linked[at] = true;
                    tones[active[at]].points.push(point);
                }
                None => {
                    active.push(tones.len());
                    tones.push(Tone {
                        points: vec![point],
                    });
                }
            }
        }
        active.retain(|&tone| tones[tone].last().frame + GAP_FRAMES >= frame);
    }
    let shortest = (SHORTEST_TONE * HOPS_PER_WINDOW as f32).ceil() as usize;
    tones.retain(|tone| tone.last().frame - tone.points[0].frame + 1 >= shortest);
    tones.sort_by(|a, b| b.energy().total_cmp(&a.energy()));
    tones
}

/// The steps of noise's frequency, [`STEPS_PER_OCTAVE`] an octave from [`LOWEST_HZ`] to half the
/// rate, the step of each bin, and the bins in each step.
struct Steps {
    count: usize,
    of_bin: Vec<Option<usize>>,
    bins: Vec<usize>,
}

impl Steps {
    fn new() -> Self {
        let nyquist = RATE as f32 / 2.0;
        let count = (STEPS_PER_OCTAVE * log2f(nyquist / LOWEST_HZ)).ceil() as usize;
        let of_bin = (0..=WINDOW / 2)
            .map(|bin| {
                let step = STEPS_PER_OCTAVE * log2f(bin as f32 * BIN_HZ / LOWEST_HZ);
                (step >= 0.0).then(|| (step as usize).min(count - 1))
            })
            .collect::<Vec<_>>();
        let mut bins = vec![0; count];
        for step in of_bin.iter().flatten() {
            bins[*step] += 1;
        }
        Self {
            count,
            of_bin,
            bins,
        }
    }

    /// The frequency step `step` starts at, in Hz.
    fn hz(step: usize) -> f32 {
        (LOWEST_HZ * powf(2.0, step as f32 / STEPS_PER_OCTAVE)).min(RATE as f32 / 2.0)
    }
}

/// What a sound measures, in its first frames: the tones' amplitudes, and the noise.
struct Measured {
    /// Each tone's amplitude at each of its points.
    amplitudes: Vec<Vec<f32>>,
    /// Each frame's power in each step of noise, without the tones' peaks.
    stepped: Vec<f32>,
    /// Each frame's power, every bin's, and the loudest frame's.
    frames: Vec<f32>,
    loudest: f32,
    /// What turns power into a mean square: Parseval's sum over both halves of the spectrum is the
    /// window's length times the windowed signal's sum of squares.
    per_mean_square: f32,
}

/// Measures `spectra` at `tones`' points, and its noise apart from the partials in `lobes`, a
/// frame's each, over as many frames.
///
/// A step of noise's power is its bins' outside the partials' lobes, scaled up to all its bins, at
/// most twice.
fn measure(spectra: &mut Spectra, lobes: &[Vec<f32>], tones: &[Tone], steps: &Steps) -> Measured {
    let count = lobes.len();
    let half = WINDOW / 2;
    // Each frame's tones and points.
    let mut at_frame: Vec<Vec<(usize, usize)>> = vec![Vec::new(); count];
    for (tone, at) in tones.iter().enumerate() {
        for (point, &Point { frame, .. }) in at.points.iter().enumerate() {
            at_frame[frame].push((tone, point));
        }
    }
    let mut amplitudes: Vec<Vec<f32>> = (tones.iter())
        .map(|tone| vec![0.0; tone.points.len()])
        .collect();
    let mut in_lobe = vec![false; half + 1];
    let mut outside = vec![(0.0f32, 0usize); steps.count];
    let mut stepped = vec![0.0f32; count * steps.count];
    let mut loudest = 0.0f32;
    let mut frames = Vec::with_capacity(count);
    for (frame, here) in at_frame.iter().enumerate() {
        spectra.read(frame);
        let sum: f32 = spectra.power.iter().sum();
        frames.push(sum);
        loudest = loudest.max(sum);
        for &(tone, point) in here {
            let hz = tones[tone].points[point].hz;
            amplitudes[tone][point] = spectra.amplitude_near(hz);
        }
        in_lobe.fill(false);
        for &hz in &lobes[frame] {
            let peak = (hz / BIN_HZ).round() as usize;
            let lobe = peak.saturating_sub(LOBE_BINS)..(peak + LOBE_BINS + 1).min(half + 1);
            in_lobe[lobe].fill(true);
        }
        outside.fill((0.0, 0));
        for ((&step, &power), &in_lobe) in steps.of_bin.iter().zip(&spectra.power).zip(&in_lobe) {
            if let Some(step) = step
                && !in_lobe
            {
                outside[step].0 += power;
                outside[step].1 += 1;
            }
        }
        let row = &mut stepped[frame * steps.count..][..steps.count];
        for ((slot, &(power, bins)), &all) in row.iter_mut().zip(&outside).zip(&steps.bins) {
            // Scaled up to at most twice: a step mostly in lobes holds their skirts, not noise.
            *slot = if bins > 0 {
                power * (all as f32 / bins as f32).min(2.0)
            } else {
                0.0
            };
        }
    }
    let gain: f32 = spectra.fft.hann.iter().map(|w| w * w).sum();
    Measured {
        amplitudes,
        stepped,
        frames,
        loudest,
        per_mean_square: 2.0 / (WINDOW as f32 * gain),
    }
}

/// A band of noise.
struct Band {
    /// Its steps, from and to, and its edges in Hz.
    steps: [usize; 2],
    hz: [f32; 2],
    /// The recording's mean square in it at each frame, and the fit's level there, a white
    /// noise's amplitude, first and as corrected.
    target: Vec<f32>,
    first: Vec<f32>,
    levels: Vec<f32>,
}

impl Band {
    /// Its energy, in mean squares summed over its frames, as a tone's is.
    fn energy(&self) -> f32 {
        let passed = self.passed();
        2.0 * self
            .levels
            .iter()
            .map(|level| level * level * passed)
            .sum::<f32>()
    }

    /// The share of white noise's mean square its filter passes.
    ///
    /// White noise from -1 to 1 has a mean square of 1/3. A sound file's `Band` keeps the part of
    /// it that its noise bandwidth takes of the half rate. A flat second-order low-pass's noise
    /// bandwidth is 1.11 times its frequency, so the band's is about 1.11 times its width.
    fn passed(&self) -> f32 {
        let width = 1.11 * (self.hz[1] - self.hz[0]);
        (width / (RATE as f32 / 2.0)).min(1.0) / 3.0
    }

    /// Its mean square at each of `count` frames of `measured`, smoothed.
    fn power(&self, measured: &Measured, count: usize, steps: &Steps) -> Vec<f32> {
        let [from, to] = self.steps;
        let raw: Vec<f32> = (0..count)
            .map(|frame| {
                let row = &measured.stepped[frame * steps.count..][..steps.count];
                row[from..to].iter().sum::<f32>() * measured.per_mean_square
            })
            .collect();
        (0..count)
            .map(|frame| {
                let [first, last] = [frame.saturating_sub(SMOOTH_FRAMES), frame + SMOOTH_FRAMES];
                let near = &raw[first..=last.min(count - 1)];
                near.iter().sum::<f32>() / near.len() as f32
            })
            .collect()
    }
}

/// The noise `measured` holds, in at most `most` bands over `count` frames.
fn banded(measured: &Measured, count: usize, steps: &Steps, most: usize) -> Vec<Band> {
    if most == 0 {
        return Vec::new();
    }
    // The steps the noise covers: from the lowest to the highest within its range of the loudest.
    let energy: Vec<f64> = (0..steps.count)
        .map(|step| {
            (0..count)
                .map(|frame| f64::from(measured.stepped[frame * steps.count + step]))
                .sum()
        })
        .collect();
    let loudest = energy.iter().copied().fold(0.0, f64::max);
    let audible = |step: &usize| loudest > 0.0 && energy[*step] >= loudest * NOISE_RANGE;
    let (Some(low), Some(high)) = (
        (0..steps.count).find(audible),
        (0..steps.count).rev().find(audible),
    ) else {
        return Vec::new();
    };
    let floor = measured.loudest * measured.per_mean_square * NOISE_FLOOR;
    let covered = high + 1 - low;
    let bands = most.min(covered);
    (0..bands)
        .map(|band| {
            let [from, to] = [band, band + 1].map(|edge| low + edge * covered / bands);
            let mut band = Band {
                steps: [from, to],
                hz: [Steps::hz(from), Steps::hz(to)],
                target: Vec::new(),
                first: Vec::new(),
                levels: Vec::new(),
            };
            band.target = band.power(measured, count, steps);
            let passed = band.passed();
            band.levels = (band.target.iter().zip(&measured.frames))
                .map(|(&mean, &frame)| {
                    let masked = mean < frame * measured.per_mean_square * NOISE_SHARE;
                    let silent = masked || mean <= floor || decibels(mean.sqrt()) <= SILENT_DB;
                    if silent { 0.0 } else { (mean / passed).sqrt() }
                })
                .collect();
            band.first.clone_from(&band.levels);
            band
        })
        .collect()
}

/// The sound file of the `tones` and `bands` it keeps, `seconds` long, fitted to `source`.
fn written(seconds: f64, tones: &[Tone], bands: &[Band], kept: &Kept, source: &str) -> String {
    let tones: Vec<&Tone> = (tones.iter().zip(&kept.tones))
        .filter_map(|(tone, &kept)| kept.then_some(tone))
        .collect();
    let bands: Vec<&Band> = (bands.iter().zip(&kept.bands))
        .filter_map(|(band, &kept)| kept.then_some(band))
        .collect();
    let hop = HOP as f32 / RATE as f32;
    let mut text = String::new();
    let plural = |count: usize, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    writeln!(
        text,
        "// Fitted from {source}: {} and {}.",
        plural(tones.len(), "tone", "tones"),
        plural(bands.len(), "band of noise", "bands of noise"),
    )
    .expect("a string takes any text");
    text.push_str("Sound(\n");
    // Whole milliseconds, rounded up, so the fit covers the whole recording.
    let seconds = ((seconds * 1_000.0).ceil() / 1_000.0) as f32;
    writeln!(text, "    seconds: {},", number(seconds, 3)).expect("a string takes any text");
    text.push_str("    layers: [\n");
    for tone in &tones {
        let first = tone.points[0].frame;
        // It rises from silence over the hop before its first point, and falls over the hop after
        // its last.
        let at = (seconds_at(first) - hop).max(0.0);
        let time = |frame: usize| seconds_at(frame) - at;
        let pitch: Vec<(f32, f32)> = (tone.points.iter())
            .map(|point| (time(point.frame), point.hz))
            .collect();
        let pitch = simplified(&pitch, Between::Octaves, PITCH_CENTS);
        let level: Vec<(f32, f32)> = (tone.points.iter())
            .map(|point| (time(point.frame), point.level))
            .collect();
        let mut level = simplified(&level, Between::amplitudes(&level), TONE_DB);
        if time(first) > 0.0 {
            level.insert(0, (0.0, 0.0));
        }
        level.push((time(tone.last().frame) + hop, 0.0));
        text.push_str("        Tone(\n");
        if at > 0.0 {
            writeln!(text, "            at: {},", number(at, 4)).expect("a string takes any text");
        }
        curve(&mut text, "hz", &pitch, Some(1));
        curve(&mut text, "level", &level, None);
        text.push_str("        ),\n");
    }
    for band in &bands {
        let level: Vec<(f32, f32)> = (band.levels.iter().enumerate())
            .map(|(frame, &level)| (seconds_at(frame), level))
            .collect();
        let level = simplified(&level, Between::amplitudes(&level), NOISE_DB);
        text.push_str("        Noise(\n");
        writeln!(
            text,
            "            filter: Band(low: {}, high: {}),",
            number(band.hz[0], 1),
            number(band.hz[1], 1)
        )
        .expect("a string takes any text");
        curve(&mut text, "level", &level, None);
        text.push_str("        ),\n");
    }
    text.push_str("    ],\n)\n");
    text
}

/// Writes field `name` of a layer as a curve of `points`, its values with `decimals` decimals, or
/// 4 significant digits for none, wrapped at [`LINE_WIDTH`].
fn curve(text: &mut String, name: &str, points: &[(f32, f32)], decimals: Option<usize>) {
    let written: Vec<String> = (points.iter())
        .map(|&(time, value)| {
            let value = decimals.map_or_else(|| significant(value), |d| number(value, d));
            format!("({}, {value})", number(time, 4))
        })
        .collect();
    let indent = "            ";
    let one_line = format!("{indent}{name}: Curve([{}]),", written.join(", "));
    if one_line.len() <= LINE_WIDTH {
        text.push_str(&one_line);
        text.push('\n');
        return;
    }
    writeln!(text, "{indent}{name}: Curve([").expect("a string takes any text");
    let inner = format!("{indent}    ");
    let mut line = inner.clone();
    for point in written {
        if line.len() > inner.len() && line.len() + point.len() + 1 > LINE_WIDTH {
            text.push_str(line.trim_end());
            text.push('\n');
            line.clone_from(&inner);
        }
        line.push_str(&point);
        line.push_str(", ");
    }
    text.push_str(line.trim_end());
    text.push('\n');
    writeln!(text, "{indent}]),").expect("a string takes any text");
}

/// `value` with at most `decimals` decimals, without trailing zeros.
pub(super) fn number(value: f32, decimals: usize) -> String {
    let written = format!("{value:.decimals$}");
    let written = if written.contains('.') {
        written.trim_end_matches('0').trim_end_matches('.')
    } else {
        &written
    };
    if written == "-0" {
        "0".to_owned()
    } else {
        written.to_owned()
    }
}

/// `value` with 4 significant digits.
pub(super) fn significant(value: f32) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let digits = log10f(value.abs()).floor() as i32;
    number(value, (3 - digits).max(0) as usize)
}

/// How a curve's values change between its points, as a sound file's curves do, and how far
/// apart two values are.
#[derive(Clone, Copy)]
enum Between {
    /// Frequencies: evenly in octaves, apart by cents.
    Octaves,
    /// Amplitudes: evenly, apart by dB, those under the floor's read as it.
    Amplitudes { floor_db: f32 },
}

impl Between {
    /// For the amplitudes of `points`: its floor [`CURVE_RANGE_DB`] under the loudest.
    fn amplitudes(points: &[(f32, f32)]) -> Self {
        let loudest = points.iter().map(|&(_, level)| level).fold(0.0, f32::max);
        Self::Amplitudes {
            floor_db: decibels(loudest) - CURVE_RANGE_DB,
        }
    }

    /// The value `x` of the way from `from` to `to`.
    fn at(self, from: f32, to: f32, x: f32) -> f32 {
        match self {
            Self::Octaves if from > 0.0 && to > 0.0 => from * exp2f(log2f(to / from) * x),
            _ => from + (to - from) * x,
        }
    }

    /// How far apart `a` and `b` are: cents or dB.
    fn apart(self, a: f32, b: f32) -> f32 {
        match self {
            Self::Octaves => (1_200.0 * log2f(a / b)).abs(),
            Self::Amplitudes { floor_db } => {
                (decibels(a).max(floor_db) - decibels(b).max(floor_db)).abs()
            }
        }
    }
}

/// The fewest of `points` whose curve stays within `tolerance` of the rest, the first and last
/// kept: Ramer, Douglas and Peucker's, by how far apart the curve and each point are at its time.
fn simplified(points: &[(f32, f32)], between: Between, tolerance: f32) -> Vec<(f32, f32)> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    let mut kept = vec![false; points.len()];
    kept[0] = true;
    kept[points.len() - 1] = true;
    let mut spans = vec![(0, points.len() - 1)];
    while let Some((from, to)) = spans.pop() {
        let [(t0, v0), (t1, v1)] = [points[from], points[to]];
        let farthest = (from + 1..to)
            .map(|at| {
                let (time, value) = points[at];
                let x = if t1 > t0 {
                    (time - t0) / (t1 - t0)
                } else {
                    0.0
                };
                (at, between.apart(value, between.at(v0, v1, x)))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((at, distance)) = farthest
            && distance > tolerance
        {
            kept[at] = true;
            spans.push((from, at));
            spans.push((at, to));
        }
    }
    (points.iter().zip(kept))
        .filter(|(_, kept)| *kept)
        .map(|(&point, _)| point)
        .collect()
}

/// `amplitude` in dBFS, [`SILENT_DB`] at the quietest.
fn decibels(amplitude: f32) -> f32 {
    if amplitude > 0.0 {
        (20.0 * log10f(amplitude)).max(SILENT_DB)
    } else {
        SILENT_DB
    }
}

#[cfg(test)]
mod tests;
