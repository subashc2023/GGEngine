//! Sound files (`.sound`): sounds described as text and rendered when they load.
//!
//! A sound file is RON. It names the sound's length and its layers, each a tone, noise or a
//! recording, which mix:
//!
//! ```ron
//! // A laser's zap: a saw falling from 1,800 Hz to 200 through a closing low-pass, over a click.
//! Sound(
//!     seconds: 0.35,
//!     variants: 4,
//!     layers: [
//!         Tone(
//!             wave: Saw,
//!             hz: Curve([(0, 1800), (0.35, 200)]),
//!             level: Envelope(attack: 0.002, decay: 0.3, peak: 0.6),
//!             fm: Fm(ratio: 0.5, depth: Range(100, 300)),
//!             filter: LowPass(hz: Curve([(0, 8000), (0.3, 600)])),
//!         ),
//!         Noise(color: Pink, level: Envelope(decay: 0.03, peak: 0.3)),
//!         Recording(file: "click.wav", pitch: Range(0.9, 1.1), level: 0.3),
//!     ],
//! )
//! ```
//!
//! # The sound
//!
//! | Field | What it is | Default |
//! |---|---|---|
//! | `seconds` | A number: the sound's length, more than 0 and at most 30 | Required |
//! | `layers` | The layers, at most 32 | Required |
//! | `level` | A value: the mix's amplitude over time | 1 |
//! | `loops` | Whether its end meets its start, for a [`SoundLoop`](crate::SoundLoop) | false |
//! | `variants` | How many takes it renders, 1 to 16 | 1 |
//! | `seed` | Where the takes' draws start | 0 |
//!
//! # Numbers and values
//!
//! - A **number** is a number, or `Range(LOW, HIGH)`, which each take draws once.
//! - A **value** may also change over the layer's time, in seconds from the layer's start:
//!   - `Curve([(SECONDS, VALUE), ...])`: points of numbers, in order of time, held before the first
//!     and after the last. Frequencies change evenly in octaves between them, and the rest evenly.
//!   - `Envelope(attack, hold, decay, sustain, release, peak)`, numbers: it rises from 0 to `peak`
//!     (1) over `attack` (0), holds for `hold` (0), then falls to `sustain` (0) over `decay`. It
//!     falls to 0 over the layer's last `release` seconds (0). Without `decay` it holds `peak`.
//!     Decays and releases fall by 60 dB over their time, as a struck string or a room does.
//!
//! Amplitudes are linear, as a bus's volume is: 1 full, 0.5 about -6 dB. Pans run from -1, the left
//! only, to 1, the right only; 0 plays both sides at full.
//!
//! # Layers
//!
//! Every layer takes `level` (a value, 1), `pan` (a value, 0), `at` (a number: the seconds from the
//! sound's start it starts at, 0) and `filter` (none).
//!
//! | Layer | Its own fields |
//! |---|---|
//! | `Tone` | `hz`, a value, required; `wave`: `Sine`, `Triangle`, `Saw` or `Square` (`Sine`); `fm`; `seconds`, a number (until the sound ends) |
//! | `Noise` | `color`: `White`, `Pink` or `Brown` (`White`); `seconds`, a number (until the sound ends) |
//! | `Recording` | `file`, a WAV, Ogg Vorbis, FLAC or MP3 file's relative path from the sound file's folder, confined inside the asset root (`asset.outside_root` outside it), required; `pitch`, a number: a rate, 2 an octave up and twice as fast (1) |
//!
//! - `fm` is `Fm(ratio, depth)`: a sine at `ratio` (a number) times the tone's frequency moves the
//!   tone's frequency up and down by `depth` Hz (a value).
//! - `filter` is `LowPass(hz, q)`, `HighPass(hz, q)`, `BandPass(hz, q)` or `Band(low, high)`:
//!   - `hz`, `low` and `high` are values, kept from 10 Hz to just under half the rate; `q` a number
//!     from 0.1 to 40 (0.707, flat).
//!   - A band-pass passes its center at full and falls 6 dB an octave away from it.
//!   - `Band` passes from `low` to `high` and falls 12 dB an octave outside them: a flat high-pass
//!     at `low`, then a flat low-pass at `high`.
//! - A recording keeps its two channels, and plays until its end or the sound's.
//!
//! # Loops
//!
//! With `loops: true`, each layer that plays from the sound's start until its end goes on for
//! [`SEAM`] over the sound's start. It fades out there as it fades in, so wind or fire goes round
//! without a click.
//!
//! - Layers that end sooner, such as a crackle, play as they are. So does a recording that doesn't
//!   last as long past the sound's end.
//! - A tone meets itself if it has a whole number of waves: its `hz` times `seconds`.
//! - A `level` that changes should end at what it starts at.
//!
//! # Rendering
//!
//! A sound file renders at 48 kHz as it loads, the same on every machine: it draws through
//! [`Rng`] and computes through libm. A take draws its ranges in the file's order, so a range added
//! changes the draws after it. Take 0 draws from `seed` itself.
//!
//! Its takes are rendered one after another into one sound. Plays go round them in order, so a
//! sound played twice in a row varies. Spectrograms show take 0.
//!
//! It fails with `asset.bad_sound` if it doesn't read, a number is out of its range, a recording
//! doesn't decode, or its takes come to more frames than a sound holds.

