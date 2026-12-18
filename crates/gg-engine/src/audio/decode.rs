//! Reading sound and music files: sounds decoded whole, music as it plays.

use std::io::{self, Cursor};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gg_core::{Error, Result};
use kira::Frame;
use kira::sound::FromFileError;
use kira::sound::static_sound::{StaticSoundData, StaticSoundSettings};
use kira::sound::streaming::Decoder;
use symphonia::core::audio::conv::{FromSample, IntoSample};
use symphonia::core::audio::sample::Sample;
use symphonia::core::audio::{Audio as _, AudioBuffer, GenericAudioBufferRef};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoder;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::units::Timestamp;
use tracing::warn;

use crate::codes;
use crate::package::Files;

/// The most bytes a sound's file may hold: some 90 seconds of CD-quality WAV, more than a game's
/// sounds need. Longer audio is music, which streams.
const MAX_SOUND: u64 = 16 << 20;

/// The most frames a sound may decode to, held at two f32s each.
///
/// It's one frame per byte its file may hold, so every WAV that loads decodes. No format stores a
/// frame in under a byte, the size of 8-bit mono's. That's some 6 minutes at 48 kHz, in 128 MiB.
/// A compressed file can decode to far more, such as a FLAC of silence to hundreds of gigabytes.
/// Such a file is refused on passing this limit, before the rest is held.
pub(super) const MAX_SOUND_FRAMES: usize = MAX_SOUND as usize;

/// The lowest sample rate accepted when decoding audio files, in Hz.
///
/// Rejecting degenerate rates prevents extreme resampling amplification and empty frequency ranges
/// in analysis tools.
pub(super) const MIN_SAMPLE_RATE: u32 = 1_000;

/// The highest sample rate accepted when decoding audio files, in Hz.
pub(super) const MAX_SAMPLE_RATE: u32 = 384_000;

/// The most bytes a music's file may hold, read whole and kept compressed.
///
/// That's over an hour of Ogg Vorbis at 128 kb/s, or some 12 minutes of CD-quality FLAC.
pub(crate) const MAX_MUSIC: u64 = 64 << 20;

/// A sound as decoded or rendered whole.
pub(crate) struct Decoded {
    pub(crate) data: StaticSoundData,
    /// Where each take ends, in frames, in order: a sound file's variants, one after another. An
    /// audio file is one take.
    pub(crate) takes: Box<[usize]>,
    /// The files it was read from, its own first: a sound file's recordings follow.
    #[cfg(any(feature = "dev", test))]
    pub(crate) files: Vec<PathBuf>,
}

impl Decoded {
    /// An audio file's sound, read from `path`: one take.
    fn whole(data: StaticSoundData, path: &Path) -> Self {
        #[cfg(not(any(feature = "dev", test)))]
        let _ = path;
        Self {
            takes: Box::new([data.frames.len()]),
            data,
            #[cfg(any(feature = "dev", test))]
            files: vec![path.to_path_buf()],
        }
    }
}

/// Reads the sound's file at `path` from `files` for sound `name`, and decodes or renders it whole
/// ([`Context::add_sound`]).
///
/// Fails with `asset.bad_sound` if the file can't be read, isn't a regular file, is more than
/// 16 MiB, or [`decode_file`] fails.
///
/// [`Context::add_sound`]: crate::Context::add_sound
pub(crate) fn decode(name: &str, path: &Path, files: &Files) -> Result<Decoded> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let bad = |problem: String| {
        let message = format!("sound {name:?} at {} {problem}", path.display());
        Error::new(codes::ASSET_BAD_SOUND, message)
    };
    // One byte past the most, so a longer file is refused.
    let bytes = (files.read(path, MAX_SOUND + 1))
        .map_err(|error| bad("can't be read".to_owned()).with_source(error))?;
    if bytes.len() as u64 > MAX_SOUND {
        return Err(bad(format!("is more than {} MiB", MAX_SOUND >> 20)));
    }
    decode_file(name, path, bytes, files, MAX_SOUND_FRAMES)
}

