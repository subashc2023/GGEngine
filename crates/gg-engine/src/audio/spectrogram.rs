//! Sounds seen: a sound's spectrogram as an image, and what it measures. Development builds only.
//!
//! The tool API's `spectrogram` writes it for agents, which can't hear (gg-api's [`Spectrogram`]
//! says how to read it). Tools such as the editor decode a file's bytes ([`DecodedSound`]), draw
//! any span of it in time and frequency, and listen to it ([`Context::listen`]). Two sounds
//! drawn over the same span compare ([`DecodedSound::compare`]): where they differ, by how much,
//! and the regions that differ most.
//!
//! [`Spectrogram`]: gg_api::Spectrogram
//! [`Context::listen`]: crate::Context::listen

use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use gg_api::{Compared, MOST_REGIONS, SoundFacts, SoundRegion};
use gg_core::Result;
use gg_core::math::libm::{cosf, log2, log2f, log10f, powf, roundf, sinf};
use kira::Frame;
use kira::sound::static_sound::StaticSoundData;

use super::decode::{MAX_SOUND_FRAMES, decode_file, decode_file_within};
use crate::package::Files;

/// Samples a frame of the spectrum takes when the whole sound is drawn: 46 ms at 44.1 kHz, so
/// bins 21.5 Hz apart.
const WINDOW: usize = 2048;

/// The fewest and most samples a frame of the spectrum takes, as a span zoomed in time or in
/// frequency trades one's detail for the other's.
const WINDOWS: [usize; 2] = [256, 16_384];

/// The most samples an image's frames of the spectrum take in all, so a redraw takes about a
/// tenth of a second in an unoptimized build. A wide image takes narrower windows, and fewer a
/// column.
const MOST_SAMPLES: usize = 1 << 24;

/// The most frames of the spectrum a column takes the loudest of.
///
/// A column spans the sound's frames over its width. Up to four windows cover a column, half a
/// window apart, so a column of up to two windows' frames is drawn whole: some 47 s at 44.1 kHz
/// over 512 columns, the whole sound drawn. A longer column's four windows spread out, so a quick
/// sound between them can go unseen.
const PER_COLUMN: usize = 4;

/// The quietest level drawn, in dBFS: it and below are black. Audacity's default range.
const QUIETEST: f32 = -80.0;

/// A sample this loud or louder is at full scale. A 16-bit file's loudest sample decodes just
/// under 1.
const FULL_SCALE: f32 = 0.9999;

/// The level a sample must reach to end the silence at either end, as an amplitude: -60 dBFS.
const AUDIBLE: f32 = 0.001;

/// The frequencies the dashed gray lines mark.
const GUIDES: [f32; 3] = [100.0, 1_000.0, 10_000.0];

/// The lowest frequency drawn, unless a bin of the whole sound's window is wider.
const LOWEST: f32 = 20.0;

/// Where the bands of [`SoundFacts::bands`] meet.
const BANDS: [f32; 2] = [250.0, 4_000.0];

/// The stretches of time a comparison splits the spectrogram into, at most.
const STRETCHES: usize = 16;

/// The octaves a comparison splits frequency into: centered on 1 kHz times 2 to these powers,
/// 31.25 Hz to 16 kHz. Rows beyond them count in the nearest.
const OCTAVES: RangeInclusive<i32> = -5..=4;

/// The mean difference, in dB, at which a part of a comparison differs.
const DIFFERS_DB: f32 = 6.0;

/// The difference, in dB, that colors a pixel of a comparison fully.
const FULL_DIFFERENCE: f32 = 30.0;

/// A comparison's colors where the sound is louder than the one it's compared with, and quieter.
const LOUDER: [f32; 3] = [255.0, 150.0, 40.0];
const QUIETER: [f32; 3] = [40.0, 190.0, 255.0];

/// The brightest gray of a comparison's pixels that match, at full scale.
const MATCHED_GRAY: f32 = 60.0;

/// A sound's spectrogram: RGBA8 pixels, rows top first, and what the sound measures.
///
/// gg-api's [`Spectrogram`](gg_api::Spectrogram) says how the image reads.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundImage {
    /// Columns and rows.
    pub size: [u32; 2],
    pub pixels: Vec<u8>,
    /// Each pixel's level in dBFS, rows top first: the loudest bin of its row in its column's
    /// windows, [`SoundFacts::FLOOR_DB`] for silence or quieter.
    pub levels: Vec<f32>,
    /// What it shows, within the sound's.
    pub span: SoundSpan,
    /// The seconds a frame of the spectrum takes: wider sees pitch finer, narrower time.
    pub window: f64,
    /// What the span's frames measure. Its `low_hz` and `high_hz` are the span's.
    pub facts: SoundFacts,
}

/// Part of a sound in time and frequency, as a spectrogram shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoundSpan {
    /// From and to, in seconds from the sound's start, left to right.
    pub seconds: [f64; 2],
    /// From and to in Hz, bottom to top, spaced evenly in octaves.
    pub hz: [f32; 2],
}

/// Two sounds drawn over the same span, and where they differ ([`DecodedSound::compare`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    /// The sound's spectrogram and the one it's compared with, of the same span, size and window.
    pub images: [SoundImage; 2],
    /// Where they differ, RGBA8 pixels, rows top first: gg-api's
    /// [`Spectrogram`](gg_api::Spectrogram) says how they read.
    pub pixels: Vec<u8>,
    pub compared: Compared,
}

/// A sound's file decoded whole, or a sound file's take 0 rendered, to see and listen to. Clones
/// share its frames.
#[derive(Clone)]
pub struct DecodedSound {
    pub(crate) data: StaticSoundData,
    pub(crate) files: Vec<PathBuf>,
}

impl fmt::Debug for DecodedSound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedSound")
            .field("frames", &self.data.frames.len())
            .field("rate", &self.data.sample_rate)
            .finish()
    }
}