use std::collections::HashMap;
use std::f32::consts::LOG2_10;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gg_core::math::libm::{exp2f, log2f, sinf, tanf};
use gg_core::{Error, Result};
use kira::Frame;
use kira::sound::static_sound::{StaticSoundData, StaticSoundSettings};
use ron::extensions::Extensions;
use ron::value::RawValue;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

use super::decode::{Decoded, decode_bytes};
use crate::Rng;
use crate::codes;
use crate::package::Files;

/// The rate sound files render at, in frames a second.
pub(crate) const RATE: u32 = 48_000;

/// The longest a sound file's sound may be, in seconds.
const MOST_SECONDS: f32 = 30.0;

/// How long a layer's end plays over its start in a sound that loops, in seconds. At most half the
/// sound.
const SEAM: f32 = 0.25;

/// The most takes a sound file renders.
const MOST_VARIANTS: u32 = 16;

/// The most layers a sound file holds.
pub(super) const MOST_LAYERS: usize = 32;

/// The most bytes a recording's file may hold, as a sound's file may.
const MOST_RECORDING: u64 = 16 << 20;

/// Renders the sound file in `bytes`, read from `path`, as sound `name`: its takes one after
/// another, of `most` frames at most in all.
///
/// Its recordings are read through `files`, from the sound file's folder.
pub(super) fn render(
    name: &str,
    path: &Path,
    bytes: &[u8],
    files: &Files,
    most: usize,
) -> Result<Decoded> {
    render_within(name, path, bytes, files, None, most)
}

/// Like [`render`], confining any `Recording` references inside `root` when `root` is `Some`.
pub(super) fn render_within(
    name: &str,
    path: &Path,
    bytes: &[u8],
    files: &Files,
    root: Option<&Path>,
    most: usize,
) -> Result<Decoded> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let bad = |problem: &dyn fmt::Display| {
        let message = format!("sound {name:?} at {} {problem}", path.display());
        Error::new(codes::ASSET_BAD_SOUND, message)
    };
    let text = std::str::from_utf8(bytes).map_err(|_| bad(&"isn't UTF-8 text"))?;
    let options = ron::Options::default().with_default_extension(Extensions::IMPLICIT_SOME);
    let file: SoundFile = (options.from_str(text))
        .map_err(|error| bad(&format_args!("doesn't read as a sound file: {error}")))?;
    let check = |problem: String| bad(&problem);
    if file.layers.len() > MOST_LAYERS {
        return Err(check(format!(
            "has {} layers, more than the {MOST_LAYERS} a sound file holds",
            file.layers.len()
        )));
    }
    if !(1..=MOST_VARIANTS).contains(&file.variants) {
        return Err(check(format!(
            "has {} variants: a sound file renders from 1 to {MOST_VARIANTS}",
            file.variants
        )));
    }
    let folder = path.parent().unwrap_or(Path::new(""));
    let mut recordings = Recordings::default();
    #[cfg(any(feature = "dev", test))]
    let mut read = vec![path.to_path_buf()];
    for layer in &file.layers {
        if let Layer::Recording { file: recorded, .. } = layer {
            let absolute = recorded.is_absolute()
                || recorded
                    .components()
                    .any(|part| matches!(part, Component::Prefix(_) | Component::RootDir));
            if absolute {
                if root.is_some() {
                    let message = format!(
                        "sound {name:?} at {}: its recording {} is outside the asset root",
                        path.display(),
                        recorded.display()
                    );
                    return Err(Error::new(codes::ASSET_OUTSIDE_ROOT, message));
                }
                return Err(bad(&format_args!(
                    "names recording {} by an absolute path: recordings are relative to the sound \
                     file's folder",
                    recorded.display()
                )));
            }
            let at = folder.join(recorded);
            if let std::collections::hash_map::Entry::Vacant(slot) = recordings.0.entry(at) {
                let source = match root {
                    Some(root) => confine_recording(root, slot.key(), files)?,
                    None => slot.key().clone(),
                };
                let frames = recording(name, path, &source, files)?;
                #[cfg(any(feature = "dev", test))]
                read.push(source);
                slot.insert(frames);
            }
        }
    }
    let mut frames = Vec::new();
    let mut takes = Vec::new();
    for take in 0..u64::from(file.variants) {
        let seed = file.seed ^ take.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut draws = Draws {
            rng: Rng::new(seed),
        };
        let rendered = file
            .render(&mut draws, folder, &recordings)
            .map_err(check)?;
        if frames.len() + rendered.len() > most {
            return Err(check(format!(
                "renders to more than {most} frames, the most a sound holds"
            )));
        }
        frames.extend(rendered);
        takes.push(frames.len());
    }
    Ok(Decoded {
        data: StaticSoundData {
            sample_rate: RATE,
            frames: frames.into(),
            settings: StaticSoundSettings::default(),
            slice: None,
        },
        takes: takes.into(),
        #[cfg(any(feature = "dev", test))]
        files: read,
    })
}