/// Renders `text`, a sound file's, as sound `name`: one embedded in the engine, which reads no
/// recording.
///
/// Fails with `asset.bad_sound` if it doesn't render.
pub(crate) fn render_text(name: &str, text: &str) -> Result<Decoded> {
    let path = PathBuf::from(format!("{name}.sound"));
    let files = Files::default();
    super::synth::render(name, &path, text.as_bytes(), &files, MAX_SOUND_FRAMES)
}

/// Decodes the sound's file in `bytes`, read from `path`, as sound `name`, to `most` frames.
///
/// A sound file (`.sound`, in any case) renders ([`synth`](super::synth)), reading its recordings
/// through `files`. Any other decodes as WAV, Ogg Vorbis, FLAC or MP3 ([`decode_bytes`]).
///
/// Fails with `asset.bad_sound` if it doesn't decode or render, or comes to more than `most`
/// frames.
pub(crate) fn decode_file(
    name: &str,
    path: &Path,
    bytes: Vec<u8>,
    files: &Files,
    most: usize,
) -> Result<Decoded> {
    if is_sound_file(path) {
        return super::synth::render(name, path, &bytes, files, most);
    }
    decode_bytes(name, path, bytes, most).map(|data| Decoded::whole(data, path))
}

/// Like [`decode_file`], confining any `.sound` recording references inside `root`.
#[cfg(feature = "dev")]
pub(super) fn decode_file_within(
    name: &str,
    path: &Path,
    bytes: Vec<u8>,
    files: &Files,
    root: &Path,
    most: usize,
) -> Result<Decoded> {
    if is_sound_file(path) {
        return super::synth::render_within(name, path, &bytes, files, Some(root), most);
    }
    decode_bytes(name, path, bytes, most).map(|data| Decoded::whole(data, path))
}

/// Whether `path` is a sound file's, rendered as it loads: `.sound`, in any case.
pub(crate) fn is_sound_file(path: &Path) -> bool {
    crate::assets::has_extension(path, &["sound"])
}

/// Like [`decode`], for the file in `bytes` read from `path`.
///
/// Decodes to the frames kira's `StaticSoundData::from_cursor` does. Unlike kira, it refuses the
/// file on passing `most` frames instead of holding every frame.
pub(super) fn decode_bytes(
    name: &str,
    path: &Path,
    bytes: Vec<u8>,
    most: usize,
) -> Result<StaticSoundData> {
    let bad = |problem: String| {
        let message = format!("sound {name:?} at {} {problem}", path.display());
        Error::new(codes::ASSET_BAD_SOUND, message)
    };
    // Its text goes in the message, not as a source, because kira's error says its own source's.
    let undecoded = |error: FromFileError| {
        bad(format!(
            "doesn't decode as WAV, Ogg Vorbis, FLAC or MP3: {error}"
        ))
    };
    let decode = || {
        let mut decoding = Decoding::new(bytes).map_err(undecoded)?;
        let mut decoded = Vec::new();
        while let Some(buffer) = decoding.decode().map_err(undecoded)? {
            if decoded.len() + buffer.frames() > most {
                return Err(bad(format!(
                    "decodes to more than {most} frames, the most a sound holds: longer audio is \
                     music, which streams"
                )));
            }
            decoded.extend(frames(&buffer).map_err(undecoded)?);
        }
        Ok(StaticSoundData {
            sample_rate: decoding.rate,
            frames: decoded.into(),
            settings: StaticSoundSettings::default(),
            slice: None,
        })
    };
    // symphonia can panic on a malformed file: that's the file's doing, so the sound fails as one
    // that doesn't decode does. gg-core's panic hook still logs it.
    panic::catch_unwind(AssertUnwindSafe(decode)).unwrap_or_else(|_| {
        let problem = "doesn't decode as WAV, Ogg Vorbis, FLAC or MP3: its decoder panicked on it";
        Err(bad(problem.to_owned()))
    })
}

/// A music's file as read: its bytes, which each play decodes, and their frames at their own rate.
pub(crate) struct Encoded {
    pub(super) bytes: Arc<[u8]>,
    pub(crate) frames: usize,
}