impl DecodedSound {
    /// Decodes the sound's file in `bytes`, read from `path`, as a sound is: WAV, Ogg Vorbis, FLAC
    /// or MP3, or a sound file, whose take 0 it holds. A sound file's recordings are read from
    /// the disk.
    ///
    /// # Errors
    ///
    /// - `asset.bad_sound`: the file doesn't decode or render, or comes to more than a sound may
    ///   hold, some 6 minutes at 48 kHz.
    pub fn decode(path: &Path, bytes: Vec<u8>) -> Result<Self> {
        let name = path.file_stem().map(|stem| stem.to_string_lossy());
        let name = name.unwrap_or_default();
        let decoded = decode_file(&name, path, bytes, &Files::default(), MAX_SOUND_FRAMES)?;
        let mut data = decoded.data;
        if let [first, _, ..] = *decoded.takes {
            data.frames = data.frames[..first].into();
        }
        Ok(Self {
            data,
            files: decoded.files,
        })
    }

    /// Like [`decode`](Self::decode), reading recordings through `files` and confining them to
    /// `root`.
    pub(crate) fn decode_within(
        path: &Path,
        bytes: Vec<u8>,
        files: &Files,
        root: &Path,
    ) -> Result<Self> {
        let name = path.file_stem().map(|stem| stem.to_string_lossy());
        let name = name.unwrap_or_default();
        let decoded = decode_file_within(&name, path, bytes, files, root, MAX_SOUND_FRAMES)?;
        let mut data = decoded.data;
        if let [first, _, ..] = *decoded.takes {
            data.frames = data.frames[..first].into();
        }
        Ok(Self {
            data,
            files: decoded.files,
        })
    }

    /// Checks that `given` resolves inside `root`, returning `root` joined with the relative path.
    pub(crate) fn confine_to_root(root: &Path, given: &Path) -> Result<PathBuf> {
        super::synth::confine_to_root(root, given)
    }

    /// A sound of `frames` at `rate` frames a second, read from no file.
    pub fn from_frames(rate: u32, frames: Vec<Frame>) -> Self {
        Self {
            data: StaticSoundData {
                sample_rate: rate,
                frames: frames.into(),
                settings: Default::default(),
                slice: None,
            },
            files: Vec::new(),
        }
    }

    /// Its frames as a WAV file's bytes: 16-bit PCM, two channels, at its rate. Samples beyond
    /// full scale are clipped.
    pub fn wav(&self) -> Vec<u8> {
        let frames = &self.data.frames;
        let rate = self.data.sample_rate;
        // A WAV's sizes are 32-bit: a sound's most frames are far below them.
        let data = u32::try_from(frames.len() * 4).unwrap_or(u32::MAX - 36);
        let mut bytes = Vec::with_capacity(44 + frames.len() * 4);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        // The format's length; PCM, two channels; frames and bytes a second; bytes a frame and
        // bits a sample.
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&[1, 0, 2, 0]);
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 4).to_le_bytes());
        bytes.extend_from_slice(&[4, 0, 16, 0]);
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        let sample = |value: f32| roundf(value.clamp(-1.0, 1.0) * 32_767.0) as i16;
        for frame in frames.iter() {
            bytes.extend_from_slice(&sample(frame.left).to_le_bytes());
            bytes.extend_from_slice(&sample(frame.right).to_le_bytes());
        }
        bytes
    }

    /// The files it was read from, its own first: a sound file's recordings follow.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Frames a second.
    pub fn rate(&self) -> u32 {
        self.data.sample_rate
    }

    /// Its length in seconds.
    pub fn seconds(&self) -> f64 {
        let rate = self.rate();
        if rate == 0 {
            return 0.0;
        }
        self.data.frames.len() as f64 / f64::from(rate)
    }

    /// All of it: its length, from 20 Hz, or its window's bin if wider, to half its rate.
    pub fn whole(&self) -> SoundSpan {
        let rate = self.rate().max(1) as f32;
        let high = (rate / 2.0).max(f32::MIN_POSITIVE);
        let cent = powf(2.0, 1.0 / 1_200.0);
        let low = LOWEST.max(rate / WINDOW as f32).min(high / cent);
        SoundSpan {
            seconds: [0.0, self.seconds()],
            hz: [low, high],
        }
    }

    /// `span`, kept within [`whole`](Self::whole): at least a frame long and a cent high.
    pub fn within(&self, span: SoundSpan) -> SoundSpan {
        kept(span, self.whole(), self.rate())
    }

    /// What this sound and `against` both cover: from 0 to the longer one's end, over the
    /// frequencies both have.
    pub fn shared(&self, against: &Self) -> SoundSpan {
        let [ours, theirs] = [self.whole(), against.whole()];
        let cent = powf(2.0, 1.0 / 1_200.0);
        let high = ours.hz[1].min(theirs.hz[1]).max(f32::MIN_POSITIVE);
        let low = ours.hz[0].max(theirs.hz[0]).min(high / cent);
        SoundSpan {
            seconds: [0.0, ours.seconds[1].max(theirs.seconds[1])],
            hz: [low, high],
        }
    }

    /// `span`, kept within what this sound and `against` both cover ([`shared`](Self::shared)):
    /// at least a frame of the faster rate long and a cent high.
    pub fn within_shared(&self, against: &Self, span: SoundSpan) -> SoundSpan {
        kept(span, self.shared(against), self.rate().max(against.rate()))
    }

    /// Draws `span` of it (kept [`within`](Self::within) it) `size` pixels across and down.
    ///
    /// Zoomed in frequency more than in time, a frame of the spectrum takes more samples, so it
    /// sees pitch finer; zoomed in time more, fewer, so it sees time finer. The whole sound takes
    /// 2,048 samples. An image's frames take at most 2²⁴ samples in all, so a wide image's
    /// windows are narrower, and fewer a column.
    ///
    /// # Panics
    ///
    /// - A side of `size` is 0.
    pub fn draw(&self, size: [u32; 2], span: SoundSpan) -> SoundImage {
        let zone = gg_core::zone!();
        zone.text("a sound's spectrogram");
        assert!(
            size.iter().all(|&side| side > 0),
            "a spectrogram of no area"
        );
        let span = self.within(span);
        let window = window(self.whole(), size, span);
        draw(&self.data.frames, self.rate(), size, span, window)
    }

    /// Draws `span` of this sound and of `against`, kept within what both cover
    /// ([`within_shared`](Self::within_shared)), `size` pixels across and down, and compares them.
    ///
    /// Both take the same window as [`draw`](Self::draw) would for the span both cover, and read
    /// silence past their ends. gg-api's [`Compared`] says what the comparison measures.
    ///
    /// # Panics
    ///
    /// - A side of `size` is 0.
    pub fn compare(&self, against: &Self, size: [u32; 2], span: SoundSpan) -> Comparison {
        let zone = gg_core::zone!();
        zone.text("two sounds' spectrograms compared");
        assert!(
            size.iter().all(|&side| side > 0),
            "a spectrogram of no area"
        );
        let span = self.within_shared(against, span);
        let window = window(self.shared(against), size, span);
        let images =
            [self, against].map(|sound| draw(&sound.data.frames, sound.rate(), size, span, window));
        let (pixels, compared) = differ(&images);
        Comparison {
            images,
            pixels,
            compared,
        }
    }
}