/// Checks that `given` resolves inside `root`, returning `root` joined with the relative path.
///
/// Resolves symlinks on existing ancestors and rejects dangling symlinks so a path can neither
/// traverse out of `root` via `..` nor escape via a symlink.
pub(super) fn confine_to_root(root: &Path, given: &Path) -> Result<PathBuf> {
    let outside = || {
        let (given, root) = (given.display(), root.display());
        let message = format!("{given} is outside the asset root {root}");
        Error::new(codes::ASSET_OUTSIDE_ROOT, message)
    };
    let base = fs::canonicalize(root).map_err(|error| outside().with_source(error))?;
    let abs = std::path::absolute(given).map_err(|error| outside().with_source(error))?;
    let resolved = match fs::canonicalize(&abs) {
        Ok(path) => path,
        Err(_) => {
            // Normalize `.` and `..` lexically, canonicalize the deepest existing ancestor, and
            // refuse any remaining component that is a dangling symlink.
            let mut normalized = PathBuf::new();
            for component in abs.components() {
                match component {
                    Component::CurDir => {}
                    Component::ParentDir => {
                        normalized.pop();
                    }
                    part => normalized.push(part),
                }
            }
            let mut existing = normalized.as_path();
            let mut tail = Vec::new();
            let mut canonical = loop {
                if let Ok(path) = fs::canonicalize(existing) {
                    break path;
                }
                let Some(name) = existing.file_name() else {
                    return Err(outside());
                };
                tail.push(name.to_os_string());
                let Some(parent) = existing.parent() else {
                    return Err(outside());
                };
                existing = parent;
            };
            for part in tail.into_iter().rev() {
                canonical.push(part);
                let link = fs::symlink_metadata(&canonical)
                    .is_ok_and(|meta| meta.file_type().is_symlink());
                if link {
                    return Err(outside());
                }
            }
            canonical
        }
    };
    let rest = resolved.strip_prefix(&base).map_err(|_| outside())?;
    if rest.as_os_str().is_empty() {
        return Err(outside());
    }
    Ok(root.join(rest))
}

/// Checks that recording path `at` stays inside `root`, for either a packaged run or the disk.
fn confine_recording(root: &Path, at: &Path, files: &Files) -> Result<PathBuf> {
    if files.packaged().is_some() {
        if files.within(at).is_none() {
            let (at, root) = (at.display(), root.display());
            let message = format!("{at} is outside the asset root {root}");
            return Err(Error::new(codes::ASSET_OUTSIDE_ROOT, message));
        }
        return Ok(at.to_path_buf());
    }
    confine_to_root(root, at)
}

/// Decodes the recording at `path` for sound `name`, whose file is at `sound`, resampled to
/// [`RATE`].
fn recording(name: &str, sound: &Path, path: &Path, files: &Files) -> Result<Arc<[Frame]>> {
    let bad = |problem: String| {
        let message = format!(
            "sound {name:?} at {}: its recording {} {problem}",
            sound.display(),
            path.display()
        );
        Error::new(codes::ASSET_BAD_SOUND, message)
    };
    if crate::assets::has_extension(path, &["sound"]) {
        return Err(bad(
            "is a sound file: a recording is WAV, Ogg Vorbis, FLAC or MP3".to_owned(),
        ));
    }
    let bytes = (files.read(path, MOST_RECORDING + 1))
        .map_err(|error| bad("can't be read".to_owned()).with_source(error))?;
    if bytes.len() as u64 > MOST_RECORDING {
        return Err(bad(format!("is more than {} MiB", MOST_RECORDING >> 20)));
    }
    let decoded = decode_bytes(name, path, bytes, super::decode::MAX_SOUND_FRAMES)?;
    let most = super::decode::MAX_SOUND_FRAMES;
    resampled_within(&decoded.frames, decoded.sample_rate, RATE, most).ok_or_else(|| {
        bad(format!(
            "resamples to more than {most} frames, the most a sound holds"
        ))
    })
}

/// `frames` at `from` frames a second, at `to` instead, through cubic Hermite interpolation.
///
/// Returns `None` if `from` or `to` is 0, or if resampling would produce more than `most` frames.
fn resampled_within(frames: &[Frame], from: u32, to: u32, most: usize) -> Option<Arc<[Frame]>> {
    if from == 0 || to == 0 {
        return None;
    }
    if frames.is_empty() {
        return Some(frames.into());
    }
    if from == to {
        return (frames.len() <= most).then(|| frames.into());
    }
    let step = f64::from(from) / f64::from(to);
    let raw = frames.len() as f64 / step;
    if !raw.is_finite() || raw < 0.0 || raw > most as f64 {
        return None;
    }
    let count = raw as usize;
    if count > most {
        return None;
    }
    let out = (0..count)
        .map(|at| hermite(frames, at as f64 * step))
        .collect();
    Some(out)
}

/// `frames` at `from` frames a second, at `to` instead, through cubic Hermite interpolation.
///
/// Returns empty frames if `from` or `to` is 0, and caps output at [`MAX_SOUND_FRAMES`].
///
/// [`MAX_SOUND_FRAMES`]: super::decode::MAX_SOUND_FRAMES
#[cfg(any(feature = "dev", test))]
pub(super) fn resampled(frames: &[Frame], from: u32, to: u32) -> Arc<[Frame]> {
    if from == 0 || to == 0 {
        return Arc::from([]);
    }
    let most = super::decode::MAX_SOUND_FRAMES;
    if from == to || frames.is_empty() {
        return frames[..frames.len().min(most)].into();
    }
    let step = f64::from(from) / f64::from(to);
    let raw = frames.len() as f64 / step;
    let count = if raw.is_finite() && raw >= 0.0 {
        (raw.min(most as f64) as usize).min(most)
    } else {
        0
    };
    (0..count)
        .map(|at| hermite(frames, at as f64 * step))
        .collect()
}