/// Reads the audio file at `path` for music `name` whole ([`Context::add_music`]), and checks that
/// a play can decode it.
///
/// The file must be WAV, Ogg Vorbis, FLAC or MP3 that says its rate and length. It must be at
/// least a frame long, of one channel or two, with a first packet that decodes. The rest decodes
/// only as it plays.
///
/// Fails with `asset.bad_music` if the file can't be read, isn't a regular file, is more than
/// 64 MiB, or isn't such audio.
///
/// [`Context::add_music`]: crate::Context::add_music
pub(crate) fn read_music(name: &str, path: &Path, files: &Files) -> Result<Encoded> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let bad = |problem: String| {
        let message = format!("music {name:?} at {} {problem}", path.display());
        Error::new(codes::ASSET_BAD_MUSIC, message)
    };
    // One byte past the most, so a longer file is refused.
    let bytes = (files.read(path, MAX_MUSIC + 1))
        .map_err(|error| bad("can't be read".to_owned()).with_source(error))?;
    if bytes.len() as u64 > MAX_MUSIC {
        return Err(bad(format!("is more than {} MiB", MAX_MUSIC >> 20)));
    }
    let bytes: Arc<[u8]> = bytes.into();
    // In the message, not as a source, like a sound's.
    let undecoded = |error: FromFileError| {
        bad(format!(
            "doesn't decode as WAV, Ogg Vorbis, FLAC or MP3 of one or two channels: {error}"
        ))
    };
    let check = || {
        let mut stream = Stream::new(bytes.clone(), name).map_err(undecoded)?;
        if stream.frames == 0 {
            return Err(bad("holds no audio".to_owned()));
        }
        stream.decode().map_err(undecoded)?;
        Ok(stream.frames)
    };
    // Like a sound's: a symphonia panic on a malformed file is the file's doing.
    let frames = panic::catch_unwind(AssertUnwindSafe(check)).unwrap_or_else(|_| {
        let problem = "doesn't decode as WAV, Ogg Vorbis, FLAC or MP3: its decoder panicked on it";
        Err(bad(problem.to_owned()))
    })?;
    Ok(Encoded { bytes, frames })
}

/// A file's default audio track read packet by packet, with a codec that decodes each packet.
///
/// Both are made the way kira's decoders make them. Sounds decode whole through it, and a music's
/// [`Stream`] decodes through it as a play goes.
pub(super) struct Decoding {
    pub(super) reader: Box<dyn FormatReader>,
    pub(super) codec: Box<dyn AudioDecoder>,
    pub(super) track: u32,
    pub(super) rate: u32,
    /// The frame count, if its file says.
    pub(super) frames: Option<u64>,
}

impl Decoding {
    fn new(bytes: impl AsRef<[u8]> + Send + Sync + 'static) -> Result<Self, FromFileError> {
        let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
        let probe = symphonia::default::get_probe();
        let reader = probe.probe(
            &Hint::default(),
            source,
            Default::default(),
            Default::default(),
        )?;
        let track =
            (reader.default_track(TrackType::Audio)).ok_or(FromFileError::NoDefaultTrack)?;
        let Some(CodecParameters::Audio(parameters)) = &track.codec_params else {
            return Err(FromFileError::NoDefaultTrack);
        };
        let rate = (parameters.sample_rate).ok_or(FromFileError::UnknownSampleRate)?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate) {
            let message = format!(
                "sample rate {rate} Hz is outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE} Hz"
            );
            let error = io::Error::new(io::ErrorKind::InvalidData, message);
            return Err(FromFileError::IoError(error));
        }
        let codecs = symphonia::default::get_codecs();
        let codec = codecs.make_audio_decoder(parameters, &Default::default())?;
        let (track, frames) = (track.id, track.num_frames);
        Ok(Self {
            reader,
            codec,
            track,
            rate,
            frames,
        })
    }

    /// `None` past the last packet.
    fn decode(&mut self) -> Result<Option<GenericAudioBufferRef<'_>>, FromFileError> {
        let packet = loop {
            match self.reader.next_packet()? {
                Some(packet) if packet.track_id == self.track => break packet,
                Some(_) => {}
                None => return Ok(None),
            }
        };
        Ok(Some(self.codec.decode(&packet)?))
    }
}

