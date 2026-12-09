//! Sounds recorded from the default input device, such as a microphone. Development builds only.
//!
//! cpal's input stream hands samples to a buffer behind a lock on its own thread, which grows
//! the buffer as it records. A tool records, never a game, so its audio thread may allocate.
//!
//! On macOS the OS asks once whether the app recording may use the microphone: a terminal's, for
//! an app run from it. Until it's allowed, the device records silence.

use std::sync::{Arc, Mutex, PoisonError};

use gg_core::math::libm::log10f;
use gg_core::{Error, Result};
use kira::Frame;
use kira::backend::cpal::cpal;
use tracing::info;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use super::decode::MAX_SOUND_FRAMES;
use super::spectrogram::DecodedSound;
use crate::codes;

/// A recording from the default input device, recording until stopped.
pub struct SoundRecorder {
    /// Dropped to stop recording.
    stream: cpal::Stream,
    taken: Arc<Mutex<Taken>>,
    rate: u32,
}

/// What the input stream has taken.
#[derive(Default)]
struct Taken {
    frames: Vec<Frame>,
    /// The loudest sample since the level was last read.
    peak: f32,
    /// Why the stream failed, if it did.
    failed: Option<String>,
}

impl Taken {
    /// Takes `samples` of `channels` channels a frame, a mono device's in both ears. Past a
    /// sound's most frames, it takes no more.
    fn take<T>(&mut self, samples: &[T], channels: usize)
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        for frame in samples.chunks_exact(channels.max(1)) {
            let left = frame[0].to_sample::<f32>();
            let right = frame
                .get(1)
                .map_or(left, |&sample| sample.to_sample::<f32>());
            self.peak = self.peak.max(left.abs()).max(right.abs());
            if self.frames.len() < MAX_SOUND_FRAMES {
                self.frames.push(Frame { left, right });
            }
        }
    }
}

impl SoundRecorder {
    /// Starts recording from the default input device, at its own rate.
    ///
    /// # Errors
    ///
    /// - `engine.no_microphone`: there's no input device, or it won't record in any format
    ///   cpal reads.
    pub fn start() -> Result<Self> {
        let failed = |why: String| Error::new(codes::ENGINE_NO_MICROPHONE, why);
        let host = cpal::default_host();
        let device = (host.default_input_device())
            .ok_or_else(|| failed("There's no input device to record from".to_owned()))?;
        let config = (device.default_input_config())
            .map_err(|error| failed(format!("The input device won't record: {error}")))?;
        let taken = Arc::new(Mutex::new(Taken::default()));
        let channels = usize::from(config.channels());
        let rate = config.sample_rate();
        let stream = match config.sample_format() {
            SampleFormat::F32 => stream::<f32>(&device, &config, &taken, channels),
            SampleFormat::F64 => stream::<f64>(&device, &config, &taken, channels),
            SampleFormat::I16 => stream::<i16>(&device, &config, &taken, channels),
            SampleFormat::I32 => stream::<i32>(&device, &config, &taken, channels),
            SampleFormat::I8 => stream::<i8>(&device, &config, &taken, channels),
            SampleFormat::U16 => stream::<u16>(&device, &config, &taken, channels),
            SampleFormat::U8 => stream::<u8>(&device, &config, &taken, channels),
            format => {
                return Err(failed(format!(
                    "The input device records {format:?} samples, which aren't read"
                )));
            }
        }
        .map_err(|error| failed(format!("The input device won't record: {error}")))?;
        (stream.play())
            .map_err(|error| failed(format!("The input device won't start: {error}")))?;
        info!(rate, channels, "Recording started");
        Ok(Self {
            stream,
            taken,
            rate,
        })
    }

    /// Frames a second.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// The seconds recorded so far.
    pub fn seconds(&self) -> f64 {
        let frames = self.lock().frames.len();
        frames as f64 / f64::from(self.rate)
    }

    /// Whether it holds a sound's most frames, and takes no more.
    pub fn full(&self) -> bool {
        self.lock().frames.len() >= MAX_SOUND_FRAMES
    }

    /// The loudest sample since this was last read, in dBFS, or `None` for silence.
    pub fn peak_db(&mut self) -> Option<f32> {
        let peak = std::mem::take(&mut self.lock().peak);
        (peak > 0.0).then(|| 20.0 * log10f(peak))
    }

    /// Why the input stream failed, if it did. It records no more after.
    pub fn failed(&self) -> Option<String> {
        self.lock().failed.clone()
    }

    /// Stops recording, and gives what it recorded.
    pub fn stop(self) -> DecodedSound {
        let Self {
            stream,
            taken,
            rate,
        } = self;
        drop(stream);
        let frames =
            std::mem::take(&mut taken.lock().unwrap_or_else(PoisonError::into_inner).frames);
        info!(rate, frames = frames.len(), "Recording stopped");
        DecodedSound::from_frames(rate, frames)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Taken> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An input stream of `device` in `config`, of samples of `T`, taking them into `taken`.
fn stream<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    taken: &Arc<Mutex<Taken>>,
    channels: usize,
) -> std::result::Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let [into, failing] = [taken.clone(), taken.clone()];
    device.build_input_stream::<T, _, _>(
        config.config(),
        move |samples: &[T], _: &cpal::InputCallbackInfo| {
            let mut taken = into.lock().unwrap_or_else(PoisonError::into_inner);
            taken.take(samples, channels);
        },
        move |error| {
            let mut taken = failing.lock().unwrap_or_else(PoisonError::into_inner);
            taken.failed.get_or_insert_with(|| error.to_string());
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples of any format come in as frames, a mono device's in both ears, and the level
    /// is the loudest since last read.
    #[test]
    fn samples_come_in_as_frames() {
        let mut taken = Taken::default();
        taken.take(&[i16::MAX, 0, i16::MIN / 2, 16_384], 2);
        taken.take(&[0.25f32, -0.5], 1);
        let frames: Vec<(f32, f32)> = (taken.frames.iter())
            .map(|frame| (frame.left, frame.right))
            .collect();
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let expected = [(1.0, 0.0), (-0.5, 0.5), (0.25, 0.25), (-0.5, -0.5)];
        assert_eq!(frames.len(), expected.len());
        for (got, want) in frames.iter().zip(expected) {
            assert!(near(got.0, want.0) && near(got.1, want.1), "{frames:?}");
        }
        assert!(near(taken.peak, 1.0), "{}", taken.peak);
        let mut quiet = Taken::default();
        quiet.take(&[128u8, 64], 2);
        assert!(near(quiet.peak, 0.5), "{}", quiet.peak);
    }
}