/// `frames` read at `position`, between frames, by cubic Hermite interpolation: silence beyond
/// its ends.
fn hermite(frames: &[Frame], position: f64) -> Frame {
    let whole = position.floor();
    let x = (position - whole) as f32;
    let at = whole as i64;
    let frame = |offset: i64| {
        let index = at + offset;
        if index < 0 {
            return Frame::ZERO;
        }
        frames.get(index as usize).copied().unwrap_or(Frame::ZERO)
    };
    let [a, b, c, d] = [frame(-1), frame(0), frame(1), frame(2)];
    let side = |a: f32, b: f32, c: f32, d: f32| {
        let c1 = 0.5 * (c - a);
        let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
        let c3 = 0.5 * (d - a) + 1.5 * (b - c);
        ((c3 * x + c2) * x + c1) * x + b
    };
    Frame {
        left: side(a.left, b.left, c.left, d.left),
        right: side(a.right, b.right, c.right, d.right),
    }
}

/// The recordings a sound file names, by path from its folder, at [`RATE`].
#[derive(Default)]
struct Recordings(HashMap<PathBuf, Arc<[Frame]>>);

/// A take's draws.
struct Draws {
    rng: Rng,
}

/// A sound file as it reads.
#[derive(Deserialize)]
#[serde(rename = "Sound", deny_unknown_fields)]
struct SoundFile {
    seconds: Number,
    layers: Vec<Layer>,
    #[serde(default = "Value::one")]
    level: Value,
    #[serde(default = "one")]
    variants: u32,
    #[serde(default)]
    seed: u64,
    #[serde(default)]
    loops: bool,
}

fn one() -> u32 {
    1
}

/// A number, or a range each take draws from once.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Number {
    Fixed(f32),
    Range(f32, f32),
}

impl Number {
    const ZERO: Self = Self::Fixed(0.0);
    const ONE: Self = Self::Fixed(1.0);

    /// Its number in this take: a range's draw.
    fn draw(self, draws: &mut Draws) -> f32 {
        match self {
            Self::Fixed(number) => number,
            Self::Range(low, high) => draws.rng.range(low, high),
        }
    }

    /// Like [`draw`](Self::draw), checked within `low..=high`, `what` naming it if it isn't.
    fn within(self, draws: &mut Draws, what: &str, [low, high]: [f32; 2]) -> Result<f32, String> {
        let number = self.draw(draws);
        if number.is_finite() && (low..=high).contains(&number) {
            Ok(number)
        } else {
            Err(format!("has {what} {number}, outside {low} to {high}"))
        }
    }
}

/// A number's forms with names, as RON writes them.
#[derive(Deserialize)]
enum Named {
    Range(f32, f32),
}

impl<'de> Deserialize<'de> for Number {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // RON drops a value's name where it's read as any of several forms, so a misspelt name
        // would read. The raw text read as each keeps it.
        let raw = <&RawValue>::deserialize(deserializer)?;
        if let Ok(number) = raw.into_rust::<f32>() {
            return Ok(Self::Fixed(number));
        }
        match raw.into_rust::<Named>() {
            Ok(Named::Range(low, high)) => Ok(Self::Range(low, high)),
            Err(error) => Err(D::Error::custom(format_args!(
                "expected a number or Range(LOW, HIGH): {}",
                error.code
            ))),
        }
    }
}

/// A value: a number, or one that changes over a layer's time.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Number(Number),
    Curve(Vec<(Number, Number)>),
    Envelope(Envelope),
}

impl Value {
    fn one() -> Self {
        Self::Number(Number::ONE)
    }

    fn zero() -> Self {
        Self::Number(Number::ZERO)
    }

    /// Its line in this take, over a layer `seconds` long. A curve of frequencies (`octaves`)
    /// changes evenly in octaves. `what` names it in an error.
    fn line(
        &self,
        draws: &mut Draws,
        seconds: f32,
        octaves: bool,
        what: &str,
    ) -> Result<Line, String> {
        let finite = |number: f32| {
            if number.is_finite() {
                Ok(number)
            } else {
                Err(format!("has {what} {number}, which isn't a finite number"))
            }
        };
        Ok(match self {
            Self::Number(number) => Line::Fixed(finite(number.draw(draws))?),
            Self::Curve(points) => {
                if points.is_empty() {
                    return Err(format!("has {what} as a curve of no points"));
                }
                let mut drawn = Vec::with_capacity(points.len());
                for &(time, value) in points {
                    let point = (finite(time.draw(draws))?, finite(value.draw(draws))?);
                    if drawn.last().is_some_and(|&(last, _)| point.0 < last) {
                        return Err(format!(
                            "has {what} as a curve whose points aren't in order of time"
                        ));
                    }
                    drawn.push(point);
                }
                Line::Curve {
                    points: drawn,
                    next: 0,
                    octaves,
                }
            }
            Self::Envelope(envelope) => {
                let mut draw = |number: Number, field: &str| {
                    let what = format!("{what}'s {field}");
                    number.within(draws, &what, [0.0, f32::MAX])
                };
                let attack = draw(envelope.attack, "attack")?;
                let hold = draw(envelope.hold, "hold")?;
                let decay = match envelope.decay {
                    Some(decay) => Some(draw(decay, "decay")?),
                    None => None,
                };
                let sustain = draw(envelope.sustain, "sustain")?;
                let release = draw(envelope.release, "release")?;
                let peak = finite(envelope.peak.draw(draws))?;
                Line::Envelope {
                    attack,
                    hold,
                    decay,
                    sustain,
                    release_from: seconds - release,
                    release,
                    peak,
                }
            }
        })
    }
}