/// Decodes a music's bytes for kira's stream, like kira's own decoder except that it resets the
/// codec on a seek.
///
/// kira 0.12.6's decoder doesn't reset it. So the packet after a seek, as at a loop's end, runs on
/// from those before it, because Vorbis's and MP3's packets overlap. Every later frame then plays
/// a block out of place. Once kira resets the codec, `StreamingSoundData::from_cursor` can replace
/// this.
pub(super) struct Stream {
    pub(super) decoding: Decoding,
    /// The frame count, as its file says.
    pub(super) frames: usize,
    /// The frame the next decode starts at, as kira counts: where the last seek landed, plus the
    /// frames decoded since.
    pub(super) at: usize,
    /// The music's name, for `audio.music_short`.
    pub(super) name: Box<str>,
    /// Whether it warned that its file decodes fewer frames than it says. It warns once a play.
    pub(super) short: bool,
    /// After a decoder panic the stream decodes no more.
    pub(super) panicked: bool,
}

/// The most frames of silence a decode gives past a file's last packet.
const SILENCE: usize = 4_096;

impl Stream {
    /// A stream of `bytes` ([`Decoding::new`]) whose file says its frames, as kira's stream needs.
    pub(super) fn new(bytes: Arc<[u8]>, name: &str) -> Result<Self, FromFileError> {
        let decoding = Decoding::new(bytes)?;
        let frames = decoding.frames.ok_or(FromFileError::UnknownDuration)?;
        let frames = usize::try_from(frames).map_err(|_| FromFileError::UnknownDuration)?;
        Ok(Self {
            decoding,
            frames,
            at: 0,
            name: name.into(),
            short: false,
            panicked: false,
        })
    }

    /// Silence from where the file's packets ran out to the frames it says, at most [`SILENCE`] at
    /// a time.
    ///
    /// kira asks for frames until its frame index is reached, and would spin forever on none. So
    /// this gives a frame even at the end.
    fn silence(&mut self) -> Vec<Frame> {
        if !self.short {
            self.short = true;
            let (name, frames, at) = (&self.name, self.frames, self.at);
            warn!(
                code = codes::AUDIO_MUSIC_SHORT.as_str(),
                music = &**name,
                frames,
                decoded = at,
                "Music {name:?} says it holds {frames} frames but decodes {at}: the rest plays \
                 as silence"
            );
        }
        vec![Frame::ZERO; self.frames.saturating_sub(self.at).clamp(1, SILENCE)]
    }

    /// Runs `decode` on kira's thread, which catches no panic.
    ///
    /// A symphonia panic past the first packet is the file's doing, because [`read_music`] checked
    /// the first packet. The decode then fails like a file that doesn't decode, stopping the play
    /// with `audio.music_failed`. That's instead of ending the thread and leaving the play silent
    /// for good. After one panic, it fails at once. gg-core's panic hook still logs the panic.
    fn caught<T>(
        &mut self,
        decode: impl FnOnce(&mut Self) -> Result<T, FromFileError>,
    ) -> Result<T, FromFileError> {
        let panicked = || {
            let message = "its decoder panicked on it";
            FromFileError::IoError(io::Error::new(io::ErrorKind::InvalidData, message))
        };
        if self.panicked {
            return Err(panicked());
        }
        panic::catch_unwind(AssertUnwindSafe(|| decode(self))).unwrap_or_else(|_| {
            self.panicked = true;
            Err(panicked())
        })
    }
}

impl Decoder for Stream {
    type Error = FromFileError;

    fn sample_rate(&self) -> u32 {
        self.decoding.rate
    }

    fn num_frames(&self) -> usize {
        self.frames
    }