/// A sound drawn once to compare others of one length with, as [`DecodedSound::compare`] does
/// with it as `against`.
pub(super) struct Drawn {
    pub(super) image: SoundImage,
    window: usize,
}

impl DecodedSound {
    /// This sound drawn `size` pixels across and down, to compare with sounds as long as `like`.
    pub(super) fn drawn(&self, like: &Self, size: [u32; 2]) -> Drawn {
        let span = like.within_shared(self, like.shared(self));
        let window = window(like.shared(self), size, span);
        Drawn {
            image: draw(&self.data.frames, self.rate(), size, span, window),
            window,
        }
    }

    /// This sound compared with `against`, as [`compare`](Self::compare) would over the whole of
    /// both: its own image and what it measures.
    pub(super) fn compared(&self, against: &Drawn) -> (SoundImage, Compared) {
        let image = &against.image;
        let ours = draw(
            &self.data.frames,
            self.rate(),
            image.size,
            image.span,
            against.window,
        );
        let images = [ours, image.clone()];
        let (_, compared) = differ(&images);
        let [ours, _] = images;
        (ours, compared)
    }
}

/// `span`, kept within `whole`: at least a frame at `rate` long and a cent high.
fn kept(span: SoundSpan, whole: SoundSpan, rate: u32) -> SoundSpan {
    let frame = 1.0 / f64::from(rate.max(1));
    let length = if whole.seconds[1].is_finite() {
        whole.seconds[1].max(frame)
    } else {
        frame
    };
    let max_from = (length - frame).max(0.0);
    let from = if span.seconds[0].is_finite() {
        span.seconds[0].clamp(0.0, max_from)
    } else {
        0.0
    };
    let min_to = (from + frame).min(length);
    let to = if span.seconds[1].is_finite() {
        span.seconds[1].clamp(min_to, length)
    } else {
        length
    };
    // A cent is 1/1200 of an octave.
    let cent = powf(2.0, 1.0 / 1_200.0);
    let high_bound = if whole.hz[1].is_finite() {
        whole.hz[1].max(f32::MIN_POSITIVE)
    } else {
        LOWEST * cent
    };
    let max_low = (high_bound / cent).max(f32::MIN_POSITIVE).min(high_bound);
    let low_bound = if whole.hz[0].is_finite() {
        whole.hz[0].clamp(f32::MIN_POSITIVE, max_low)
    } else {
        max_low
    };
    let low = if span.hz[0].is_finite() {
        span.hz[0].clamp(low_bound, max_low)
    } else {
        low_bound
    };
    let min_high = (low * cent).min(high_bound);
    let high = if span.hz[1].is_finite() {
        span.hz[1].clamp(min_high, high_bound)
    } else {
        high_bound
    };
    SoundSpan {
        seconds: [from, to],
        hz: [low, high],
    }
}

/// The samples a frame of the spectrum takes for `span` of a sound that covers `whole`, drawn
/// `size` pixels across and down.
fn window(whole: SoundSpan, size: [u32; 2], span: SoundSpan) -> usize {
    let length = |span: &SoundSpan| span.seconds[1] - span.seconds[0];
    let octaves = |span: &SoundSpan| f64::from(log2f(span.hz[1] / span.hz[0]));
    let time = whole.seconds[1].max(length(&span)) / length(&span);
    let pitch = octaves(&whole) / octaves(&span);
    let samples = WINDOW as f64 * pitch / time;
    // At least a window a column.
    let widest = (MOST_SAMPLES / size[0] as usize).max(WINDOWS[0]);
    let most = WINDOWS[1].min(1 << widest.ilog2());
    let [fewest, most] = [WINDOWS[0], most].map(|n| f64::from(n.trailing_zeros()));
    let log_samples = log2(samples);
    let power = if log_samples.is_finite() {
        log_samples.round().clamp(fewest, most)
    } else {
        fewest
    };
    1 << power as u32
}

/// The rows, top first, of an image `height` rows high over `hz` that the dashed lines mark.
fn guide_rows([low_hz, high_hz]: [f32; 2], height: usize) -> Vec<usize> {
    let octaves = log2f(high_hz / low_hz);
    if !(octaves > 0.0 && octaves.is_finite()) {
        return Vec::new();
    }
    (GUIDES.iter())
        .filter(|&&guide| (low_hz..high_hz).contains(&guide))
        .map(|&guide| {
            let row = ((log2f(guide / low_hz) / octaves * height as f32) as usize).min(height - 1);
            height - 1 - row
        })
        .collect()
}

/// A guide's dash dims `color` at `column`: dashes 4 pixels long.
fn dashed(color: [u8; 3], column: usize) -> [u8; 3] {
    if (column / 4).is_multiple_of(2) {
        color.map(|channel| channel / 2 + 64)
    } else {
        color
    }
}

/// Decodes the sound file in `bytes`, read from `path`, and draws its whole spectrogram `size`
/// pixels across and down.
///
/// The file is WAV, Ogg Vorbis, FLAC or MP3, or a sound file, decoded as
/// [`DecodedSound::decode`] does.
///
/// # Errors
///
/// - `asset.bad_sound`: the file doesn't decode, or decodes to more than a sound may hold, some 6
///   minutes at 48 kHz.
///
/// # Panics
///
/// - A side of `size` is 0.
pub fn spectrogram(path: &Path, bytes: Vec<u8>, size: [u32; 2]) -> Result<SoundImage> {
    let sound = DecodedSound::decode(path, bytes)?;
    Ok(sound.draw(size, sound.whole()))
}

