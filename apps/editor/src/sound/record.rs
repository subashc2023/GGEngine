//! Recording from the microphone into a folder, from the Assets panel's Record.
//!
//! A window shows the seconds recorded and the level. Stop and save writes the recording as
//! `recording.wav` in the folder, or `recording-2.wav` and on if taken, and shows its
//! spectrogram. If no sound had come yet, it writes nothing and says so. Cancel or closing the
//! window drops it. A recording stops and saves itself at a sound's most frames, some 6 minutes at
//! 48 kHz.

use std::path::PathBuf;

use gg_engine::egui::{self, Color32, Id};
use gg_engine::{DecodedSound, SoundRecorder};
use tracing::warn;

use super::unused;
use crate::codes;

/// The quietest level the meter shows, in dBFS.
const QUIETEST: f32 = -60.0;

/// How fast the meter falls, in dB a second.
const FALLS: f32 = 30.0;

/// What records: gg-engine's [`SoundRecorder`], or a test's.
pub trait Recorder {
    /// [`SoundRecorder::seconds`].
    fn seconds(&self) -> f64;
    /// [`SoundRecorder::peak_db`].
    fn peak_db(&mut self) -> Option<f32>;
    /// [`SoundRecorder::full`].
    fn full(&self) -> bool;
    /// [`SoundRecorder::failed`].
    fn failed(&self) -> Option<String>;
    /// [`SoundRecorder::stop`].
    fn stop(self: Box<Self>) -> DecodedSound;
}

impl Recorder for SoundRecorder {
    fn seconds(&self) -> f64 {
        SoundRecorder::seconds(self)
    }

    fn peak_db(&mut self) -> Option<f32> {
        SoundRecorder::peak_db(self)
    }

    fn full(&self) -> bool {
        SoundRecorder::full(self)
    }

    fn failed(&self) -> Option<String> {
        SoundRecorder::failed(self)
    }

    fn stop(self: Box<Self>) -> DecodedSound {
        SoundRecorder::stop(*self)
    }
}

/// A recording into a folder, or why it couldn't start or go on.
pub(super) struct Recording {
    folder: PathBuf,
    state: State,
}

enum State {
    Recording {
        recorder: Box<dyn Recorder>,
        /// The meter's level, in dBFS, falling from each peak.
        level: f32,
    },
    Failed(String),
}

/// What became of a recording this frame.
pub(super) enum Done {
    /// It goes on.
    Not,
    /// It was dropped.
    Dropped,
    /// It was saved, at this path.
    Saved(PathBuf),
}

impl Recording {
    /// A recording into `folder` through `recorder`, or the reason it didn't start.
    pub(super) fn new(folder: PathBuf, recorder: Result<Box<dyn Recorder>, String>) -> Self {
        let state = match recorder {
            Ok(recorder) => State::Recording {
                recorder,
                level: QUIETEST,
            },
            Err(why) => {
                warn!(
                    code = codes::EDITOR_NO_MICROPHONE.as_str(),
                    folder = %folder.display(),
                    "{why}"
                );
                State::Failed(why)
            }
        };
        Self { folder, state }
    }

    /// Shows the recording's window, and says what became of it.
    pub(super) fn show(&mut self, ctx: &egui::Context) -> Done {
        let mut done = Done::Not;
        let mut open = true;
        let title = format!("Recording into {}", super::name(&self.folder));
        egui::Window::new(title)
            .id(Id::unique("gg editor recording"))
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| match &mut self.state {
                State::Failed(why) => {
                    ui.colored_label(ui.visuals().error_fg_color, why.as_str());
                }
                State::Recording { recorder, level } => {
                    ctx.request_repaint();
                    let falls = FALLS * ui.input(|input| input.stable_dt);
                    let peak = recorder.peak_db().unwrap_or(QUIETEST);
                    *level = peak.max(*level - falls).max(QUIETEST);
                    ui.label(format!("Recording: {:.1} s", recorder.seconds()));
                    let filled = (*level - QUIETEST) / -QUIETEST;
                    let color = if *level > -1.0 {
                        Color32::from_rgb(230, 60, 50)
                    } else {
                        Color32::from_rgb(80, 200, 110)
                    };
                    let meter = egui::ProgressBar::new(filled)
                        .fill(color)
                        .text(format!("{:.0} dBFS", *level));
                    ui.add(meter);
                    let mut stop = recorder.full();
                    ui.horizontal(|ui| {
                        stop |= ui.button("Stop and save").clicked();
                        if ui.button("Cancel").clicked() {
                            done = Done::Dropped;
                        }
                    });
                    if let Some(why) = recorder.failed() {
                        warn!(code = codes::EDITOR_NO_MICROPHONE.as_str(), "{why}");
                        self.state = State::Failed(why);
                    } else if stop {
                        done = self.save();
                    }
                }
            });
        if !open {
            done = Done::Dropped;
        }
        done
    }

    /// Stops recording and writes what it recorded into the folder, or says why it couldn't.
    fn save(&mut self) -> Done {
        let State::Recording { recorder, .. } =
            std::mem::replace(&mut self.state, State::Failed(String::new()))
        else {
            return Done::Not;
        };
        let sound = recorder.stop();
        if sound.seconds() == 0.0 {
            let why = "Nothing was recorded: no sound came from the microphone".to_owned();
            warn!(code = codes::EDITOR_NO_MICROPHONE.as_str(), "{why}");
            self.state = State::Failed(why);
            return Done::Not;
        }
        let path = unused(&self.folder, "recording");
        match std::fs::write(&path, sound.wav()) {
            Ok(()) => Done::Saved(path),
            Err(error) => {
                let why = format!("Can't write {}: {error}", path.display());
                warn!(code = codes::EDITOR_SOUND_FILE.as_str(), path = %path.display(), "{why}");
                self.state = State::Failed(why);
                Done::Not
            }
        }
    }

    /// The folder it records into.
    #[cfg(test)]
    pub(super) fn folder(&self) -> &std::path::Path {
        &self.folder
    }
}