    fn decode(&mut self) -> Result<Vec<Frame>, FromFileError> {
        let decoded = self.caught(|stream| match stream.decoding.decode()? {
            Some(buffer) => frames(&buffer),
            None => Ok(stream.silence()),
        })?;
        self.at += decoded.len();
        Ok(decoded)
    }

    fn seek(&mut self, index: usize) -> Result<usize, FromFileError> {
        self.caught(|stream| {
            let to = SeekTo::Timestamp {
                ts: Timestamp::new(index as i64),
                track_id: stream.decoding.track,
            };
            let seeked = stream.decoding.reader.seek(SeekMode::Accurate, to)?;
            // Without a reset, the codec runs on from what it decoded before the seek.
            stream.decoding.codec.reset();
            let at = usize::try_from(seeked.actual_ts.get()).unwrap_or(0);
            stream.at = at.min(stream.frames);
            Ok(stream.at)
        })
    }
}

/// What `buffer` holds as kira's frames.
///
/// Fails if it holds more than two channels.
fn frames(buffer: &GenericAudioBufferRef) -> Result<Vec<Frame>, FromFileError> {
    match buffer {
        GenericAudioBufferRef::U8(buffer) => frames_of(buffer),
        GenericAudioBufferRef::U16(buffer) => frames_of(buffer),
        GenericAudioBufferRef::U24(buffer) => frames_of(buffer),
        GenericAudioBufferRef::U32(buffer) => frames_of(buffer),
        GenericAudioBufferRef::S8(buffer) => frames_of(buffer),
        GenericAudioBufferRef::S16(buffer) => frames_of(buffer),
        GenericAudioBufferRef::S24(buffer) => frames_of(buffer),
        GenericAudioBufferRef::S32(buffer) => frames_of(buffer),
        GenericAudioBufferRef::F32(buffer) => frames_of(buffer),
        GenericAudioBufferRef::F64(buffer) => frames_of(buffer),
    }
}

/// [`frames`] for samples of type `S`: one channel fills both sides of a frame, two fill one each.
fn frames_of<S: Sample>(buffer: &AudioBuffer<S>) -> Result<Vec<Frame>, FromFileError>
where
    f32: FromSample<S>,
{
    let sample = |sample: &S| -> f32 { (*sample).into_sample() };
    match (buffer.num_planes(), buffer.plane(0), buffer.plane(1)) {
        (1, Some(mono), _) => Ok(mono.iter().map(|s| Frame::from_mono(sample(s))).collect()),
        (2, Some(left), Some(right)) => Ok((left.iter().zip(right))
            .map(|(l, r)| Frame::new(sample(l), sample(r)))
            .collect()),
        _ => Err(FromFileError::UnsupportedChannelConfiguration),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A valid 16-bit mono PCM WAV with `sample_rate` Hz and `frames` zeroed samples.
    fn wav_with_rate(sample_rate: u32, frames: usize) -> Vec<u8> {
        let data_len = (frames * 2) as u32;
        let riff_len = 36 + data_len;
        let byte_rate = sample_rate.saturating_mul(2);
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_len.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(44 + data_len as usize, 0);
        out
    }

    #[test]
    fn sample_rates_outside_the_safe_range_are_refused() {
        for rate in [0, 1, 40, MIN_SAMPLE_RATE - 1, MAX_SAMPLE_RATE + 1] {
            let wav = wav_with_rate(rate, 4);
            let err = decode_bytes("crafted", Path::new("crafted.wav"), wav, MAX_SOUND_FRAMES)
                .expect_err("out-of-range sample rate must be refused");
            assert_eq!(err.code(), codes::ASSET_BAD_SOUND, "rate={rate}: {err}");
        }

        for rate in [MIN_SAMPLE_RATE, 44_100, MAX_SAMPLE_RATE] {
            let wav = wav_with_rate(rate, 4);
            let data = decode_bytes("valid", Path::new("valid.wav"), wav, MAX_SOUND_FRAMES)
                .expect("in-range sample rate should decode");
            assert_eq!(data.sample_rate, rate);
            assert_eq!(data.frames.len(), 4);
        }
    }
}