/// The spectrogram of `span` of `frames` at `rate` frames a second, `size` pixels across and
/// down, a frame of the spectrum taking `n` samples.
///
/// Windows at the span's edges read the frames beyond it, and silence beyond the sound.
fn draw(frames: &[Frame], rate: u32, size: [u32; 2], span: SoundSpan, n: usize) -> SoundImage {
    let [width, height] = size.map(|side| side as usize);
    let fft = Fft::new(n);
    let effective_rate = rate.max(1);
    let hz = effective_rate as f32 / n as f32;
    let [low_hz, high_hz] = span.hz;
    // Each row's frequency, bottom up, spaced evenly in octaves.
    let octaves = log2f(high_hz / low_hz);
    let row_hz = |row: usize| low_hz * powf(2.0, octaves * row as f32 / height as f32);
    // The bins each row takes the loudest of: those between its frequency and the next row's, or
    // the one nearest its middle.
    let rows: Vec<(usize, usize)> = (0..height)
        .map(|row| {
            let [from, to] = [row, row + 1].map(|row| row_hz(row) / hz);
            let middle = (row_hz(row) * powf(2.0, octaves / (2.0 * height as f32)) / hz).round();
            let (from, to) = if to.round() > from.round() {
                (from.round() as usize, to.round() as usize)
            } else {
                (middle as usize, middle as usize + 1)
            };
            (from.min(n / 2), to.clamp(from.min(n / 2) + 1, n / 2 + 1))
        })
        .collect();
    let guides = guide_rows(span.hz, height);
    let mut pixels = vec![0; width * height * 4];
    let mut levels = vec![SoundFacts::FLOOR_DB; width * height];
    // Energy by bin over every window drawn, for the spectrum's facts.
    let mut energy = vec![0.0f64; n / 2 + 1];
    let mut loudest = vec![0.0f32; n / 2 + 1];
    let mut window = vec![(0.0, 0.0); n];
    let rate_f = f64::from(effective_rate);
    let [first, last] = span.seconds.map(|seconds| seconds * rate_f);
    let frame_at = |column: usize| first + (last - first) * column as f64 / width as f64;
    let most = (MOST_SAMPLES / (width * n)).clamp(1, PER_COLUMN);
    for column in 0..width {
        let [start, end] = [column, column + 1].map(frame_at);
        let windows = (((end - start) / (n / 2) as f64).ceil() as usize).clamp(1, most);
        loudest.fill(0.0);
        for at in 0..windows {
            // Each window's middle, evenly through the column.
            let middle = start + (end - start) * (2 * at + 1) as f64 / (2 * windows) as f64;
            let begin = middle.round() as isize - n as isize / 2;
            for (offset, slot) in window.iter_mut().enumerate() {
                let frame = usize::try_from(begin + offset as isize).ok();
                let frame = frame.and_then(|frame| frames.get(frame));
                let mono = frame.map_or(0.0, |frame| (frame.left + frame.right) / 2.0);
                *slot = (mono * fft.hann[offset], 0.0);
            }
            fft.transform(&mut window);
            for (bin, &(re, im)) in window[..=n / 2].iter().enumerate() {
                let power = re * re + im * im;
                energy[bin] += f64::from(power);
                loudest[bin] = loudest[bin].max(power);
            }
        }
        let [from, to] = [start.floor(), end.ceil()].map(|at| (at as usize).min(frames.len()));
        let clipped = frames[from..to.max(from)]
            .iter()
            .any(|frame| frame.left.abs() >= FULL_SCALE || frame.right.abs() >= FULL_SCALE);
        for (row, &(from, to)) in rows.iter().enumerate() {
            let power = loudest[from..to].iter().copied().fold(0.0, f32::max);
            // A full-scale sine's bin has the window's sum over 2 as its magnitude: 0 dBFS.
            let amplitude = 2.0 * power.sqrt() / fft.sum;
            let shown = height - 1 - row;
            let level = decibels(amplitude);
            levels[shown * width + column] = level;
            let mut color = colormap((level - QUIETEST) / -QUIETEST);
            if guides.contains(&shown) {
                color = dashed(color, column);
            }
            if clipped && shown < 2 {
                color = [255, 0, 0];
            }
            let at = (shown * width + column) * 4;
            pixels[at..at + 4].copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
    let [from, to] = [first.floor(), last.ceil()].map(|at| (at as usize).min(frames.len()));
    let facts = facts(&frames[from..to.max(from)], rate, n, &energy, span.hz);
    SoundImage {
        size,
        pixels,
        levels,
        span,
        window: n as f64 / rate_f,
        facts,
    }
}

/// A part of a comparison: a stretch of time over an octave.
#[derive(Clone, Copy, Default)]
struct Part {
    /// The differences' sum, and their sizes', over the pixels that count.
    sum: f64,
    size: f64,
    count: usize,
    /// Where each sound is loudest in it, louder than [`QUIETEST`]: its level, column and row.
    loudest: [Option<(f32, usize, usize)>; 2],
}

impl Part {
    fn mean(&self) -> f32 {
        (self.sum / self.count.max(1) as f64) as f32
    }

    /// How it differs, if it does: 1 where the sound is louder, -1 quieter, and 0 as loud with
    /// its energy elsewhere, as at another pitch.
    fn differs(&self) -> Option<i8> {
        let size = (self.size / self.count.max(1) as f64) as f32;
        let mean = self.mean();
        (self.count > 0 && size >= DIFFERS_DB).then_some(if mean > DIFFERS_DB / 2.0 {
            1
        } else if mean < -DIFFERS_DB / 2.0 {
            -1
        } else {
            0
        })
    }

    /// Adds `other`'s pixels.
    fn add(&mut self, other: &Self) {
        self.sum += other.sum;
        self.size += other.size;
        self.count += other.count;
        for (ours, theirs) in self.loudest.iter_mut().zip(other.loudest) {
            if theirs.is_some_and(|theirs| ours.is_none_or(|ours| theirs.0 > ours.0)) {
                *ours = theirs;
            }
        }
    }
}

/// Where two spectrograms of one span and size differ: the pixels that show it, and what it
/// measures.
fn differ(images: &[SoundImage; 2]) -> (Vec<u8>, Compared) {
    let [ours, theirs] = images;
    let [width, height] = ours.size.map(|side| side as usize);
    let span = ours.span;
    let octaves = log2f(span.hz[1] / span.hz[0]);
    // Each row's middle frequency, from its position up, as a fraction of a row.
    let hz_at = |up: f32| span.hz[0] * powf(2.0, octaves * (up + 0.5) / height as f32);
    let stretches = STRETCHES.min(width);
    let octave_of = |shown: usize| {
        let octave = roundf(log2f(hz_at((height - 1 - shown) as f32) / 1_000.0)) as i32;
        (octave.clamp(*OCTAVES.start(), *OCTAVES.end()) - OCTAVES.start()) as usize
    };
    let mut parts = vec![Part::default(); stretches * OCTAVES.count()];
    let guides = guide_rows(span.hz, height);
    let mut pixels = vec![0; width * height * 4];
    let (mut total, mut counted) = (0.0, 0);
    for shown in 0..height {
        let octave = octave_of(shown);
        for column in 0..width {
            let at = shown * width + column;
            let levels = [ours.levels[at], theirs.levels[at]].map(|level| level.max(QUIETEST));
            let louder = levels[0].max(levels[1]);
            let difference = levels[0] - levels[1];
            let gray = MATCHED_GRAY * (louder - QUIETEST) / -QUIETEST;
            let toward = if difference >= 0.0 { LOUDER } else { QUIETER };
            let full = (difference.abs() / FULL_DIFFERENCE).min(1.0);
            let mut color = [0, 1, 2].map(|c| roundf(gray + (toward[c] - gray) * full) as u8);
            if guides.contains(&shown) {
                color = dashed(color, column);
            }
            pixels[at * 4..at * 4 + 4].copy_from_slice(&[color[0], color[1], color[2], 255]);
            if louder <= QUIETEST {
                continue;
            }
            total += f64::from(difference.abs());
            counted += 1;
            let part = &mut parts[octave * stretches + column * stretches / width];
            part.sum += f64::from(difference);
            part.size += f64::from(difference.abs());
            part.count += 1;
            for (loudest, level) in part.loudest.iter_mut().zip(levels) {
                if level > QUIETEST && loudest.is_none_or(|(most, ..)| level > most) {
                    *loudest = Some((level, column, shown));
                }
            }
        }
    }
    // Neighboring parts that differ the same way join in a region.
    let mut joined = vec![false; parts.len()];
    let mut regions = Vec::new();
    for first in 0..parts.len() {
        let way = parts[first].differs();
        if joined[first] || way.is_none() {
            continue;
        }
        let mut region = Part::default();
        let [mut stretch, mut octave] = [[usize::MAX, 0]; 2];
        let mut next = vec![first];
        joined[first] = true;
        while let Some(at) = next.pop() {
            region.add(&parts[at]);
            let [s, o] = [at % stretches, at / stretches];
            stretch = [stretch[0].min(s), stretch[1].max(s)];
            octave = [octave[0].min(o), octave[1].max(o)];
            let neighbors = [
                (s > 0).then(|| at - 1),
                (s + 1 < stretches).then_some(at + 1),
                (o > 0).then(|| at - stretches),
                (at + stretches < parts.len()).then_some(at + stretches),
            ];
            for near in neighbors.into_iter().flatten() {
                let part = &parts[near];
                if !joined[near] && part.differs() == way {
                    joined[near] = true;
                    next.push(near);
                }
            }
        }
        let length = span.seconds[1] - span.seconds[0];
        let seconds = [stretch[0], stretch[1] + 1].map(|stretch| {
            let column = (stretch * width).div_ceil(stretches);
            span.seconds[0] + length * column as f64 / width as f64
        });
        let edge = |octave: usize, side: f32| {
            let power = (octave as i32 + OCTAVES.start()) as f32 + side;
            (1_000.0 * powf(2.0, power)).clamp(span.hz[0], span.hz[1])
        };
        let loudest_hz = [0, 1].map(|which| {
            region.loudest[which].map_or(0.0, |(_, column, shown)| {
                let levels = &images[which].levels;
                let level = |shown: usize| levels[shown * width + column];
                let up = (height - 1 - shown) as f32;
                // A parabola through the row and its neighbors places the peak between rows.
                let between = if shown > 0 && shown + 1 < height {
                    let [above, middle, below] = [shown - 1, shown, shown + 1].map(level);
                    let curve = below - 2.0 * middle + above;
                    if curve < 0.0 {
                        (0.5 * (below - above) / curve).clamp(-0.5, 0.5)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                hz_at(up + between)
            })
        });
        let cents = match loudest_hz {
            [ours, theirs] if ours > 0.0 && theirs > 0.0 => 1_200.0 * log2f(ours / theirs),
            _ => 0.0,
        };
        regions.push(SoundRegion {
            seconds,
            hz: [edge(octave[0], -0.5), edge(octave[1], 0.5)],
            level_db: region.mean(),
            share: if total > 0.0 {
                (region.size / total) as f32
            } else {
                0.0
            },
            loudest_hz,
            cents,
        });
    }
    regions.sort_by(|a, b| b.share.total_cmp(&a.share));
    let more = regions.len().saturating_sub(MOST_REGIONS);
    regions.truncate(MOST_REGIONS);
    let compared = Compared {
        against: theirs.facts.clone(),
        distance_db: (total / counted.max(1) as f64) as f32,
        regions,
        more: more as u32,
    };
    (pixels, compared)
}

/// What `frames` at `rate` measure, with `energy` by bin of windows of `n` samples over the
/// windows drawn, and the spectrogram's lowest and highest frequencies.
fn facts(
    frames: &[Frame],
    rate: u32,
    n: usize,
    energy: &[f64],
    [low_hz, high_hz]: [f32; 2],
) -> SoundFacts {
    let samples = || frames.iter().flat_map(|frame| [frame.left, frame.right]);
    let peak = samples().map(f32::abs).fold(0.0, f32::max);
    let squares: f64 = samples().map(|sample| f64::from(sample * sample)).sum();
    let rms = (squares / (2 * frames.len()).max(1) as f64).sqrt() as f32;
    let clipped = samples()
        .filter(|sample| sample.abs() >= FULL_SCALE)
        .count() as u64;
    let audible = |frame: &Frame| frame.left.abs().max(frame.right.abs()) >= AUDIBLE;
    let first = frames.iter().position(audible).unwrap_or(frames.len());
    let last = frames.iter().rposition(audible).map_or(0, |last| last + 1);
    let seconds = |frames: usize| {
        if rate == 0 {
            0.0
        } else {
            frames as f64 / f64::from(rate)
        }
    };
    let hz = rate as f32 / n as f32;
    // The bin at 0 Hz is an offset, not a sound.
    let heard = || energy.iter().enumerate().skip(1);
    let total: f64 = heard().map(|(_, &energy)| energy).sum();
    let loudest = heard().max_by(|a, b| a.1.total_cmp(b.1));
    let loudest_hz = loudest
        .filter(|_| total > 0.0)
        .map_or(0.0, |(bin, _)| bin as f32 * hz);
    let weighted: f64 = heard().map(|(bin, &energy)| bin as f64 * energy).sum();
    let centroid_hz = if total > 0.0 {
        (weighted / total) as f32 * hz
    } else {
        0.0
    };
    let mut bands = [0.0; 3];
    if total > 0.0 {
        for (bin, &energy) in heard() {
            let band = BANDS
                .iter()
                .filter(|&&edge| bin as f32 * hz >= edge)
                .count();
            bands[band] += energy / total;
        }
    }
    SoundFacts {
        seconds: seconds(frames.len()),
        rate,
        peak_db: decibels(peak),
        rms_db: decibels(rms),
        clipped,
        silent: [
            seconds(first),
            seconds(frames.len().saturating_sub(last.max(first))),
        ],
        loudest_hz,
        centroid_hz,
        bands: bands.map(|share| share as f32),
        low_hz,
        high_hz,
    }
}

/// `amplitude`'s level in dBFS, no lower than [`SoundFacts::FLOOR_DB`].
fn decibels(amplitude: f32) -> f32 {
    if amplitude > 0.0 {
        (20.0 * log10f(amplitude)).max(SoundFacts::FLOOR_DB)
    } else {
        SoundFacts::FLOOR_DB
    }
}

/// The color of level `t`, from 0 for the quietest to 1 for full scale: black, purple, red,
/// orange, then pale yellow, close to matplotlib's inferno.
fn colormap(t: f32) -> [u8; 3] {
    const STOPS: [[f32; 3]; 5] = [
        [0.0, 0.0, 4.0],
        [87.0, 16.0, 110.0],
        [188.0, 55.0, 84.0],
        [249.0, 142.0, 9.0],
        [252.0, 255.0, 164.0],
    ];
    let along = t.clamp(0.0, 1.0) * (STOPS.len() - 1) as f32;
    let at = (along as usize).min(STOPS.len() - 2);
    let (a, b, part) = (STOPS[at], STOPS[at + 1], along - at as f32);
    [0, 1, 2].map(|channel| (a[channel] + (b[channel] - a[channel]) * part).round() as u8)
}

/// A radix-2 fast Fourier transform of one size, with its Hann window.
pub(super) struct Fft {
    /// `e^(-2πik/n)` for `k` below `n / 2`.
    twiddles: Vec<(f32, f32)>,
    /// The window: Hann's, unless made [`windowed`](Self::windowed).
    pub(super) hann: Vec<f32>,
    /// The window's sum.
    pub(super) sum: f32,
}

impl Fft {
    /// For `n` samples, a power of 2.
    pub(super) fn new(n: usize) -> Self {
        Self::windowed(n, |turn| 0.5 - 0.5 * cosf(turn))
    }

    /// For `n` samples, a power of 2, its window `window` of each sample's turn, from 0 to 2π
    /// over the window, in place of Hann's.
    pub(super) fn windowed(n: usize, window: impl Fn(f32) -> f32) -> Self {
        debug_assert!(n.is_power_of_two());
        let turn = |k: usize| core::f32::consts::TAU * k as f32 / n as f32;
        let twiddles = (0..n / 2)
            .map(|k| (cosf(turn(k)), -sinf(turn(k))))
            .collect();
        let hann: Vec<f32> = (0..n).map(|k| window(turn(k))).collect();
        let sum = hann.iter().sum();
        Self {
            twiddles,
            hann,
            sum,
        }
    }

    /// Transforms `values`, complex as `(re, im)`, in place.
    pub(super) fn transform(&self, values: &mut [(f32, f32)]) {
        let n = values.len();
        // Bit-reversed order.
        let bits = n.trailing_zeros();
        for at in 0..n {
            let to = at.reverse_bits() >> (usize::BITS - bits);
            if at < to {
                values.swap(at, to);
            }
        }
        let mut half = 1;
        while half < n {
            let stride = n / (2 * half);
            for start in (0..n).step_by(2 * half) {
                for k in 0..half {
                    let (wr, wi) = self.twiddles[k * stride];
                    let (br, bi) = values[start + k + half];
                    let turned = (br * wr - bi * wi, br * wi + bi * wr);
                    let (ar, ai) = values[start + k];
                    values[start + k] = (ar + turned.0, ai + turned.1);
                    values[start + k + half] = (ar - turned.0, ai - turned.1);
                }
            }
            half *= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `frames` at 48 kHz, drawn whole `size` pixels across and down.
    fn draw_whole(frames: &[Frame], size: [u32; 2]) -> SoundImage {
        let sound = decoded(frames);
        sound.draw(size, sound.whole())
    }

    /// `frames` at 48 kHz, as decoded.
    fn decoded(frames: &[Frame]) -> DecodedSound {
        DecodedSound {
            data: StaticSoundData {
                sample_rate: 48_000,
                frames: frames.into(),
                settings: Default::default(),
                slice: None,
            },
            files: Vec::new(),
        }
    }

    /// `seconds` of a sine of `hz` at `amplitude`, at 48 kHz.
    fn sine(hz: f32, amplitude: f32, seconds: f32) -> Vec<Frame> {
        let count = (48_000.0 * seconds) as usize;
        (0..count)
            .map(|at| {
                let turn = core::f32::consts::TAU * hz * at as f32 / 48_000.0;
                Frame::from_mono(amplitude * sinf(turn))
            })
            .collect()
    }

    /// The row a frequency shows at, top first.
    fn row_of(facts: &SoundFacts, height: usize, hz: f32) -> usize {
        let octaves = log2f(facts.high_hz / facts.low_hz);
        height - 1 - (log2f(hz / facts.low_hz) / octaves * height as f32) as usize
    }

    fn pixel(image: &SoundImage, column: usize, row: usize) -> [u8; 4] {
        let at = (row * image.size[0] as usize + column) * 4;
        image.pixels[at..at + 4].try_into().expect("a pixel")
    }

    /// A full-scale sine measures 0 dBFS at its peak and -3 at its RMS, at its own frequency, and
    /// draws bright at its row and dark far from it.
    #[test]
    fn a_sine_is_seen_at_its_frequency() {
        let frames = sine(1_000.0, 0.5, 1.0);
        let image = draw_whole(&frames, [64, 128]);
        let facts = &image.facts;
        assert!((facts.peak_db - -6.02).abs() < 0.05, "{facts:?}");
        assert!((facts.rms_db - -9.03).abs() < 0.05, "{facts:?}");
        assert!((facts.loudest_hz - 1_000.0).abs() < 25.0, "{facts:?}");
        assert!((facts.centroid_hz - 1_000.0).abs() < 50.0, "{facts:?}");
        assert!(facts.bands[1] > 0.99, "{facts:?}");
        assert_eq!((facts.clipped, facts.seconds, facts.rate), (0, 1.0, 48_000));
        // Its first sample is 0.
        assert_eq!(facts.silent, [1.0 / 48_000.0, 0.0]);
        // Column 30 is between the 1 kHz line's dashes.
        let row = row_of(facts, 128, 1_000.0);
        let bright = pixel(&image, 30, row);
        // -6 dBFS is 0.92 of the way up: pale.
        assert!(bright[0] > 240 && bright[1] > 200, "{bright:?}");
        let dark = pixel(&image, 30, row_of(facts, 128, 60.0));
        assert!(dark[..3].iter().all(|&channel| channel < 30), "{dark:?}");
    }

    /// Silence at either end is measured, and a sound of only silence draws black and measures the
    /// floor.
    #[test]
    fn silence_is_measured() {
        let mut frames = vec![Frame::ZERO; 4_800];
        frames.extend(sine(440.0, 0.5, 0.5));
        frames.extend(vec![Frame::ZERO; 9_600]);
        let facts = draw_whole(&frames, [32, 32]).facts;
        assert!((facts.silent[0] - 0.1).abs() < 0.001, "{facts:?}");
        assert!((facts.silent[1] - 0.2).abs() < 0.001, "{facts:?}");
        let quiet = draw_whole(&[Frame::ZERO; 1_000], [8, 8]);
        let floor = SoundFacts::FLOOR_DB;
        assert_eq!((quiet.facts.peak_db, quiet.facts.rms_db), (floor, floor));
        assert_eq!(quiet.facts.bands, [0.0; 3]);
        assert_eq!(quiet.facts.silent, [1_000.0 / 48_000.0, 0.0]);
        // Columns 4 to 7 are between the guides' dashes.
        for row in 0..8 {
            assert!((4..8).all(|column| pixel(&quiet, column, row) == [0, 0, 4, 255]));
        }
    }

    /// Clipped samples are counted, and their columns are marked red along the top.
    #[test]
    fn clipping_is_counted_and_marked() {
        let mut frames = sine(200.0, 0.5, 1.0);
        for frame in &mut frames[..10] {
            *frame = Frame::from_mono(1.0);
        }
        let image = draw_whole(&frames, [16, 16]);
        assert_eq!(image.facts.clipped, 20);
        assert_eq!(pixel(&image, 0, 0), [255, 0, 0, 255]);
        assert_ne!(pixel(&image, 15, 0), [255, 0, 0, 255]);
    }

    /// A low hum and a high hiss share their energy by band.
    #[test]
    fn bands_share_the_energy() {
        let low = sine(100.0, 0.5, 1.0);
        let high = sine(8_000.0, 0.5, 1.0);
        let mixed: Vec<Frame> = (low.iter().zip(&high)).map(|(a, b)| *a + *b).collect();
        let facts = draw_whole(&mixed, [32, 64]).facts;
        let [lows, mids, highs] = facts.bands;
        assert!(
            (lows - 0.5).abs() < 0.02 && (highs - 0.5).abs() < 0.02,
            "{facts:?}"
        );
        assert!(mids < 0.02, "{facts:?}");
    }

    /// Zoomed in pitch, the window widens and two tones 30 Hz apart part, with a quieter row
    /// between them; zoomed in time it narrows. Each pixel keeps its level.
    #[test]
    fn a_span_zoomed_in_pitch_parts_close_tones() {
        let [low, high] = [sine(1_000.0, 0.25, 1.0), sine(1_030.0, 0.25, 1.0)];
        let both: Vec<Frame> = (low.iter().zip(&high)).map(|(a, b)| *a + *b).collect();
        let sound = decoded(&both);
        let narrow = SoundSpan {
            seconds: [0.25, 0.75],
            hz: [960.0, 1_070.0],
        };
        let image = sound.draw([8, 110], narrow);
        assert_eq!(image.span, narrow);
        assert_eq!(image.window, 16_384.0 / 48_000.0);
        // Rows top first, a row about a hertz high: the tones at 1,030 and 1,000 Hz are rows 40
        // and 70 or so.
        let level = |row: usize| image.levels[row * 8 + 4];
        let peak = |rows: std::ops::Range<usize>| rows.map(level).fold(f32::MIN, f32::max);
        let [upper, lower] = [peak(35..46), peak(65..76)];
        let between = level(55);
        assert!(upper > -16.0 && lower > -16.0, "{upper} {lower}");
        assert!(between < upper - 20.0, "{between} {upper}");
        let whole = sound.draw([8, 110], sound.whole());
        assert_eq!(whole.window, 2_048.0 / 48_000.0);
        let quick = SoundSpan {
            seconds: [0.5, 0.51],
            hz: sound.whole().hz,
        };
        assert_eq!(sound.draw([8, 8], quick).window, 256.0 / 48_000.0);
    }

    /// A span is kept within the sound: at least a frame long, a cent high, and within its
    /// frequencies.
    #[test]
    fn a_span_is_kept_within_the_sound() {
        let sound = decoded(&sine(100.0, 0.5, 0.5));
        let whole = sound.whole();
        assert_eq!(whole.seconds, [0.0, 0.5]);
        assert_eq!(whole.hz, [23.4375, 24_000.0]);
        let kept = sound.within(SoundSpan {
            seconds: [0.7, -1.0],
            hz: [5.0, 1e9],
        });
        let frame = 1.0 / 48_000.0;
        assert_eq!(kept.seconds, [0.5 - frame, 0.5]);
        assert_eq!(kept.hz, whole.hz);
        let flat = sound.within(SoundSpan {
            seconds: [0.1, 0.1],
            hz: [440.0, 440.0],
        });
        assert_eq!(flat.seconds, [0.1, 0.1 + frame]);
        assert!(flat.hz[1] > 440.0 && flat.hz[1] < 440.3, "{flat:?}");
    }

    /// `a` and `b` mixed, frame by frame.
    fn mixed(a: &[Frame], b: &[Frame]) -> Vec<Frame> {
        a.iter().zip(b).map(|(a, b)| *a + *b).collect()
    }

    /// A sound compared with itself differs nowhere: no distance, no regions, and its pixels gray.
    #[test]
    fn a_sound_matches_itself() {
        let sound = decoded(&sine(440.0, 0.5, 0.5));
        let comparison = sound.compare(&sound, [32, 64], sound.whole());
        let compared = &comparison.compared;
        assert_eq!((compared.distance_db, compared.regions.len()), (0.0, 0));
        assert_eq!(compared.against, comparison.images[0].facts);
        let gray = comparison.pixels.as_chunks::<4>().0;
        assert!(gray.iter().all(|p| p[0] == p[1] && p[1] == p[2]));
    }

    /// A tone only the sound has is a region where it's louder, at its time and octave, colored
    /// orange; the shared tone matches. Two sounds share the longer one's length.
    #[test]
    fn a_tone_only_one_has_is_named() {
        let both = sine(1_000.0, 0.25, 1.0);
        let mut extra = vec![Frame::ZERO; 24_000];
        extra.extend(sine(4_000.0, 0.25, 0.5));
        let ours = decoded(&mixed(&both, &extra));
        let theirs = decoded(&both);
        let short = decoded(&both[..36_000]);
        assert_eq!(short.shared(&ours).seconds, [0.0, 1.0]);
        let size = [64, 128];
        let comparison = ours.compare(&theirs, size, ours.shared(&theirs));
        let compared = &comparison.compared;
        let region = &compared.regions[0];
        assert!(region.level_db > 20.0 && region.share > 0.5, "{compared:?}");
        assert!(
            (region.seconds[0] - 0.5).abs() < 0.07 && region.seconds[1] == 1.0,
            "{region:?}"
        );
        assert!(
            region.hz[0] < 4_000.0 && region.hz[1] > 4_000.0,
            "{region:?}"
        );
        assert!((region.loudest_hz[0] - 4_000.0).abs() < 100.0, "{region:?}");
        assert!(compared.distance_db > 1.0, "{compared:?}");
        let facts = &comparison.images[0].facts;
        let pixel = |column: usize, hz: f32| {
            let at = (row_of(facts, 128, hz) * 64 + column) * 4;
            comparison.pixels[at..at + 3].to_vec()
        };
        let louder = pixel(50, 4_000.0);
        assert!(louder[0] > 200 && louder[2] < 100, "orange: {louder:?}");
        // Column 50 is between the 1 kHz line's dashes.
        let matched = pixel(10, 1_000.0);
        assert!(
            matched[0] == matched[2] && matched[0] > 30,
            "gray: {matched:?}"
        );
    }

    /// A tone a semitone apart differs as loud, by pitch: its cents, seen finer over fewer
    /// octaves.
    #[test]
    fn a_tone_off_pitch_is_named_by_its_cents() {
        let ours = decoded(&sine(1_000.0, 0.5, 1.0));
        let theirs = decoded(&sine(1_059.46, 0.5, 1.0));
        let close = SoundSpan {
            seconds: [0.0, 1.0],
            hz: [800.0, 1_300.0],
        };
        let comparison = ours.compare(&theirs, [32, 200], close);
        assert_eq!(comparison.images[0].window, 16_384.0 / 48_000.0);
        let region = &comparison.compared.regions[0];
        assert!(region.level_db.abs() < 3.0, "{region:?}");
        assert!((region.cents + 100.0).abs() < 10.0, "{region:?}");
        assert!(region.share > 0.9, "{region:?}");
    }

    /// A file decodes and draws, and one that isn't audio fails as a sound would.
    #[test]
    fn files_decode_or_fail() {
        let samples: Vec<i16> = (0..4_800)
            .map(|at| ((at % 48) as i16 - 24) * 1_000)
            .collect();
        let wav = super::super::tests::wav(&samples);
        let image = spectrogram(Path::new("sounds/buzz.wav"), wav, [20, 10]).expect("drawn");
        assert_eq!(image.size, [20, 10]);
        assert_eq!(image.pixels.len(), 20 * 10 * 4);
        assert!(
            (image.facts.loudest_hz - 1_000.0).abs() < 25.0,
            "{:?}",
            image.facts
        );
        let error = spectrogram(Path::new("x.wav"), b"noise".to_vec(), [4, 4]).unwrap_err();
        assert_eq!(error.code(), "asset.bad_sound");
    }

    #[test]
    fn degenerate_low_sample_rates_do_not_panic_in_spans_or_drawing() {
        let standard = decoded(&sine(440.0, 0.25, 0.05));
        for rate in [0, 1, 20, 40] {
            let sound = DecodedSound::from_frames(rate, vec![Frame::from_mono(0.25); 64]);
            let span = sound.whole();
            assert!(
                span.hz[0] > 0.0 && span.hz[0] <= span.hz[1],
                "{rate}: {span:?}"
            );
            let clamped = sound.within(span);
            assert!(clamped.hz[0] <= clamped.hz[1], "{rate}: {clamped:?}");
            let image = sound.draw([16, 16], span);
            assert_eq!(image.size, [16, 16]);
            assert_eq!(image.pixels.len(), 16 * 16 * 4);

            let self_cmp = sound.compare(&sound, [16, 16], sound.shared(&sound));
            assert_eq!(self_cmp.pixels.len(), 16 * 16 * 4);
            let mixed = sound.compare(&standard, [16, 16], sound.shared(&standard));
            assert_eq!(mixed.pixels.len(), 16 * 16 * 4);
        }
    }
}
