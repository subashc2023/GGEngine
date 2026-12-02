//! A sound's spectrogram in a window of its own, opened from the Assets panel.
//!
//! It decodes and draws on a thread, as the tool API's `spectrogram` does (gg-api's
//! `Spectrogram` says how the image reads), and labels the image's axes and what the sound
//! measures.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use gg_api::SoundFacts;
use gg_engine::egui::{self, Align2, Color32, FontId, Grid, Id, Sense, Stroke, vec2};
use gg_engine::math::libm::log2f;
use tracing::warn;

/// The image's columns and rows.
const SIZE: [u32; 2] = [1024, 256];

/// The most bytes a sound's file may hold to be shown: a game's music's most.
const MOST_BYTES: u64 = 64 << 20;

/// The frequencies labeled beside the image, which its dashed lines mark.
const MARKED: [(f32, &str); 3] = [(100.0, "100 Hz"), (1_000.0, "1 kHz"), (10_000.0, "10 kHz")];

/// The width of the frequencies' labels beside the image, in points.
const LABELS: f32 = 48.0;

/// Whether the file at `path` is one a spectrogram decodes: WAV, Ogg Vorbis, FLAC or MP3, by its
/// extension in any case.
pub fn is_sound(path: &Path) -> bool {
    let extension = path
        .extension()
        .map(|extension| extension.to_ascii_lowercase());
    extension.is_some_and(|extension| {
        ["wav", "ogg", "flac", "mp3"]
            .map(Into::into)
            .contains(&extension)
    })
}

/// The spectrogram shown, if any: one at a time.
#[derive(Default)]
pub struct Spectrograms {
    shown: Option<Shown>,
}

struct Shown {
    path: PathBuf,
    state: State,
}

enum State {
    Drawing(Receiver<Result<gg_engine::SoundImage, String>>),
    Drawn {
        texture: egui::TextureHandle,
        facts: SoundFacts,
    },
    /// Why it couldn't be drawn, which was logged.
    Failed(String),
}

impl Spectrograms {
    /// The sound whose spectrogram is open.
    #[cfg(test)]
    pub fn shown(&self) -> Option<&Path> {
        self.shown.as_ref().map(|shown| shown.path.as_path())
    }

    /// Starts drawing the spectrogram of the sound at `path`, in place of any shown.
    pub fn open(&mut self, path: PathBuf) {
        let (send, drawn) = mpsc::channel();
        let read = path.clone();
        thread::spawn(move || {
            let _ = send.send(draw(&read));
        });
        self.shown = Some(Shown {
            path,
            state: State::Drawing(drawn),
        });
    }

    /// Shows the window, while a spectrogram is open.
    ///
    /// The window says it's drawing until the thread is done, then shows the image with its axes
    /// and what the sound measures, or why it couldn't be drawn. Closing it drops the spectrogram.
    pub fn show(&mut self, ctx: &egui::Context) {
        let Some(shown) = &mut self.shown else {
            return;
        };
        if let State::Drawing(drawing) = &shown.state {
            let done = match drawing.try_recv() {
                Ok(done) => Some(done),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("its thread panicked".to_owned())),
            };
            shown.state = match done {
                None => {
                    ctx.request_repaint();
                    return show_window(ctx, &mut self.shown);
                }
                Some(Ok(image)) => {
                    let size = image.size.map(|side| side as usize);
                    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, &image.pixels);
                    let name = format!("spectrogram {}", shown.path.display());
                    let texture = ctx.load_texture(name, pixels, egui::TextureOptions::LINEAR);
                    State::Drawn {
                        texture,
                        facts: image.facts,
                    }
                }
                Some(Err(why)) => {
                    let path = shown.path.display();
                    warn!(code = "editor.no_spectrogram", path = %path, "{why}");
                    State::Failed(why)
                }
            };
        }
        show_window(ctx, &mut self.shown);
    }
}