/// A value's forms with names, as RON writes them.
#[derive(Deserialize)]
enum NamedValue {
    Range(f32, f32),
    Curve(Vec<(Number, Number)>),
    Envelope(Envelope),
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // As for a number, the raw text keeps names.
        let raw = <&RawValue>::deserialize(deserializer)?;
        if let Ok(number) = raw.into_rust::<f32>() {
            return Ok(Self::Number(Number::Fixed(number)));
        }
        // `Envelope(attack: ...)` unwraps its fields' struct, and `decay: 0.3` is `Some`.
        let options = ron::Options::default().with_default_extension(
            Extensions::UNWRAP_VARIANT_NEWTYPES | Extensions::IMPLICIT_SOME,
        );
        match options.from_str::<NamedValue>(raw.get_ron()) {
            Ok(NamedValue::Range(low, high)) => Ok(Self::Number(Number::Range(low, high))),
            Ok(NamedValue::Curve(points)) => Ok(Self::Curve(points)),
            Ok(NamedValue::Envelope(envelope)) => Ok(Self::Envelope(envelope)),
            Err(error) => Err(D::Error::custom(format_args!(
                "expected a number, Range(LOW, HIGH), Curve([(SECONDS, VALUE), ...]) or \
                 Envelope(...): {}",
                error.code
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    #[serde(default = "zero")]
    attack: Number,
    #[serde(default = "zero")]
    hold: Number,
    #[serde(default)]
    decay: Option<Number>,
    #[serde(default = "zero")]
    sustain: Number,
    #[serde(default = "zero")]
    release: Number,
    #[serde(default = "one_number")]
    peak: Number,
}

fn zero() -> Number {
    Number::ZERO
}

fn one_number() -> Number {
    Number::ONE
}

fn sqrt_half() -> Number {
    Number::Fixed(core::f32::consts::FRAC_1_SQRT_2)
}

/// A layer. Every one has a `level`, `pan`, `at` and `filter` ([`Common`]).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum Layer {
    Tone {
        hz: Value,
        #[serde(default)]
        wave: Wave,
        #[serde(default)]
        fm: Option<Fm>,
        #[serde(default)]
        seconds: Option<Number>,
        #[serde(default = "Value::one")]
        level: Value,
        #[serde(default = "Value::zero")]
        pan: Value,
        #[serde(default = "zero")]
        at: Number,
        #[serde(default)]
        filter: Option<Filter>,
    },
    Noise {
        #[serde(default)]
        color: Color,
        #[serde(default)]
        seconds: Option<Number>,
        #[serde(default = "Value::one")]
        level: Value,
        #[serde(default = "Value::zero")]
        pan: Value,
        #[serde(default = "zero")]
        at: Number,
        #[serde(default)]
        filter: Option<Filter>,
    },
    Recording {
        file: PathBuf,
        #[serde(default = "one_number")]
        pitch: Number,
        #[serde(default = "Value::one")]
        level: Value,
        #[serde(default = "Value::zero")]
        pan: Value,
        #[serde(default = "zero")]
        at: Number,
        #[serde(default)]
        filter: Option<Filter>,
    },
}

/// What every layer has.
struct Common<'a> {
    level: &'a Value,
    pan: &'a Value,
    at: Number,
    filter: Option<&'a Filter>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
enum Wave {
    #[default]
    Sine,
    Triangle,
    Saw,
    Square,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
enum Color {
    #[default]
    White,
    Pink,
    Brown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fm {
    ratio: Number,
    depth: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum Filter {
    LowPass {
        hz: Value,
        #[serde(default = "sqrt_half")]
        q: Number,
    },
    HighPass {
        hz: Value,
        #[serde(default = "sqrt_half")]
        q: Number,
    },
    BandPass {
        hz: Value,
        #[serde(default = "sqrt_half")]
        q: Number,
    },
    Band {
        low: Value,
        high: Value,
    },
}

impl SoundFile {
    /// One take, drawn from `draws`.
    fn render(
        &self,
        draws: &mut Draws,
        folder: &Path,
        recordings: &Recordings,
    ) -> Result<Vec<Frame>, String> {
        let seconds = (self.seconds).within(draws, "seconds", [f32::MIN_POSITIVE, MOST_SECONDS])?;
        let length = frames_in(seconds);
        let mut out = vec![Frame::ZERO; length];
        let seam = if self.loops {
            frames_in(SEAM).min(length / 2)
        } else {
            0
        };
        for (index, layer) in self.layers.iter().enumerate() {
            let what = |field: &str| format!("layer {index}'s {field}");
            let common = layer.common();
            let at = (common.at).within(draws, &what("at"), [0.0, MOST_SECONDS])?;
            let start = frames_in(at);
            let left = length.saturating_sub(start);
            let own = match layer {
                Layer::Tone { seconds, .. } | Layer::Noise { seconds, .. } => match seconds {
                    Some(seconds) => {
                        let seconds =
                            seconds.within(draws, &what("seconds"), [0.0, MOST_SECONDS])?;
                        frames_in(seconds)
                    }
                    None => left,
                },
                Layer::Recording { .. } => left,
            };
            let span = own.min(left);
            let layer_seconds = span as f32 / RATE as f32;
            let level = (common.level).line(draws, layer_seconds, false, &what("level"))?;
            let pan = (common.pan).line(draws, layer_seconds, false, &what("pan"))?;
            let filter = match common.filter {
                Some(filter) => Svf::chain(filter, draws, layer_seconds, &what("filter"))?,
                None => Vec::new(),
            };
            let mut source = match layer {
                Layer::Tone { hz, wave, fm, .. } => {
                    let hz = hz.line(draws, layer_seconds, true, &what("hz"))?;
                    let fm = match fm {
                        Some(fm) => {
                            let ratio =
                                (fm.ratio).within(draws, &what("fm's ratio"), [0.0, 64.0])?;
                            let depth = (fm.depth).line(
                                draws,
                                layer_seconds,
                                false,
                                &what("fm's depth"),
                            )?;
                            Some((ratio, depth, 0.0))
                        }
                        None => None,
                    };
                    Source::Tone {
                        wave: *wave,
                        hz,
                        fm,
                        phase: 0.0,
                    }
                }
                Layer::Noise { color, .. } => Source::Noise {
                    color: *color,
                    rng: Rng::new(draws.rng.next_u64()),
                    state: [0.0; 3],
                },
                Layer::Recording { file, pitch, .. } => {
                    let pitch = pitch.within(draws, &what("pitch"), [1.0 / 16.0, 16.0])?;
                    let frames = recordings.0[&folder.join(file)].clone();
                    Source::Recording {
                        frames,
                        pitch: f64::from(pitch),
                        position: 0.0,
                    }
                }
            };
            // Only one that starts with the sound and could play past its end has an end to meet
            // its start.
            let goes_on = start == 0
                && match &source {
                    Source::Recording { frames, pitch, .. } => {
                        frames.len() as f64 / pitch >= (length + seam) as f64
                    }
                    _ => span == length,
                };
            let seam = if goes_on && left > 0 { seam } else { 0 };
            // A tone's end is in step with its start, so their amplitudes add up. Noise's isn't, so
            // their powers do.
            let in_step = matches!(source, Source::Tone { .. });
            let faded = |share: f32| if in_step { share } else { share.sqrt() };
            let mut layer = Rendering { level, pan, filter };
            for step in 0..span + seam {
                let time = step as f32 / RATE as f32;
                let Some(frame) = source.next(time) else {
                    break;
                };
                let frame = layer.shaped(frame, time);
                let at = start + step;
                if at >= length {
                    let gone = (at - length) as f32 / seam as f32;
                    out[at - length] += frame * faded(1.0 - gone);
                } else if at < seam {
                    out[at] += frame * faded(at as f32 / seam as f32);
                } else {
                    out[at] += frame;
                }
            }
        }
        let mut level = (self.level).line(draws, seconds, false, "level")?;
        for (step, frame) in out.iter_mut().enumerate() {
            let gain = level.at(step as f32 / RATE as f32);
            *frame *= gain;
        }
        Ok(out)
    }
}

impl Layer {
    fn common(&self) -> Common<'_> {
        match self {
            Self::Tone {
                level,
                pan,
                at,
                filter,
                ..
            }
            | Self::Noise {
                level,
                pan,
                at,
                filter,
                ..
            }
            | Self::Recording {
                level,
                pan,
                at,
                filter,
                ..
            } => Common {
                level,
                pan,
                at: *at,
                filter: filter.as_ref(),
            },
        }
    }
}

/// The whole frames in `seconds` at [`RATE`].
fn frames_in(seconds: f32) -> usize {
    (seconds * RATE as f32).round() as usize
}

/// A value's line in a take, read at each frame's time, in order.
enum Line {
    Fixed(f32),
    Curve {
        points: Vec<(f32, f32)>,
        /// The first point after the time last read.
        next: usize,
        octaves: bool,
    },
    Envelope {
        attack: f32,
        hold: f32,
        decay: Option<f32>,
        sustain: f32,
        /// When the release begins, in the layer's seconds.
        release_from: f32,
        release: f32,
        peak: f32,
    },
}

impl Line {
    /// Its value at `time`, from the layer's start. Times read never go back.
    fn at(&mut self, time: f32) -> f32 {
        match self {
            Self::Fixed(value) => *value,
            Self::Curve {
                points,
                next,
                octaves,
            } => {
                while *next < points.len() && points[*next].0 <= time {
                    *next += 1;
                }
                let (Some(&(t0, v0)), Some(&(t1, v1))) =
                    (points.get(next.wrapping_sub(1)), points.get(*next))
                else {
                    // Before the first point or after the last.
                    let held = if *next == 0 {
                        points[0]
                    } else {
                        points[*next - 1]
                    };
                    return held.1;
                };
                let x = (time - t0) / (t1 - t0);
                if *octaves && v0 > 0.0 && v1 > 0.0 {
                    v0 * exp2f(log2f(v1 / v0) * x)
                } else {
                    v0 + (v1 - v0) * x
                }
            }
            Self::Envelope {
                attack,
                hold,
                decay,
                sustain,
                release_from,
                release,
                peak,
            } => {
                let shaped = if time < *attack {
                    *peak * time / *attack
                } else if time < *attack + *hold {
                    *peak
                } else {
                    match decay {
                        None => *peak,
                        Some(decay) => {
                            let x = (time - *attack - *hold) / *decay;
                            if x < 1.0 {
                                *sustain + (*peak - *sustain) * fall(x)
                            } else {
                                *sustain
                            }
                        }
                    }
                };
                if *release > 0.0 && time > *release_from {
                    shaped * fall((time - *release_from) / *release)
                } else {
                    shaped
                }
            }
        }
    }
}

/// A fall from 1 at `x` = 0 to 0 at 1, by 60 dB over the way: 10^(-3x), less what it would have
/// left at 1, so that it ends at 0.
fn fall(x: f32) -> f32 {
    if x >= 1.0 {
        return 0.0;
    }
    (exp2f(-3.0 * LOG2_10 * x) - 0.001) / 0.999
}

/// What a layer plays, before its filter, level and pan.
enum Source {
    Tone {
        wave: Wave,
        hz: Line,
        /// The modulator's ratio, depth and phase.
        fm: Option<(f32, Line, f32)>,
        /// From 0 up to 1.
        phase: f32,
    },
    Noise {
        color: Color,
        rng: Rng,
        /// The color's filter's state.
        state: [f32; 3],
    },
    Recording {
        frames: Arc<[Frame]>,
        pitch: f64,
        /// In the recording's frames.
        position: f64,
    },
}

impl Source {
    /// Its frame at `time`, from the layer's start. `None` past a recording's end.
    fn next(&mut self, time: f32) -> Option<Frame> {
        let rate = RATE as f32;
        Some(match self {
            Self::Tone {
                wave,
                hz,
                fm,
                phase,
            } => {
                let carrier = hz.at(time);
                let mut hz = carrier;
                if let Some((ratio, depth, modulator)) = fm {
                    hz += depth.at(time) * sinf(core::f32::consts::TAU * *modulator);
                    *modulator = (*modulator + carrier * *ratio / rate).rem_euclid(1.0);
                }
                let step = (hz / rate).clamp(-0.5, 0.5);
                let sample = wave.at(*phase, step.abs());
                *phase = (*phase + step).rem_euclid(1.0);
                Frame::from_mono(sample)
            }
            Self::Noise { color, rng, state } => {
                let white = rng.unit() * 2.0 - 1.0;
                Frame::from_mono(color.shaped(white, state))
            }
            Self::Recording {
                frames,
                pitch,
                position,
            } => {
                if *position >= frames.len() as f64 {
                    return None;
                }
                let frame = hermite(frames, *position);
                *position += *pitch;
                frame
            }
        })
    }
}

impl Wave {
    /// Its sample at `phase`, from 0 up to 1, stepping `step` of a cycle a frame.
    ///
    /// The saw and the square's jumps are smoothed by PolyBLEP, so they alias little.
    fn at(self, phase: f32, step: f32) -> f32 {
        match self {
            Self::Sine => sinf(core::f32::consts::TAU * phase),
            Self::Triangle => 1.0 - 4.0 * (phase - 0.5).abs(),
            Self::Saw => 2.0 * phase - 1.0 - blep(phase, step),
            Self::Square => {
                let naive = if phase < 0.5 { 1.0 } else { -1.0 };
                naive + blep(phase, step) - blep((phase + 0.5).rem_euclid(1.0), step)
            }
        }
    }
}

/// PolyBLEP: a jump's correction at `phase`, for a wave stepping `step` of a cycle a frame.
fn blep(phase: f32, step: f32) -> f32 {
    if step <= 0.0 {
        return 0.0;
    }
    if phase < step {
        let x = phase / step;
        2.0 * x - x * x - 1.0
    } else if phase > 1.0 - step {
        let x = (phase - 1.0) / step;
        x * x + 2.0 * x + 1.0
    } else {
        0.0
    }
}

impl Color {
    /// `white`, from -1 to 1, shaped to this color through `state`.
    fn shaped(self, white: f32, state: &mut [f32; 3]) -> f32 {
        match self {
            Self::White => white,
            // Paul Kellet's economy pink filter, falling 3 dB an octave to within 0.5 dB above
            // 9 Hz at 44.1 kHz, scaled to peak near white's.
            Self::Pink => {
                state[0] = 0.997_65 * state[0] + white * 0.099_046;
                state[1] = 0.963 * state[1] + white * 0.296_516_4;
                state[2] = 0.57 * state[2] + white * 1.052_691_3;
                (state[0] + state[1] + state[2] + white * 0.184_8) * 0.25
            }
            // White summed, leaking back to 0, so it falls 6 dB an octave without drifting off.
            Self::Brown => {
                state[0] = (state[0] + 0.02 * white) / 1.02;
                state[0] * 3.5
            }
        }
    }
}

/// A layer's level, pan and filter as it renders: its filter's stages in order.
struct Rendering {
    level: Line,
    pan: Line,
    filter: Vec<Svf>,
}

impl Rendering {
    /// `frame` filtered, leveled and panned at `time`, from the layer's start.
    fn shaped(&mut self, frame: Frame, time: f32) -> Frame {
        let filtered =
            (self.filter.iter_mut()).fold(frame, |frame, stage| stage.filtered(frame, time));
        let level = self.level.at(time);
        let pan = self.pan.at(time).clamp(-1.0, 1.0);
        Frame {
            left: filtered.left * level * (1.0 - pan).min(1.0),
            right: filtered.right * level * (1.0 + pan).min(1.0),
        }
    }
}

/// A state-variable filter, by Andrew Simper's trapezoidal integration, which stays stable while
/// its frequency moves. One state a channel.
struct Svf {
    kind: Pass,
    hz: Line,
    /// 1/q.
    damping: f32,
    states: [[f32; 2]; 2],
}

#[derive(Clone, Copy)]
enum Pass {
    Low,
    High,
    Band,
}

impl Svf {
    /// `filter`'s stages, in order, for a layer `seconds` long, drawing its ranges in the file's
    /// order.
    fn chain(
        filter: &Filter,
        draws: &mut Draws,
        seconds: f32,
        what: &str,
    ) -> Result<Vec<Self>, String> {
        let mut one = |kind, hz: &Value, q: &Number, field: &str| {
            let hz = hz.line(draws, seconds, true, &format!("{what}'s {field}"))?;
            let q = q.within(draws, &format!("{what}'s q"), [0.1, 40.0])?;
            Ok::<_, String>(Self::new(kind, hz, q))
        };
        Ok(match filter {
            Filter::LowPass { hz, q } => vec![one(Pass::Low, hz, q, "hz")?],
            Filter::HighPass { hz, q } => vec![one(Pass::High, hz, q, "hz")?],
            Filter::BandPass { hz, q } => vec![one(Pass::Band, hz, q, "hz")?],
            Filter::Band { low, high } => {
                let flat = sqrt_half();
                vec![
                    one(Pass::High, low, &flat, "low")?,
                    one(Pass::Low, high, &flat, "high")?,
                ]
            }
        })
    }

    fn new(kind: Pass, hz: Line, q: f32) -> Self {
        Self {
            kind,
            hz,
            damping: 1.0 / q,
            states: [[0.0; 2]; 2],
        }
    }

    fn filtered(&mut self, frame: Frame, time: f32) -> Frame {
        let rate = RATE as f32;
        let hz = self.hz.at(time).clamp(10.0, rate * 0.49);
        let g = tanf(core::f32::consts::PI * hz / rate);
        let k = self.damping;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        let one = |v0: f32, state: &mut [f32; 2]| {
            let [ic1, ic2] = *state;
            let v3 = v0 - ic2;
            let v1 = a1 * ic1 + a2 * v3;
            let v2 = ic2 + a2 * ic1 + a3 * v3;
            *state = [2.0 * v1 - ic1, 2.0 * v2 - ic2];
            match self.kind {
                Pass::Low => v2,
                Pass::High => v0 - k * v1 - v2,
                // Scaled by k, so its center passes at full.
                Pass::Band => k * v1,
            }
        };
        let [left_state, right_state] = &mut self.states;
        Frame {
            left: one(frame.left, left_state),
            right: one(frame.right, right_state),
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod bounds_tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::audio::decode::MAX_SOUND_FRAMES;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("gg-synth-bounds-{label}-{}-{n}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).expect("temp dir created");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best-effort test temp cleanup"
            )]
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn excessive_layers_are_rejected_before_reading_recordings() {
        let layers: Vec<String> = (0..=MOST_LAYERS)
            .map(|i| format!("Recording(file: \"never-opened-{i}.wav\")"))
            .collect();
        let text = format!("Sound(seconds: 0.1, layers: [{}])", layers.join(", "));
        let err = render(
            "too-many",
            Path::new("too-many.sound"),
            text.as_bytes(),
            &Files::default(),
            MAX_SOUND_FRAMES,
        )
        .err()
        .expect("more than MOST_LAYERS must fail");
        assert_eq!(err.code(), codes::ASSET_BAD_SOUND, "{err}");
        assert!(
            err.to_string().contains("layers"),
            "layer cap should fail before opening recordings: {err}"
        );
    }

    #[test]
    fn resampled_caps_amplification_and_guards_zero_rates() {
        let frames = vec![Frame::ZERO; 1_000];
        assert!(resampled_within(&frames, 0, RATE, 10_000).is_none());
        assert!(resampled_within(&frames, RATE, 0, 10_000).is_none());
        assert!(resampled_within(&frames, 1, RATE, 10_000).is_none());
        assert!(resampled_within(&frames, 1, RATE, MAX_SOUND_FRAMES).is_none());
        let ok = resampled_within(&frames[..10], 1, 10, 100).expect("within cap");
        assert_eq!(ok.len(), 100);
        assert!(resampled(&frames[..10], 0, RATE).is_empty());
        assert!(resampled(&frames[..10], RATE, 0).is_empty());
    }

    #[test]
    fn render_within_confines_recordings_to_root() {
        let dir = TempDir::new("confine");
        let root = dir.0.join("root");
        let sounds = root.join("sounds");
        fs::create_dir_all(&sounds).expect("sounds dir");
        let outside = dir.0.join("outside.wav");
        fs::write(&outside, b"not-a-wav").expect("outside file");

        let sound_path = sounds.join("escape.sound");
        let traversal = "Sound(seconds: 0.1, layers: [Recording(file: \"../../outside.wav\")])";
        let err = render_within(
            "escape",
            &sound_path,
            traversal.as_bytes(),
            &Files::default(),
            Some(&root),
            MAX_SOUND_FRAMES,
        )
        .err()
        .expect("traversal outside root must fail");
        assert_eq!(err.code(), codes::ASSET_OUTSIDE_ROOT, "{err}");

        let absolute_text = format!(
            "Sound(seconds: 0.1, layers: [Recording(file: {:?})])",
            outside.to_string_lossy()
        );
        let err = render_within(
            "abs",
            &sound_path,
            absolute_text.as_bytes(),
            &Files::default(),
            Some(&root),
            MAX_SOUND_FRAMES,
        )
        .err()
        .expect("absolute recording path must fail");
        assert_eq!(err.code(), codes::ASSET_OUTSIDE_ROOT, "{err}");

        let err = render(
            "abs-direct",
            &sound_path,
            absolute_text.as_bytes(),
            &Files::default(),
            MAX_SOUND_FRAMES,
        )
        .err()
        .expect("absolute recording path must fail even without root");
        assert_eq!(err.code(), codes::ASSET_BAD_SOUND, "{err}");
    }
}
