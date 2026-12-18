//! Sound spectrogram, fitting, refinement, and comparison protocol types.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The most pixels across and down a `spectrogram`'s PNG has.
pub const MOST_SPECTROGRAM: [u32; 2] = [4096, 2048];

/// What `spectrogram` takes: the sound, what to compare it with, and where its PNG goes.
///
/// The PNG's columns are time, left to right, over the whole sound or `seconds`. Its rows are
/// frequency, low at the bottom, spaced evenly in octaves from [`SoundFacts::low_hz`] to
/// [`SoundFacts::high_hz`]. Colors run from black at -80 dBFS or less, through purple and orange,
/// to pale yellow at 0 dBFS, for the louder channel's mean.
///
/// - Dashed gray lines mark 100 Hz, 1 kHz and 10 kHz.
/// - A red strip along the top marks the columns with a clipped sample.
///
/// With `against`, both sounds are drawn over the same time and frequencies: from 0 to the longer
/// one's end, over the frequencies both have. The PNG then shows where they differ.
///
/// - Orange where the sound is louder than `against`, cyan where it's quieter: full at 30 dB of
///   difference.
/// - Gray where they match, lighter where the louder is louder; black where both are at -80 dBFS
///   or quieter.
/// - The dashed lines as above, and no strip for clipping.
///
/// `path` is an absolute path in a directory that exists. Without it, the PNG goes in `captures`
/// beside the executable like a capture's, as `sandbox-4242-8.png`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spectrogram {
    /// The sound's file: a path from the asset root, as `sounds/hit.wav`, or an absolute path
    /// inside the asset root.
    pub sound: PathBuf,
    /// Another sound's file to compare it with, named the same way: the target it should match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against: Option<PathBuf>,
    /// From and to, in seconds from the start: all of it unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<[f64; 2]>,
    /// From and to in Hz: 20 Hz to half the rate unless given. Both are kept within the sound's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hz: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Columns: 512 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Rows: 256 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// The most tones and bands of noise a `fit_sound` makes together: as many layers as a sound file
/// holds.
pub const MOST_FIT_LAYERS: u32 = 32;

/// What `fit_sound` takes: the recording, where its fit goes, and how many tones and bands of
/// noise the fit may have.
///
/// The fit is a sound file of sine tones, the recording's partials, and white noise through
/// band-passes, what's left of it. Each tone's pitch and level, and each band's level, are curves
/// over time. gg-engine's `audio/synth.rs` holds the format, and `audio/fit.rs` says how it fits.
///
/// `path` is from the asset root, as `sounds/zap.sound`, or an absolute path inside the asset
/// root, in a directory that exists. A file there is replaced. A game whose sounds folder holds it
/// adds the sound as it appears.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FitSound {
    /// The recording's file, named as [`Spectrogram::sound`] is.
    pub sound: PathBuf,
    pub path: PathBuf,
    /// The most tones: 16 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tones: Option<u32>,
    /// The most bands of noise: 6 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bands: Option<u32>,
}

/// What `fit_sound` answers: the sound file's `path`, how many tones and bands of noise it holds,
/// and how its sound differs from the recording's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fitted {
    pub path: PathBuf,
    pub tones: u32,
    pub bands: u32,
    /// The fit compared with the recording, `against`, as `spectrogram` compares them over the
    /// whole of both at its size.
    pub compared: Compared,
}

/// The most renders a `refine_sound` takes.
pub const MOST_REFINE_TRIES: u32 = 100_000;

/// What `refine_sound` takes: the sound file, the recording to bring it nearer, and how many times
/// it may render the file.
///
/// The search moves the file's frequencies, levels and times, a step up and down at a time, and
/// keeps what brings it nearer, as gg-engine's `audio/refine.rs` says. It rewrites only the
/// numbers it moved, so comments and layout stay. A try takes some 20 ms on 18 cores in a
/// development build.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefineSound {
    /// The sound file (`.sound`), named as [`Spectrogram::sound`] is.
    pub sound: PathBuf,
    /// The recording, named the same way.
    pub against: PathBuf,
    /// Where the refined file goes, named as [`FitSound::path`] is: `sound` itself unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The most renders: 1,000 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tries: Option<u32>,
}