/// Reads and draws the sound at `path`, or says why it can't.
fn draw(path: &Path) -> Result<gg_engine::SoundImage, String> {
    let file =
        fs::File::open(path).map_err(|error| format!("Can't read {}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    // One byte past the most, so a longer file is refused.
    (file.take(MOST_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("Can't read {}: {error}", path.display()))?;
    if bytes.len() as u64 > MOST_BYTES {
        return Err(format!(
            "{} is more than {} MiB",
            path.display(),
            MOST_BYTES >> 20
        ));
    }
    gg_engine::spectrogram(path, bytes, SIZE).map_err(|error| error.to_string())
}

/// Shows `shown`'s window, and drops it once closed.
fn show_window(ctx: &egui::Context, shown: &mut Option<Shown>) {
    let Some(Shown { path, state }) = shown.as_ref() else {
        return;
    };
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let mut open = true;
    egui::Window::new(format!("Spectrogram: {name}"))
        .id(Id::unique("gg editor spectrogram"))
        .open(&mut open)
        .default_width(640.0)
        .resizable(true)
        .show(ctx, |ui| match state {
            State::Drawing(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Decoding");
                });
            }
            State::Failed(why) => {
                ui.colored_label(ui.visuals().error_fg_color, why.as_str());
            }
            State::Drawn { texture, facts } => {
                image(ui, texture, facts);
                ui.add_space(6.0);
                measured(ui, facts);
            }
        });
    if !open {
        *shown = None;
    }
}

/// The image across the window's width, with its frequencies labeled on the left and its times
/// below.
fn image(ui: &mut egui::Ui, texture: &egui::TextureHandle, facts: &SoundFacts) {
    let width = (ui.available_width() - LABELS).max(64.0);
    let height = width * SIZE[1] as f32 / SIZE[0] as f32;
    let line = ui.text_style_height(&egui::TextStyle::Small);
    let (rect, _) = ui.allocate_exact_size(vec2(LABELS + width, height + line), Sense::hover());
    let shown = egui::Rect::from_min_size(rect.min + vec2(LABELS, 0.0), vec2(width, height));
    let painter = ui.painter_at(rect);
    let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    painter.image(texture.id(), shown, whole, Color32::WHITE);
    let color = ui.visuals().weak_text_color();
    let font = FontId::proportional(line * 0.9);
    let octaves = log2f(facts.high_hz / facts.low_hz);
    for (hz, label) in MARKED {
        if !(facts.low_hz..facts.high_hz).contains(&hz) {
            continue;
        }
        let y = shown.max.y - log2f(hz / facts.low_hz) / octaves * height;
        let at = egui::pos2(shown.min.x - 4.0, y);
        painter.text(at, Align2::RIGHT_CENTER, label, font.clone(), color);
        let tick = [at + vec2(2.0, 0.0), egui::pos2(shown.min.x, y)];
        painter.line_segment(tick, Stroke::new(1.0, color));
    }
    let below = shown.max.y + 1.0;
    painter.text(
        egui::pos2(shown.min.x, below),
        Align2::LEFT_TOP,
        "0 s",
        font.clone(),
        color,
    );
    let end = format!("{:.2} s", facts.seconds);
    painter.text(
        egui::pos2(shown.max.x, below),
        Align2::RIGHT_TOP,
        end,
        font,
        color,
    );
}

/// What the sound measures, a row each.
fn measured(ui: &mut egui::Ui, facts: &SoundFacts) {
    let level = |db: f32| {
        if db <= SoundFacts::FLOOR_DB {
            "silent".to_owned()
        } else {
            format!("{db:.1} dBFS")
        }
    };
    let [below, middle, above] = facts.bands.map(|share| share * 100.0);
    let rows = [
        (
            "Length",
            format!("{:.3} s at {} Hz", facts.seconds, facts.rate),
        ),
        ("Peak", level(facts.peak_db)),
        ("RMS", level(facts.rms_db)),
        ("Clipped", format!("{} samples", facts.clipped)),
        (
            "Silent",
            format!(
                "{:.3} s before, {:.3} s after",
                facts.silent[0], facts.silent[1]
            ),
        ),
        ("Loudest", format!("{:.0} Hz", facts.loudest_hz)),
        ("Centroid", format!("{:.0} Hz", facts.centroid_hz)),
        (
            "Bands",
            format!("{below:.0}% under 250 Hz, {middle:.0}% to 4 kHz, {above:.0}% above"),
        ),
    ];
    Grid::new("gg editor spectrogram facts")
        .num_columns(2)
        .show(ui, |ui| {
            for (name, value) in rows {
                ui.weak(name);
                ui.label(value);
                ui.end_row();
            }
        });
}

#[cfg(test)]
mod tests {
    use gg_engine::egui::{Pos2, RawInput, Rect};

    use super::*;
    use crate::assets::tests::{Scratch, texts};

    /// A WAV file of a 1 kHz square wave, 16-bit mono at 48 kHz, a tenth of a second.
    fn buzz() -> Vec<u8> {
        let samples: Vec<i16> = (0..4_800)
            .map(|at| if at % 48 < 24 { 8_000 } else { -8_000 })
            .collect();
        let data = (samples.len() * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        // Format length; PCM, one channel; frames and bytes a second; bytes a frame, bits a
        // sample.
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&[1, 0, 1, 0]);
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&96_000u32.to_le_bytes());
        bytes.extend_from_slice(&[2, 0, 16, 0]);
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    /// Runs frames of `spectrograms` until `done` holds of the text drawn, or panics after 10 s.
    fn shown_until(
        ctx: &egui::Context,
        spectrograms: &mut Spectrograms,
        done: impl Fn(&[(String, Rect)]) -> bool,
    ) -> Vec<(String, Rect)> {
        let started = std::time::Instant::now();
        loop {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
                ..RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| spectrograms.show(ui.ctx()));
            output.textures_delta.clear();
            let drawn = texts(&output.shapes);
            if done(&drawn) {
                return drawn;
            }
            assert!(started.elapsed().as_secs() < 10, "never done: {drawn:?}");
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Sounds are known by extension, in any case.
    #[test]
    fn sounds_are_known_by_extension() {
        for (name, sound) in [
            ("hit.wav", true),
            ("theme.OGG", true),
            ("a.flac", true),
            ("b.mp3", true),
            ("hit.wav.meta", false),
            ("wav", false),
            ("stone.png", false),
        ] {
            assert_eq!(is_sound(Path::new(name)), sound, "{name}");
        }
    }

    /// A sound's window shows its image's axes and what it measures. One that doesn't decode says
    /// why, and closing drops it.
    #[test]
    fn a_window_shows_a_sounds_spectrogram_and_facts() {
        let scratch = Scratch::new("spectrogram");
        let path = scratch.0.join("buzz.wav");
        fs::write(&path, buzz()).expect("written");
        let ctx = egui::Context::default();
        let mut spectrograms = Spectrograms::default();
        spectrograms.open(path);
        let has = |text: &str| {
            let text = text.to_owned();
            move |drawn: &[(String, Rect)]| drawn.iter().any(|(shown, _)| *shown == text)
        };
        let drawn = shown_until(&ctx, &mut spectrograms, has("Loudest"));
        for text in [
            "Spectrogram: buzz.wav",
            "1 kHz",
            "10 kHz",
            "0 s",
            "0.10 s",
            "1008 Hz",
        ] {
            assert!(
                drawn.iter().any(|(shown, _)| shown == text),
                "{text}: {drawn:?}"
            );
        }
        let noise = scratch.0.join("noise.wav");
        fs::write(&noise, b"noise").expect("written");
        spectrograms.open(noise);
        let failed = |drawn: &[(String, Rect)]| {
            drawn
                .iter()
                .any(|(shown, _)| shown.contains("doesn't decode"))
        };
        shown_until(&ctx, &mut spectrograms, failed);
        spectrograms.shown = None;
        let none = shown_until(&ctx, &mut spectrograms, |_| true);
        assert!(none.is_empty(), "{none:?}");
    }
}