/// What `refine_sound` answers: where it wrote the file, what it moved, and how near it came.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refined {
    pub path: PathBuf,
    /// How far the file was from the recording before, in dB, as `compared` measures it after.
    pub before_db: f32,
    /// How many numbers the search could move, and how many it moved.
    pub numbers: u32,
    pub changed: u32,
    /// How many times it rendered the file.
    pub tries: u32,
    /// The refined file compared with the recording, `against`, as `spectrogram` compares them
    /// over the whole of both at its size.
    pub compared: Compared,
}

/// What `spectrogram` answers: the PNG's `path` and size, what it measured of the sound, and how
/// it differs from `against`'s.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Heard {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    #[serde(flatten)]
    pub facts: SoundFacts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared: Option<Compared>,
}

/// The most regions a [`Compared`] names.
pub const MOST_REGIONS: usize = 8;

/// How a sound differs from another, `against`, over the time and frequencies drawn.
///
/// Each sound's level at a pixel of the spectrogram counts as -80 dBFS where it's quieter. Pixels
/// where both are that quiet don't count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compared {
    /// What `against` measures, over the same time and frequencies.
    pub against: SoundFacts,
    /// The mean difference in level over the pixels that count, in dB: 0 for the same sound. A
    /// smaller distance is a closer match.
    pub distance_db: f32,
    /// The regions that differ most, most first, at most [`MOST_REGIONS`].
    pub regions: Vec<SoundRegion>,
    /// How many more regions differ, past [`MOST_REGIONS`].
    pub more: u32,
}

/// Where two sounds differ, by 6 dB or more a pixel on average.
///
/// The spectrogram is split into 16 stretches of time and into octaves centered on 31.25 Hz,
/// 62.5 Hz and on up by octaves through 1 kHz to 16 kHz. A region is neighboring parts that differ
/// the same way: the sound louder by more than 3 dB on average, quieter, or as loud with its
/// energy elsewhere, as at another pitch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SoundRegion {
    /// From and to, in seconds from the start.
    pub seconds: [f64; 2],
    /// From and to in Hz, its octaves' edges within what's drawn.
    pub hz: [f32; 2],
    /// The mean difference in level: positive where the sound is louder than `against`.
    pub level_db: f32,
    /// Its share of the whole difference, from 0 to 1.
    pub share: f32,
    /// The frequency each sound is loudest at in it, the sound's and then `against`'s, placed
    /// between rows. 0 for one at -80 dBFS or quieter throughout.
    ///
    /// It's as fine as the spectrogram's window. Over the whole sound that's about 23 Hz, a third
    /// of a semitone at 1 kHz. Over fewer octaves the window widens, so `hz` round a region sees
    /// its pitch finer.
    pub loudest_hz: [f32; 2],
    /// How far the sound's loudest frequency is above `against`'s, in cents (1,200 an octave). 0
    /// where either is 0.
    pub cents: f32,
}

/// What a sound measures, as a game decodes it: both channels, at the file's rate.
///
/// Levels are dBFS: 0 is full scale, and [`SoundFacts::FLOOR_DB`] stands for silence or quieter.
/// The spectrum's facts come from the frames the spectrogram draws. Those cover the whole sound
/// up to 4,096 frames a column, some 47 s at 44.1 kHz over 512 columns, and longer ones in parts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SoundFacts {
    pub seconds: f64,
    /// Frames a second.
    pub rate: u32,
    /// The loudest sample's level.
    pub peak_db: f32,
    /// The level of the mean of every sample's square.
    pub rms_db: f32,
    /// Samples at full scale or past it, each channel's counted: more than a few is clipping.
    pub clipped: u64,
    /// Seconds before the first sample and after the last that reach -60 dBFS.
    pub silent: [f64; 2],
    /// The frequency with the most energy.
    pub loudest_hz: f32,
    /// The spectrum's centroid, the mean frequency by energy: higher sounds brighter.
    pub centroid_hz: f32,
    /// The shares of energy below 250 Hz, from 250 Hz to 4 kHz, and above 4 kHz. They sum to 1,
    /// or are all 0 for silence.
    pub bands: [f32; 3],
    /// The spectrogram's lowest and highest frequencies: its bottom and top rows.
    pub low_hz: f32,
    pub high_hz: f32,
}

impl SoundFacts {
    /// The level that stands for silence, and for anything quieter.
    pub const FLOOR_DB: f32 = -120.0;
}
