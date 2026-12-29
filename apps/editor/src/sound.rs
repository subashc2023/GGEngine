//! A sound's spectrogram in a window of its own, opened from the Assets panel, to look at and
//! listen to.
//!
//! It decodes and draws on a thread, as the tool API's `spectrogram` does (gg-api's
//! `Spectrogram` says how the image reads), and labels the image's axes and what the part shown
//! measures.
//!
//! - Play, or Space with the pointer over the window, plays the selection, else from the marker
//!   or the left edge to the end. Loop loops it. A line follows what plays.
//! - A click sets the marker, a drag selects a stretch of time, and a double click shows the whole
//!   sound again.
//! - Cmd+scroll (Ctrl+scroll off macOS) or a pinch zooms time about the cursor; with Option (Alt)
//!   held, frequency. Scrolling pans either way.
//! - Below the image: the time, frequency and level under the cursor.
//! - The image draws again for what's shown, at the window's pixels, on a thread. Until then the
//!   last image stretches to fit.
//! - Compared with another sound (Compare with shown, in a sound's menu in the Assets panel), it
//!   shows either sound or where they differ, as the tool API's `spectrogram` with `against` does,
//!   over the time and frequencies both cover. F flips between the two sounds. The zoom, the
//!   selection and the marker stay as it flips, and Play plays the sound shown. Below the
//!   difference: the distance and the regions that differ most, each with a button to zoom to it.
//! - A sound file's tones and bands of noise draw over it, to drag ([`lines`]). Lines hides them.
//! - Paint and Erase paint the spectrogram with a brush, made sound on a thread ([`brush`]).
//! - The Assets panel's Record records from the microphone into the folder it shows
//!   ([`record`]), then shows the recording's spectrogram.

mod brush;
mod lines;
mod record;

use std::fs;
use std::io::Read as _;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use gg_api::{Compared, SoundFacts, SoundRegion};
use gg_engine::egui::{
    self, Align2, Color32, FontId, Grid, Id, Key, Modifiers, Pos2, Rect, Sense, Stroke, pos2, vec2,
};
use gg_engine::math::libm::{floor, log2f, log10, pow, powf};
use gg_engine::{Comparison, Context, DecodedSound, SoundImage, SoundRecorder, SoundSpan};
use tracing::warn;

use crate::codes;
use brush::{Asked, Brush};
use lines::Lines;
use record::{Done, Recording};

pub use record::Recorder;

/// The first image's columns and rows, drawn before the window's size is known.
const FIRST: [u32; 2] = [1024, 256];

/// The most columns and rows an image takes, so it draws again quickly.
const MOST: [u32; 2] = [1600, 800];

/// The most bytes a sound's file may hold to be shown: a game's music's most.
const MOST_BYTES: u64 = 64 << 20;

/// The width of the frequencies' labels beside the image, in points.
const LABELS: f32 = 56.0;

/// The image's height over its width, and its least height in points.
const TALL: f32 = 0.4;
const LEAST_HEIGHT: f32 = 160.0;

/// The shortest stretch of time shown, in frames, and the fewest octaves.
const SHORTEST: f64 = 64.0;
const FEWEST_OCTAVES: f32 = 1.0 / 12.0;

/// The quietest level a comparison tells apart, in dBFS, as gg-engine's spectrograms draw it.
const QUIETEST: f32 = -80.0;

/// The colors of the selection, the marker and the line that follows what plays.
const SELECTED: Color32 = Color32::from_rgba_premultiplied(40, 60, 90, 60);
const MARKER: Color32 = Color32::from_rgb(120, 200, 255);
const PLAYHEAD: Color32 = Color32::from_rgb(120, 255, 140);

/// Whether the file at `path` is one a spectrogram decodes: WAV, Ogg Vorbis, FLAC or MP3, or a
/// sound file, by its extension in any case.
pub fn is_sound(path: &Path) -> bool {
    gg_api::asset::has_extension(path, gg_api::asset::SOUND_EXTENSIONS)
}

/// What plays a sound to listen to it, and records one: the editor's [`Context`], or a test's.
pub trait Ears {
    /// [`Context::listen`].
    fn listen(&mut self, sound: &DecodedSound, seconds: [f64; 2], looping: bool);
    /// [`Context::listening`].
    fn listening(&self) -> Option<f64>;
    /// [`Context::stop_listening`].
    fn stop_listening(&mut self);
    /// Starts recording from the default input device ([`SoundRecorder::start`]), or says why it
    /// can't.
    fn record(&mut self) -> Result<Box<dyn Recorder>, String>;
}

impl Ears for Context {
    fn listen(&mut self, sound: &DecodedSound, seconds: [f64; 2], looping: bool) {
        Context::listen(self, sound, seconds, looping);
    }

    fn listening(&self) -> Option<f64> {
        Context::listening(self)
    }

    fn stop_listening(&mut self) {
        Context::stop_listening(self);
    }

    fn record(&mut self) -> Result<Box<dyn Recorder>, String> {
        let recorder = SoundRecorder::start().map_err(|error| error.to_string())?;
        Ok(Box::new(recorder))
    }
}

/// The spectrogram shown, if any: one at a time.
#[derive(Default)]
pub struct Spectrograms {
    shown: Option<Shown>,
    /// A sound to compare the shown one with, decoding on its thread.
    comparing: Option<(PathBuf, Receiver<Result<DecodedSound, String>>)>,
    /// Whether to stop what plays at the next frame, because its sound is no longer shown.
    stop: bool,
    /// A recording from the microphone, one at a time.
    recording: Option<Recording>,
}

struct Shown {
    path: PathBuf,
    state: State,
}

enum State {
    Decoding(Receiver<Result<(DecodedSound, SoundImage), String>>),
    Looking(Box<Looked>),
    /// Why it couldn't be drawn, which was logged.
    Failed(String),
}

/// A sound decoded and drawn, as the window looks at it.
struct Looked {
    sound: DecodedSound,
    /// The sound it's compared with, if any.
    against: Option<Against>,
    /// Why the last sound to compare it with couldn't be, which was logged.
    unmatched: Option<String>,
    view: View,
    /// What the window shows, kept within the sound, or within what both cover while comparing.
    span: SoundSpan,
    drawn: Drawn,
    /// The image drawing again, on its thread.
    redrawing: Option<Receiver<Picture>>,
    /// Seconds from and to, in order.
    selection: Option<[f64; 2]>,
    marker: Option<f64>,
    looping: bool,
    /// Where the drag selecting started, in seconds.
    held: Option<f64>,
    /// A sound file's lines, to draw and drag.
    lines: Option<Lines>,
    /// The brush that paints it.
    brush: Brush,
    /// The sound decoding again since its file was written, on its thread.
    reading: Option<Receiver<Result<DecodedSound, String>>>,
    /// Why the file written last doesn't decode, which was logged.
    unread: Option<String>,
    /// Why the last drag of a line wasn't saved, which was logged. Shown until the next drag.
    unsaved: Option<String>,
    /// Whether the sound decoded again since the image was drawn.
    stale: bool,
    /// When the window last looked whether the file changed, in egui's seconds.
    looked_at: f64,
}

/// How often the window looks whether a sound file it shows changed, in seconds.
const LOOK_EVERY: f64 = 0.5;

/// A sound a spectrogram is compared with.
struct Against {
    path: PathBuf,
    sound: DecodedSound,
}

/// What a compared spectrogram shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    /// The sound, as it shows uncompared.
    Sound,
    /// The sound it's compared with.
    Against,
    /// Where they differ.
    Difference,
}

/// A sound drawn, or two compared.
enum Picture {
    One(SoundImage),
    Two(Box<Comparison>),
}

/// The last picture drawn, its pixels taken to its textures.
struct Drawn {
    /// The sound's image and texture, then the other's and the difference's while comparing.
    images: Vec<SoundImage>,
    textures: Vec<egui::TextureHandle>,
    compared: Option<Compared>,
}

impl Drawn {
    fn new(ctx: &egui::Context, path: &Path, picture: Picture) -> Self {
        let texture = |pixels: &[u8], size: [u32; 2], part: &str| {
            let size = size.map(|side| side as usize);
            let pixels = egui::ColorImage::from_rgba_unmultiplied(size, pixels);
            let name = format!("spectrogram {} {part}", path.display());
            ctx.load_texture(name, pixels, egui::TextureOptions::LINEAR)
        };
        let (mut images, pixels, compared) = match picture {
            Picture::One(image) => (vec![image], None, None),
            Picture::Two(comparison) => {
                let Comparison {
                    images,
                    pixels,
                    compared,
                } = *comparison;
                (Vec::from(images), Some(pixels), Some(compared))
            }
        };
        let mut textures: Vec<_> = (images.iter_mut().zip(["sound", "against"]))
            .map(|(image, part)| texture(&mem::take(&mut image.pixels), image.size, part))
            .collect();
        if let Some(pixels) = pixels {
            textures.push(texture(&pixels, images[0].size, "difference"));
        }
        Self {
            images,
            textures,
            compared,
        }
    }

    /// The image of `view`, or the sound's until a comparison is drawn.
    fn image(&self, view: View) -> &SoundImage {
        match view {
            View::Against if self.images.len() > 1 => &self.images[1],
            _ => &self.images[0],
        }
    }

    fn texture(&self, view: View) -> &egui::TextureHandle {
        let at = match view {
            View::Sound => 0,
            View::Against => 1,
            View::Difference => 2,
        };
        self.textures.get(at).unwrap_or(&self.textures[0])
    }
}

/// Where a span shows in a rectangle: time left to right, frequency bottom up in octaves.
#[derive(Clone, Copy)]
struct Axes {
    rect: Rect,
    span: SoundSpan,
}

impl Axes {
    fn length(&self) -> f64 {
        self.span.seconds[1] - self.span.seconds[0]
    }

    fn octaves(&self) -> f32 {
        log2f(self.span.hz[1] / self.span.hz[0])
    }

    fn seconds(&self, x: f32) -> f64 {
        let along = f64::from((x - self.rect.min.x) / self.rect.width());
        self.span.seconds[0] + along * self.length()
    }

    fn x(&self, seconds: f64) -> f32 {
        let along = (seconds - self.span.seconds[0]) / self.length();
        self.rect.min.x + along as f32 * self.rect.width()
    }

    fn hz(&self, y: f32) -> f32 {
        let up = (self.rect.max.y - y) / self.rect.height();
        self.span.hz[0] * powf(2.0, self.octaves() * up)
    }

    fn y(&self, hz: f32) -> f32 {
        self.rect.max.y - log2f(hz / self.span.hz[0]) / self.octaves() * self.rect.height()
    }
}

impl Spectrograms {
    /// The sound whose spectrogram is open.
    pub fn shown(&self) -> Option<&Path> {
        self.shown.as_ref().map(|shown| shown.path.as_path())
    }

    /// The sound decoding to compare the shown one with.
    #[cfg(test)]
    pub fn comparing(&self) -> Option<&Path> {
        self.comparing.as_ref().map(|(path, _)| path.as_path())
    }

    /// Starts decoding the sound at `path` to compare the shown one with, in place of any it's
    /// compared with. Nothing happens while none is shown.
    pub fn compare(&mut self, path: PathBuf) {
        if self.shown.is_none() {
            return;
        }
        let (send, decoded) = mpsc::channel();
        let read = path.clone();
        crate::spawn_named("gg-ed-snd-cmp", move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the panel may have moved on, and then nothing waits for the sound"
            )]
            let _ = send.send(read_sound(&read));
        });
        self.comparing = Some((path, decoded));
    }

    /// Starts recording from the microphone through `ears` into `folder`, unless recording
    /// already.
    pub fn record(&mut self, folder: PathBuf, ears: &mut dyn Ears) {
        if self.recording.is_none() {
            self.recording = Some(Recording::new(folder, ears.record()));
        }
    }

    /// The folder recording into, if any.
    #[cfg(test)]
    pub fn recording(&self) -> Option<&Path> {
        self.recording.as_ref().map(Recording::folder)
    }

    /// Starts drawing the spectrogram of the sound at `path`, in place of any shown, whose sound
    /// stops.
    pub fn open(&mut self, path: PathBuf) {
        let (send, drawn) = mpsc::channel();
        let read = path.clone();
        crate::spawn_named("gg-ed-snd-open", move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the panel may have moved on, and then nothing waits for the sound"
            )]
            let _ = send.send(decode(&read));
        });
        self.stop |= self.shown.is_some();
        self.comparing = None;
        self.shown = Some(Shown {
            path,
            state: State::Decoding(drawn),
        });
    }

    /// Shows the window, while a spectrogram is open, playing through `ears`.
    ///
    /// The window says it's decoding until the thread is done, then shows the image with its
    /// controls and axes, and what the part shown measures, or why it couldn't be drawn. Closing
    /// it drops the spectrogram and stops its sound.
    pub fn show(&mut self, ctx: &egui::Context, ears: &mut dyn Ears) {
        if let Some(recording) = &mut self.recording {
            match recording.show(ctx) {
                Done::Not => {}
                Done::Dropped => self.recording = None,
                Done::Saved(path) => {
                    self.recording = None;
                    self.open(path);
                }
            }
        }
        if mem::take(&mut self.stop) {
            ears.stop_listening();
        }
        let Some(Shown { path, state }) = &mut self.shown else {
            return;
        };
        if let State::Decoding(decoding) = state {
            match decoding.try_recv() {
                Err(TryRecvError::Empty) => ctx.request_repaint(),
                Ok(Ok((sound, image))) => {
                    *state = State::Looking(Box::new(Looked::new(ctx, path, sound, image)));
                }
                done => {
                    let why = match done {
                        Ok(Err(why)) => why,
                        _ => "its thread panicked".to_owned(),
                    };
                    let shown = path.display();
                    warn!(code = codes::EDITOR_NO_SPECTROGRAM.as_str(), path = %shown, "{why}");
                    *state = State::Failed(why);
                }
            }
        }
        if let (State::Looking(looked), Some((against, decoding))) = (&mut *state, &self.comparing)
        {
            match decoding.try_recv() {
                Err(TryRecvError::Empty) => ctx.request_repaint(),
                done => {
                    let against = against.clone();
                    self.comparing = None;
                    looked.compared_with(against, done);
                }
            }
        }
        let title = match state {
            State::Looking(looked) => match &looked.against {
                Some(against) => format!(
                    "Spectrogram: {} against {}",
                    name(path),
                    name(&against.path)
                ),
                None => format!("Spectrogram: {}", name(path)),
            },
            _ => format!("Spectrogram: {}", name(path)),
        };
        let mut open = true;
        egui::Window::new(title)
            .id(Id::unique("gg editor spectrogram"))
            .open(&mut open)
            .default_width(720.0)
            .resizable(true)
            .show(ctx, |ui| match state {
                State::Decoding(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Decoding");
                    });
                }
                State::Failed(why) => {
                    ui.colored_label(ui.visuals().error_fg_color, why.as_str());
                }
                State::Looking(looked) => looked.show(ui, path, ears),
            });
        if !open {
            self.shown = None;
            self.comparing = None;
            ears.stop_listening();
        }
    }
}

/// `path`'s file name.
fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

impl Looked {
    fn new(ctx: &egui::Context, path: &Path, sound: DecodedSound, image: SoundImage) -> Self {
        Self {
            span: image.span,
            drawn: Drawn::new(ctx, path, Picture::One(image)),
            sound,
            against: None,
            unmatched: None,
            view: View::Sound,
            redrawing: None,
            selection: None,
            marker: None,
            looping: false,
            held: None,
            lines: Lines::read(path),
            brush: Brush::default(),
            reading: None,
            unread: None,
            unsaved: None,
            stale: false,
            looked_at: 0.0,
        }
    }

    /// Takes the sound decoded again, and starts decoding it again if its file changed.
    fn reread(&mut self, ui: &egui::Ui, path: &Path) {
        if let Some(reading) = &self.reading {
            match reading.try_recv() {
                Err(TryRecvError::Empty) => {
                    ui.ctx().request_repaint();
                    return;
                }
                Ok(Ok(sound)) => {
                    self.sound = sound;
                    self.span = self.within(self.span);
                    self.unread = None;
                    self.stale = true;
                    self.brush.forget();
                }
                done => {
                    let why = match done {
                        Ok(Err(why)) => why,
                        _ => "its thread panicked".to_owned(),
                    };
                    let shown = path.display();
                    warn!(code = codes::EDITOR_SOUND_FILE.as_str(), path = %shown, "{why}");
                    self.unread = Some(why);
                }
            }
            self.reading = None;
        }
        let now = ui.input(|input| input.time);
        let Some(lines) = &mut self.lines else {
            return;
        };
        if now - self.looked_at >= LOOK_EVERY {
            self.looked_at = now;
            if lines.reread() {
                self.read_again(path);
            }
        }
        ui.ctx().request_repaint_after_secs(LOOK_EVERY as f32);
    }

    /// Starts decoding the sound again from its file.
    fn read_again(&mut self, path: &Path) {
        let (send, read) = mpsc::channel();
        let path = path.to_owned();
        crate::spawn_named("gg-ed-snd-read", move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the panel may have moved on, and then nothing waits for the sound"
            )]
            let _ = send.send(read_sound(&path));
        });
        self.reading = Some(read);
    }

    /// Compares the sound with the one at `path`, as decoded, or says why it can't. A window
    /// showing all it may goes on showing all it may.
    fn compared_with(
        &mut self,
        path: PathBuf,
        decoded: Result<Result<DecodedSound, String>, TryRecvError>,
    ) {
        match decoded {
            Ok(Ok(sound)) => {
                let whole = self.span == self.whole();
                self.against = Some(Against { path, sound });
                self.unmatched = None;
                self.view = View::Difference;
                self.span = if whole {
                    self.whole()
                } else {
                    self.within(self.span)
                };
            }
            done => {
                let why = match done {
                    Ok(Err(why)) => why,
                    _ => "its thread panicked".to_owned(),
                };
                let shown = path.display();
                warn!(code = codes::EDITOR_NO_SPECTROGRAM.as_str(), path = %shown, "{why}");
                self.unmatched = Some(why);
            }
        }
    }

    /// What the window may show: the sound, or what both cover while comparing.
    fn whole(&self) -> SoundSpan {
        match &self.against {
            Some(against) => self.sound.shared(&against.sound),
            None => self.sound.whole(),
        }
    }

    /// `span`, kept within [`whole`](Self::whole).
    fn within(&self, span: SoundSpan) -> SoundSpan {
        match &self.against {
            Some(against) => self.sound.within_shared(&against.sound, span),
            None => self.sound.within(span),
        }
    }

    /// The sound Play plays: the one compared with while it shows, else the sound.
    fn heard(&self) -> &DecodedSound {
        match (&self.against, self.view) {
            (Some(against), View::Against) => &against.sound,
            _ => &self.sound,
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, path: &Path, ears: &mut dyn Ears) {
        let window = ui.max_rect();
        let playing = ears.listening();
        let keys = ui.rect_contains_pointer(window) && !ui.ctx().egui_wants_keyboard_input();
        let space = keys && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Space));
        let flip = keys && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F));
        self.reread(ui, path);
        for why in self.unread.iter().chain(&self.unsaved) {
            ui.colored_label(ui.visuals().error_fg_color, why.as_str());
        }
        self.comparison(ui, path, flip, ears);
        self.controls(ui, playing, space, ears);
        let paints = self.view != View::Against || self.against.is_none();
        match self.brush.controls(ui, paints) {
            Asked::Nothing => {}
            Asked::Undo => {
                if let Some(sound) = self.brush.undo() {
                    self.sound = sound;
                    self.stale = true;
                }
            }
            Asked::Save => self.brush.save(path, &self.sound),
        }
        if self.brush.paint(ui.ctx(), &mut self.sound) {
            self.stale = true;
        }
        let width = (ui.available_width() - LABELS).max(64.0);
        let height = (width * TALL).max(LEAST_HEIGHT);
        let line = ui.text_style_height(&egui::TextStyle::Small);
        let (rect, _) = ui.allocate_exact_size(vec2(LABELS + width, height + line), Sense::hover());
        let shown = Rect::from_min_size(rect.min + vec2(LABELS, 0.0), vec2(width, height));
        let response = ui.interact(shown, ui.scope_id().with("image"), Sense::click_and_drag());
        self.handle(
            ui,
            path,
            &response,
            Axes {
                rect: shown,
                span: self.span,
            },
            playing,
            ears,
        );
        let axes = Axes {
            rect: shown,
            span: self.span,
        };
        let ppp = ui.ctx().pixels_per_point();
        let size = [width, height].map(|side| (side * ppp).round() as u32);
        let size = [0, 1].map(|axis| size[axis].clamp(1, MOST[axis]));
        self.redraw(ui.ctx(), path, size);
        let playing = ears.listening();
        if playing.is_some() {
            ui.ctx().request_repaint();
        }
        self.paint(ui, rect, axes, playing, response.hover_pos());
        self.readout(ui, axes, response.hover_pos());
        ui.add_space(6.0);
        match (self.view, &self.drawn.compared) {
            (View::Difference, Some(compared)) => {
                if let Some(region) = differences(ui, compared) {
                    self.span = self.within(SoundSpan {
                        seconds: region.seconds,
                        hz: region.hz,
                    });
                }
            }
            (view, _) => measured(ui, self.drawn.image(view)),
        }
    }

    /// While comparing: which to show, and Stop comparing; or why the last sound couldn't be
    /// compared. F flips between the two sounds.
    fn comparison(&mut self, ui: &mut egui::Ui, path: &Path, flip: bool, ears: &mut dyn Ears) {
        if let Some(why) = &self.unmatched {
            ui.colored_label(ui.visuals().error_fg_color, why.as_str());
        }
        let Some(against) = &self.against else {
            return;
        };
        let before = self.view;
        if flip {
            self.view = match self.view {
                View::Sound => View::Against,
                View::Against | View::Difference => View::Sound,
            };
        }
        let mut stop = false;
        ui.horizontal(|ui| {
            let tip = "F flips between the two sounds";
            for (view, label) in [
                (View::Sound, name(path)),
                (View::Against, name(&against.path)),
                (View::Difference, "Difference".to_owned()),
            ] {
                ui.selectable_value(&mut self.view, view, label)
                    .on_hover_text(tip);
            }
            ui.separator();
            stop = ui.button("Stop comparing").clicked();
        });
        if stop {
            let whole = self.span == self.whole();
            self.against = None;
            self.view = View::Sound;
            self.span = if whole {
                self.whole()
            } else {
                self.within(self.span)
            };
        }
        // What plays is the sound shown.
        if self.view != before && ears.listening().is_some() {
            ears.stop_listening();
        }
    }

    /// Play or Stop, Loop, and what's selected, with buttons to zoom to it and to reset the zoom.
    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        playing: Option<f64>,
        space: bool,
        ears: &mut dyn Ears,
    ) {
        ui.horizontal(|ui| {
            let label = if playing.is_some() { "Stop" } else { "Play" };
            let tip = "Space: plays the selection, else from the marker or the left edge";
            if ui.button(label).on_hover_text(tip).clicked() || space {
                if playing.is_some() {
                    ears.stop_listening();
                } else {
                    self.play(ears);
                }
            }
            let tip = "Plays it over and over, from the next play";
            ui.checkbox(&mut self.looping, "Loop").on_hover_text(tip);
            if let Some(lines) = self.lines.as_mut().filter(|lines| lines.any()) {
                let tip =
                    "Draws the sound file's tones and bands of noise. Drag one to edit the file";
                ui.checkbox(&mut lines.shown, "Lines").on_hover_text(tip);
            }
            ui.separator();
            match (self.selection, self.marker) {
                (Some([from, to]), _) => {
                    let digits = digits(to - from) + 1;
                    ui.label(format!(
                        "{from:.digits$} s to {to:.digits$} s ({:.digits$} s)",
                        to - from
                    ));
                    if ui.button("Zoom to it").clicked() {
                        self.span = self.kept_in_time([from, to]);
                    }
                    if ui.button("Clear").clicked() {
                        self.selection = None;
                    }
                }
                (None, Some(at)) => {
                    let digits = digits(self.span.seconds[1] - self.span.seconds[0]) + 2;
                    ui.label(format!("From {at:.digits$} s"));
                }
                (None, None) => {
                    ui.weak("Drag to select, click to mark");
                }
            }
            let whole = self.whole();
            if ui
                .add_enabled(self.span != whole, egui::Button::new("Reset zoom"))
                .on_hover_text("Shows the whole sound. A double click on it does too")
                .clicked()
            {
                self.span = whole;
            }
        });
    }

    /// Plays the selection, else from the marker or the left edge to the end.
    fn play(&self, ears: &mut dyn Ears) {
        let seconds = self.selection.unwrap_or_else(|| {
            let from = self.marker.unwrap_or(self.span.seconds[0]);
            [from, self.heard().seconds()]
        });
        ears.listen(self.heard(), seconds, self.looping);
    }

    /// Whether a sound file's lines show: unless hidden, or the other sound shows.
    fn shows_lines(&self) -> bool {
        let ours = self.view != View::Against || self.against.is_none();
        ours && self.lines.as_ref().is_some_and(|lines| lines.shown)
    }

    /// Drags a sound file's lines from the image's input. Says whether the input was theirs.
    fn drag_lines(
        &mut self,
        ui: &egui::Ui,
        path: &Path,
        response: &egui::Response,
        axes: Axes,
    ) -> bool {
        let shown = self.shows_lines();
        let Some(lines) = self.lines.as_mut().filter(|_| shown) else {
            return false;
        };
        if let Some(pointer) = response.hover_pos()
            && let Some(handle) = lines.under(axes, pointer)
        {
            ui.ctx().set_cursor_icon(lines.cursor(handle));
        }
        if response.drag_started() {
            let origin = ui.input(|input| input.pointer.press_origin());
            if !origin.is_some_and(|origin| lines.grab(axes, origin)) {
                return false;
            }
        }
        if !lines.holding() {
            return false;
        }
        if let Some(pointer) = response.interact_pointer_pos() {
            lines.drag(axes, pointer);
        }
        if response.drag_stopped() || !response.dragged() {
            match lines.let_go() {
                Ok(true) => self.read_again(path),
                Ok(false) => {}
                Err(why) => {
                    let shown = path.display();
                    warn!(code = codes::EDITOR_SOUND_FILE.as_str(), path = %shown, "{why}");
                    self.unsaved = Some(why);
                }
            }
        }
        true
    }

    /// Zooms, pans, marks and selects from the image's input, or drags a sound file's lines.
    fn handle(
        &mut self,
        ui: &egui::Ui,
        path: &Path,
        response: &egui::Response,
        axes: Axes,
        playing: Option<f64>,
        ears: &mut dyn Ears,
    ) {
        let length = self.whole().seconds[1];
        let at = |x: f32| axes.seconds(x).clamp(0.0, length);
        if let Some(pointer) = response.hover_pos() {
            let (zoom, scroll, alt) = ui.input(|input| {
                (
                    input.zoom_delta(),
                    input.smooth_scroll_delta,
                    input.modifiers.alt,
                )
            });
            if zoom != 1.0 && alt {
                self.zoom_pitch(zoom, axes.hz(pointer.y));
            } else if zoom != 1.0 {
                self.zoom_time(f64::from(zoom), axes.seconds(pointer.x));
            }
            if scroll != egui::Vec2::ZERO {
                let late = -f64::from(scroll.x / axes.rect.width()) * axes.length();
                let [from, to] = self.span.seconds.map(|seconds| seconds + late);
                self.span = self.kept_in_time([from, to]);
                let up = scroll.y / axes.rect.height() * axes.octaves();
                self.span = self.kept_in_pitch(self.span.hz.map(|hz| hz * powf(2.0, up)));
            }
        }
        if response.drag_started() {
            self.unsaved = None;
        }
        if self.brush.handle(ui, response, axes) || self.drag_lines(ui, path, response, axes) {
            return;
        }
        if response.drag_started() {
            let origin = ui.input(|input| input.pointer.press_origin());
            self.held = origin.map(|origin| at(origin.x));
        }
        if response.dragged()
            && let (Some(from), Some(pointer)) = (self.held, response.interact_pointer_pos())
        {
            let to = at(pointer.x);
            self.selection = (to != from).then_some([from.min(to), from.max(to)]);
        }
        if response.drag_stopped() {
            self.held = None;
        }
        if response.double_clicked() {
            self.span = self.whole();
        } else if response.clicked()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            self.marker = Some(at(pointer.x));
            self.selection = None;
            if playing.is_some() {
                self.play(ears);
            }
        }
    }

    /// Zooms time by `by` about `about` seconds, which stays where it shows.
    fn zoom_time(&mut self, by: f64, about: f64) {
        let [from, to] = self.span.seconds;
        let shortest = SHORTEST / f64::from(self.sound.rate());
        let length = ((to - from) / by).clamp(shortest, self.whole().seconds[1].max(shortest));
        let start = about - (about - from) * length / (to - from);
        self.span = self.kept_in_time([start, start + length]);
    }

    /// Zooms frequency by `by` about `about` Hz, which stays where it shows.
    fn zoom_pitch(&mut self, by: f32, about: f32) {
        let [low, high] = self.span.hz;
        let whole = self.whole().hz;
        let octaves = log2f(high / low);
        let most = log2f(whole[1] / whole[0]);
        let zoomed = (octaves / by).clamp(FEWEST_OCTAVES.min(most), most);
        let below = log2f(about / low) / octaves * zoomed;
        let low = about / powf(2.0, below);
        self.span = self.kept_in_pitch([low, low * powf(2.0, zoomed)]);
    }

    /// The span shown from and to `seconds`, moved within the sound but as long.
    fn kept_in_time(&self, [from, to]: [f64; 2]) -> SoundSpan {
        let end = self.whole().seconds[1];
        let length = (to - from).min(end);
        let from = from.clamp(0.0, (end - length).max(0.0));
        self.within(SoundSpan {
            seconds: [from, from + length],
            hz: self.span.hz,
        })
    }

    /// The span shown from and to `hz`, moved within the sound's frequencies but as many octaves.
    fn kept_in_pitch(&self, [low, high]: [f32; 2]) -> SoundSpan {
        let whole = self.whole().hz;
        let octaves = log2f(high / low).min(log2f(whole[1] / whole[0]));
        let most = whole[1] / powf(2.0, octaves);
        let low = low.clamp(whole[0], most.max(whole[0]));
        self.within(SoundSpan {
            seconds: self.span.seconds,
            hz: [low, low * powf(2.0, octaves)],
        })
    }

    /// Takes the picture drawn again, or starts drawing it again for what's shown at `size`, of
    /// the sound or of both compared.
    fn redraw(&mut self, ctx: &egui::Context, path: &Path, size: [u32; 2]) {
        if let Some(drawing) = &self.redrawing {
            match drawing.try_recv() {
                Ok(picture) => self.drawn = Drawn::new(ctx, path, picture),
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint();
                    return;
                }
                // Its thread panicked, and the next frame tries again.
                Err(TryRecvError::Disconnected) => {}
            }
            self.redrawing = None;
        }
        let image = &self.drawn.images[0];
        let compared = self.drawn.compared.is_some();
        let current = image.span == self.span && image.size == size && !self.stale;
        if current && compared == self.against.is_some() {
            return;
        }
        self.stale = false;
        let (send, drawn) = mpsc::channel();
        let (sound, span) = (self.sound.clone(), self.span);
        let against = self.against.as_ref().map(|against| against.sound.clone());
        crate::spawn_named("gg-ed-snd-draw", move || {
            let picture = match against {
                Some(against) => Picture::Two(Box::new(sound.compare(&against, size, span))),
                None => Picture::One(sound.draw(size, span)),
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the panel may have moved on, and then nothing waits for the picture"
            )]
            let _ = send.send(picture);
        });
        self.redrawing = Some(drawn);
        ctx.request_repaint();
    }

    /// The image where its span shows, the selection, the marker, what plays and the cursor's
    /// lines, with the axes' labels round it.
    fn paint(
        &self,
        ui: &egui::Ui,
        rect: Rect,
        axes: Axes,
        playing: Option<f64>,
        hovered: Option<Pos2>,
    ) {
        let shown = axes.rect;
        let painter = ui.painter_at(shown);
        painter.rect_filled(shown, 0.0, Color32::BLACK);
        let drawn = &self.drawn.images[0].span;
        let placed = Rect::from_min_max(
            pos2(axes.x(drawn.seconds[0]), axes.y(drawn.hz[1])),
            pos2(axes.x(drawn.seconds[1]), axes.y(drawn.hz[0])),
        );
        let whole = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        let texture = self.drawn.texture(self.view).id();
        painter.image(texture, placed, whole, Color32::WHITE);
        if let Some(lines) = self.lines.as_ref().filter(|_| self.shows_lines()) {
            lines.paint(&painter, axes, hovered);
        }
        self.brush.draw(&painter, axes, hovered);
        let across = |seconds: f64, color: Color32| {
            let x = axes.x(seconds);
            painter.line_segment(
                [pos2(x, shown.min.y), pos2(x, shown.max.y)],
                Stroke::new(1.0, color),
            );
        };
        if let Some([from, to]) = self.selection {
            let band = Rect::from_x_y_ranges(axes.x(from)..=axes.x(to), shown.y_range());
            painter.rect_filled(band, 0.0, SELECTED);
            across(from, MARKER);
            across(to, MARKER);
        } else if let Some(at) = self.marker {
            across(at, MARKER);
        }
        if let Some(at) = playing {
            across(at, PLAYHEAD);
        }
        if let Some(pointer) = hovered {
            let faint = Color32::from_white_alpha(60);
            across(axes.seconds(pointer.x), faint);
            painter.line_segment(
                [pos2(shown.min.x, pointer.y), pos2(shown.max.x, pointer.y)],
                Stroke::new(1.0, faint),
            );
        }
        let painter = ui.painter_at(rect);
        let color = ui.visuals().weak_text_color();
        let line = ui.text_style_height(&egui::TextStyle::Small);
        let font = FontId::proportional(line * 0.9);
        for (hz, label) in pitch_ticks(axes, line * 2.0) {
            let y = axes.y(hz);
            let at = pos2(shown.min.x - 4.0, y);
            painter.text(at, Align2::RIGHT_CENTER, label, font.clone(), color);
            let tick = [at + vec2(2.0, 0.0), pos2(shown.min.x, y)];
            painter.line_segment(tick, Stroke::new(1.0, color));
        }
        let (step, times) = time_ticks(axes, 70.0);
        let digits = digits(step);
        for seconds in times {
            let x = axes.x(seconds);
            let label = format!("{seconds:.digits$} s");
            painter.text(
                pos2(x, shown.max.y + 1.0),
                Align2::CENTER_TOP,
                label,
                font.clone(),
                color,
            );
        }
    }

    /// The time, frequency and level under the cursor, or how to read them.
    fn readout(&self, ui: &mut egui::Ui, axes: Axes, hovered: Option<Pos2>) {
        let Some(pointer) = hovered else {
            ui.weak("Point at the image for its time, frequency and level");
            return;
        };
        let (seconds, hz) = (axes.seconds(pointer.x), axes.hz(pointer.y));
        let digits = digits(axes.length()) + 2;
        let said = |level: Option<f32>| match level {
            Some(db) if db > SoundFacts::FLOOR_DB => format!("{db:.1} dBFS"),
            Some(_) => "silent".to_owned(),
            None => "drawing".to_owned(),
        };
        let compared = self.drawn.images.len() > 1;
        let level = match self.view {
            View::Difference if compared => {
                let [ours, theirs] = [0, 1].map(|at| self.level(at, seconds, hz));
                let difference = ours.zip(theirs).map_or(String::new(), |(ours, theirs)| {
                    format!(": {:+.1} dB", ours.max(QUIETEST) - theirs.max(QUIETEST))
                });
                format!("{} against {}{difference}", said(ours), said(theirs))
            }
            View::Against if compared => said(self.level(1, seconds, hz)),
            _ => said(self.level(0, seconds, hz)),
        };
        ui.label(format!("{seconds:.digits$} s   {}   {level}", hertz(hz)));
    }

    /// The level image `at` of the picture drawn shows at `seconds` and `hz`, if it shows them.
    fn level(&self, at: usize, seconds: f64, hz: f32) -> Option<f32> {
        let image = &self.drawn.images[at];
        let drawn = Axes {
            rect: Rect::from_min_size(Pos2::ZERO, vec2(image.size[0] as f32, image.size[1] as f32)),
            span: image.span,
        };
        let [x, y] = [drawn.x(seconds), drawn.y(hz)];
        let inside =
            (0.0..image.size[0] as f32).contains(&x) && (0.0..image.size[1] as f32).contains(&y);
        if !inside {
            return None;
        }
        let at = y as usize * image.size[0] as usize + x as usize;
        image.levels.get(at).copied()
    }
}

/// A file in `folder` named `stem` with `.wav`, or with `-2`, `-3` and on after `stem` if that's
/// taken.
fn unused(folder: &Path, stem: &str) -> PathBuf {
    let path = folder.join(format!("{stem}.wav"));
    if !path.exists() {
        return path;
    }
    (2..)
        .map(|count| folder.join(format!("{stem}-{count}.wav")))
        .find(|path| !path.exists())
        .unwrap_or(path)
}

/// Reads and decodes the sound at `path`, and draws it whole, or says why it can't.
fn decode(path: &Path) -> Result<(DecodedSound, SoundImage), String> {
    let sound = read_sound(path)?;
    let image = sound.draw(FIRST, sound.whole());
    Ok((sound, image))
}

/// Reads and decodes the sound at `path`, or says why it can't.
fn read_sound(path: &Path) -> Result<DecodedSound, String> {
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
    DecodedSound::decode(path, bytes).map_err(|error| error.to_string())
}

/// Round values from `from` to `to`, at least `least` apart: steps of 1, 2 or 5 times a power of
/// 10. Gives the step and the values.
fn round_steps(from: f64, to: f64, least: f64) -> (f64, Vec<f64>) {
    let power = pow(10.0, floor(log10(least.max(f64::MIN_POSITIVE))));
    let step = [1.0, 2.0, 5.0, 10.0]
        .map(|times| times * power)
        .into_iter()
        .find(|&step| step >= least)
        .unwrap_or(10.0 * power);
    let first = (from / step).ceil() as i64;
    let last = (to / step).floor() as i64;
    let values = (first..=last).map(|at| at as f64 * step).collect();
    (step, values)
}

/// The times labeled below the image, at least `apart` points apart, and their step.
fn time_ticks(axes: Axes, apart: f32) -> (f64, Vec<f64>) {
    let least = axes.length() * f64::from(apart / axes.rect.width());
    round_steps(axes.span.seconds[0], axes.span.seconds[1], least)
}

/// The frequencies labeled beside the image, at least `apart` points apart, with their labels.
///
/// Over two octaves or more, 1, 2 and 5 times powers of 10, or fewer of them where they crowd;
/// over fewer, round steps in Hz.
fn pitch_ticks(axes: Axes, apart: f32) -> Vec<(f32, String)> {
    let [low, high] = axes.span.hz;
    if axes.octaves() < 2.0 {
        let least = f64::from(high - low) * f64::from(apart / axes.rect.height());
        let (_, values) = round_steps(f64::from(low), f64::from(high), least);
        return (values.into_iter())
            .map(|hz| (hz as f32, hertz(hz as f32)))
            .collect();
    }
    let decades = |times: &[f32]| -> Vec<f32> {
        let first = floor(log10(f64::from(low))) as i32;
        let last = log10(f64::from(high)).ceil() as i32;
        (first..=last)
            .flat_map(|power| {
                times
                    .iter()
                    .map(move |&times| times * powf(10.0, power as f32))
            })
            .filter(|hz| (low..=high).contains(hz))
            .collect()
    };
    let spaced = |values: &[f32]| {
        (values.windows(2)).all(|pair| (axes.y(pair[0]) - axes.y(pair[1])).abs() >= apart)
    };
    let values = [&[1.0, 2.0, 5.0][..], &[1.0, 3.0][..], &[1.0][..]]
        .map(decades)
        .into_iter()
        .find(|values| spaced(values))
        .unwrap_or_default();
    values.into_iter().map(|hz| (hz, hertz(hz))).collect()
}

/// `hz` as a label: in Hz below 1 kHz, else in kHz, with as many digits as a round value needs.
fn hertz(hz: f32) -> String {
    let trimmed = |value: f32, digits: usize| {
        let text = format!("{value:.digits$}");
        let text = if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.')
        } else {
            &text
        };
        text.to_owned()
    };
    if hz >= 1_000.0 {
        format!("{} kHz", trimmed(hz / 1_000.0, 2))
    } else {
        format!("{} Hz", trimmed(hz, 1))
    }
}

/// The decimals that tell times `step` seconds apart: from 0 for whole seconds to 5.
fn digits(step: f64) -> usize {
    if step <= 0.0 {
        return 5;
    }
    (-floor(log10(step))).clamp(0.0, 5.0) as usize
}

/// What the image measures, a row each: what it shows and how finely, then the facts of its
/// stretch of the sound.
fn measured(ui: &mut egui::Ui, image: &SoundImage) {
    let facts = &image.facts;
    let level = |db: f32| {
        if db <= SoundFacts::FLOOR_DB {
            "silent".to_owned()
        } else {
            format!("{db:.1} dBFS")
        }
    };
    let [below, middle, above] = facts.bands.map(|share| share * 100.0);
    let [from, to] = image.span.seconds;
    let digits = digits(to - from) + 1;
    let rows = [
        (
            "Shown",
            format!(
                "{from:.digits$} s to {to:.digits$} s, {} to {}",
                hertz(facts.low_hz),
                hertz(facts.high_hz)
            ),
        ),
        (
            "Resolution",
            format!(
                "frames of {:.1} ms, {:.1} Hz apart",
                image.window * 1_000.0,
                1.0 / image.window
            ),
        ),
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

/// How two sounds differ: the distance, then the regions that differ most, each with a button to
/// zoom to it. Gives the region whose button was clicked.
fn differences<'a>(ui: &mut egui::Ui, compared: &'a Compared) -> Option<&'a SoundRegion> {
    let mut zoomed = None;
    ui.horizontal(|ui| {
        ui.weak("Distance");
        ui.label(format!("{:.1} dB a pixel", compared.distance_db))
            .on_hover_text("The mean difference in level where either sounds: 0 is the same sound");
    });
    if compared.regions.is_empty() {
        ui.weak("No region differs by 6 dB or more");
        return None;
    }
    Grid::new("gg editor spectrogram regions")
        .num_columns(5)
        .show(ui, |ui| {
            for heading in ["Where", "Level", "Share", "Loudest", ""] {
                ui.weak(heading);
            }
            ui.end_row();
            for region in &compared.regions {
                let [from, to] = region.seconds;
                let digits = digits(to - from) + 1;
                let [low, high] = region.hz.map(hertz);
                ui.label(format!(
                    "{from:.digits$} s to {to:.digits$} s, {low} to {high}"
                ));
                ui.label(format!("{:+.1} dB", region.level_db));
                ui.label(format!("{:.0}%", region.share * 100.0));
                let loudest = region.loudest_hz.map(|hz| {
                    if hz > 0.0 {
                        hertz(hz)
                    } else {
                        "silent".to_owned()
                    }
                });
                let cents = if region.cents == 0.0 {
                    String::new()
                } else {
                    format!(", {:+.0} cents", region.cents)
                };
                ui.label(format!("{} against {}{cents}", loudest[0], loudest[1]));
                if ui.button("Zoom to it").clicked() {
                    zoomed = Some(region);
                }
                ui.end_row();
            }
        });
    if compared.more > 0 {
        ui.weak(format!("{} more differ less", compared.more));
    }
    zoomed
}

#[cfg(test)]
pub(crate) mod tests {
    use std::thread;

    use gg_engine::egui::{Event, PointerButton, RawInput};

    use super::*;
    use crate::assets::tests::{Scratch, texts};

    /// How long a test waits for the window's threads before failing instead of hanging. A debug
    /// build's decoding, drawing and painting take seconds on a loaded machine.
    const DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

    /// Ears that play nothing, but keep what they were asked, and say they're playing where a
    /// test says.
    #[derive(Debug, Default)]
    pub(crate) struct Heard {
        /// Each play's seconds and whether it loops.
        pub(crate) asked: Vec<([f64; 2], bool)>,
        pub(crate) at: Option<f64>,
        pub(crate) stops: usize,
        /// What a recording records, as a WAV file's bytes, or why it can't start: none by
        /// default.
        pub(crate) taped: Option<Result<Vec<u8>, String>>,
    }

    /// A recorder that has recorded a WAV file's sound, half a second of it.
    struct Taped(Vec<u8>);

    impl Recorder for Taped {
        fn seconds(&self) -> f64 {
            0.5
        }

        fn peak_db(&mut self) -> Option<f32> {
            Some(-12.0)
        }

        fn full(&self) -> bool {
            false
        }

        fn failed(&self) -> Option<String> {
            None
        }

        fn stop(self: Box<Self>) -> DecodedSound {
            DecodedSound::decode(Path::new("taped.wav"), self.0).expect("a WAV decodes")
        }
    }

    impl Ears for Heard {
        fn listen(&mut self, _: &DecodedSound, seconds: [f64; 2], looping: bool) {
            self.asked.push((seconds, looping));
            self.at = Some(seconds[0]);
        }

        fn listening(&self) -> Option<f64> {
            self.at
        }

        fn stop_listening(&mut self) {
            self.stops += 1;
            self.at = None;
        }

        fn record(&mut self) -> Result<Box<dyn Recorder>, String> {
            match self.taped.clone() {
                Some(Ok(bytes)) => Ok(Box::new(Taped(bytes))),
                Some(Err(why)) => Err(why),
                None => Err("There's no input device to record from".to_owned()),
            }
        }
    }

    /// A WAV file of a 1 kHz square wave, 16-bit mono at 48 kHz, a tenth of a second.
    fn buzz() -> Vec<u8> {
        square(48, 4_800)
    }

    /// A WAV file of `frames` of a square wave `period` frames long, 16-bit mono at 48 kHz.
    fn square(period: usize, frames: usize) -> Vec<u8> {
        let samples: Vec<i16> = (0..frames)
            .map(|at| {
                if at % period < period / 2 {
                    8_000
                } else {
                    -8_000
                }
            })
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

    /// A window and its ears, run a frame at a time in a 900 by 700 screen.
    struct Run {
        ctx: egui::Context,
        spectrograms: Spectrograms,
        ears: Heard,
    }

    impl Run {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                spectrograms: Spectrograms::default(),
                ears: Heard::default(),
            }
        }

        /// Runs a frame with `events`, and returns the text it drew.
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Rect)> {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
                events,
                ..RawInput::default()
            };
            let (spectrograms, ears) = (&mut self.spectrograms, &mut self.ears);
            let mut output = self
                .ctx
                .run_ui(input, |ui| spectrograms.show(ui.ctx(), ears));
            output.textures_delta.clear();
            texts(&output.shapes)
        }

        /// Runs frames until `done` holds of the text drawn and no image is drawing, or panics
        /// after [`DEADLINE`].
        fn until(&mut self, done: impl Fn(&[(String, Rect)]) -> bool) -> Vec<(String, Rect)> {
            let started = std::time::Instant::now();
            loop {
                let drawn = self.frame(Vec::new());
                let drawing = self
                    .looked()
                    .is_some_and(|looked| looked.redrawing.is_some());
                if done(&drawn) && !drawing {
                    return drawn;
                }
                assert!(started.elapsed() < DEADLINE, "never done: {drawn:?}");
                thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        /// Opens the buzz and runs until it's drawn at the window's size, returning the text.
        fn buzzing(&mut self, scratch: &Scratch) -> Vec<(String, Rect)> {
            let path = scratch.0.join("buzz.wav");
            fs::write(&path, buzz()).expect("written");
            self.spectrograms.open(path);
            self.until(has("Loudest"))
        }

        fn looked(&self) -> Option<&Looked> {
            match &self.spectrograms.shown.as_ref()?.state {
                State::Looking(looked) => Some(looked),
                _ => None,
            }
        }

        fn click(&mut self, at: Pos2) {
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(at)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.drag_while(from, to, || {});
        }

        /// Drags from `from` to `to`, and does `meanwhile` before letting go.
        fn drag_while(&mut self, from: Pos2, to: Pos2, meanwhile: impl FnOnce()) {
            let button = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![button(from, true)]);
            for part in 1..=4 {
                self.frame(vec![Event::PointerMoved(from.lerp(to, part as f32 / 4.0))]);
            }
            meanwhile();
            self.frame(vec![button(to, false)]);
        }
    }

    /// Whether the text drawn holds `text` exactly.
    fn has(text: &str) -> impl Fn(&[(String, Rect)]) -> bool {
        let text = text.to_owned();
        move |drawn| drawn.iter().any(|(shown, _)| *shown == text)
    }

    /// Where `text` was drawn.
    fn find(drawn: &[(String, Rect)], text: &str) -> Rect {
        let found = drawn.iter().find(|(shown, _)| shown == text);
        found.unwrap_or_else(|| panic!("{text}: {drawn:?}")).1
    }

    /// The image's left and right edges and a row inside it, from its first and last time
    /// labels, which center on its edges below it.
    fn image(drawn: &[(String, Rect)]) -> (f32, f32, f32) {
        let [first, last] = ["0.00 s", "0.10 s"].map(|label| find(drawn, label));
        (first.center().x, last.center().x, first.min.y - 40.0)
    }

    /// Sounds are known by extension, in any case.
    #[test]
    fn sounds_are_known_by_extension() {
        for (name, sound) in [
            ("hit.wav", true),
            ("theme.OGG", true),
            ("a.flac", true),
            ("b.mp3", true),
            ("zap.Sound", true),
            ("hit.wav.meta", false),
            ("wav", false),
            ("stone.png", false),
        ] {
            assert_eq!(is_sound(Path::new(name)), sound, "{name}");
        }
    }

    /// A sound's window shows its image's axes and what it measures. One that doesn't decode says
    /// why, and closing drops it and stops its sound.
    #[test]
    fn a_window_shows_a_sounds_spectrogram_and_facts() {
        let scratch = Scratch::new("spectrogram");
        let mut run = Run::new();
        let drawn = run.buzzing(&scratch);
        for text in [
            "Spectrogram: buzz.wav",
            "Play",
            "100 Hz",
            "1 kHz",
            "10 kHz",
            "0.00 s",
            "0.10 s",
            "1008 Hz",
            "frames of 42.7 ms, 23.4 Hz apart",
        ] {
            assert!(has(text)(&drawn), "{text}: {drawn:?}");
        }
        let noise = scratch.0.join("noise.wav");
        fs::write(&noise, b"noise").expect("written");
        run.spectrograms.open(noise);
        let failed = |drawn: &[(String, Rect)]| {
            drawn
                .iter()
                .any(|(shown, _)| shown.contains("doesn't decode"))
        };
        run.until(failed);
        assert_eq!(run.ears.stops, 1, "the buzz's window was replaced");
        run.spectrograms.shown = None;
        let none = run.until(|_| true);
        assert!(none.is_empty(), "{none:?}");
    }

    /// Play plays from the left edge to the end, then shows Stop, which stops it. Space plays too,
    /// looping once Loop is on.
    #[test]
    fn play_plays_and_stop_stops() {
        let scratch = Scratch::new("spectrogram-play");
        let mut run = Run::new();
        let drawn = run.buzzing(&scratch);
        run.click(find(&drawn, "Play").center());
        assert_eq!(run.ears.asked, [([0.0, 0.1], false)]);
        let drawn = run.frame(Vec::new());
        run.click(find(&drawn, "Stop").center());
        assert_eq!((run.ears.stops, run.ears.at), (1, None));
        run.click(find(&drawn, "Loop").center());
        let (left, right, y) = image(&drawn);
        let space = Event::Key {
            key: Key::Space,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        run.frame(vec![Event::PointerMoved(pos2((left + right) / 2.0, y))]);
        run.frame(vec![space]);
        assert_eq!(run.ears.asked[1], ([0.0, 0.1], true));
    }

    /// A sound file's tones and bands draw over it. A drag moves a point or an edge, and letting
    /// go writes only that number to the file, which decodes again. A file written by something
    /// else reads again, one written during a drag keeps what was written and says so, and Lines
    /// hides them, so a drag selects.
    #[test]
    fn a_sound_files_lines_drag_and_write_it() {
        let scratch = Scratch::new("spectrogram-lines");
        fs::create_dir_all(&scratch.0).expect("made");
        let path = scratch.0.join("glide.sound");
        let text = "// A glide over a band.
Sound(seconds: 0.1, layers: [
    Tone(hz: Curve([(0, 1000), (0.1, 2000)]), level: 0.3),
    Noise(filter: Band(low: 4000, high: 8000), level: 0.05),
])";
        fs::write(&path, text).expect("written");
        let mut run = Run::new();
        run.spectrograms.open(path.clone());
        let drawn = run.until(has("Loudest"));
        let (left, right, _) = image(&drawn);
        let x = |seconds: f32| left + (right - left) * seconds / 0.1;
        let [one, two] = ["1 kHz", "2 kHz"].map(|label| find(&drawn, label).center().y);
        let y = |hz: f32| one + (two - one) * log2f(hz / 1_000.0);
        let read = || gg_engine::SoundLines::read(&fs::read_to_string(&path).expect("read"));

        run.drag(pos2(x(0.1), y(2_000.0)), pos2(x(0.08), y(1_414.0)));
        let tone = &read().tones[0];
        let point = &tone.points[1];
        let seconds = point.seconds.as_ref().expect("a time").value;
        assert!((seconds - 0.08).abs() < 0.002, "{seconds}");
        assert!(
            (point.hz.value / 1_414.0 - 1.0).abs() < 0.03,
            "{}",
            point.hz.value
        );
        let written = fs::read_to_string(&path).expect("read");
        assert!(
            written.starts_with("// A glide over a band.\nSound(seconds: 0.1"),
            "{written}"
        );
        assert!(written.contains("(0, 1000), (0.08"), "{written}");
        // Runs frames until `done` holds of the run, the sound decoded and drawn again.
        let settle = |run: &mut Run, done: &dyn Fn(&Run) -> bool| {
            let started = std::time::Instant::now();
            loop {
                run.frame(Vec::new());
                let looked = run.looked().expect("drawn");
                let drawn = looked.reading.is_none() && !looked.stale && looked.redrawing.is_none();
                if drawn && done(run) {
                    return;
                }
                assert!(started.elapsed() < DEADLINE, "never settled");
                thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        settle(&mut run, &|_| true);
        assert_eq!(run.looked().and_then(|looked| looked.selection), None);

        run.drag(pos2(x(0.05), y(8_000.0)), pos2(x(0.05), y(6_000.0)));
        let high = read().bands[0].high.value;
        assert!((high / 6_000.0 - 1.0).abs() < 0.03, "{high}");
        // An edge stays a semitone above the other.
        run.drag(pos2(x(0.05), y(4_000.0)), pos2(x(0.05), y(20_000.0)));
        let band = &read().bands[0];
        assert!(band.low.value < band.high.value, "{band:?}");

        let rewritten = text.replace("2000", "3000");
        fs::write(&path, &rewritten).expect("written");
        let lines_text = |run: &Run| {
            let lines = run.looked().and_then(|looked| looked.lines.as_ref());
            lines.map(|lines| lines.text().to_owned())
        };
        settle(&mut run, &|run| {
            lines_text(run).as_deref() == Some(rewritten.as_str())
        });

        let fitted = rewritten.replace("3000", "2500");
        let (from, to) = (pos2(x(0.05), y(8_000.0)), pos2(x(0.05), y(6_000.0)));
        run.drag_while(from, to, || fs::write(&path, &fitted).expect("written"));
        assert_eq!(fs::read_to_string(&path).expect("read"), fitted);
        settle(&mut run, &|run| {
            lines_text(run).as_deref() == Some(fitted.as_str())
        });
        let lost = "glide.sound changed during the drag, so the drag wasn't saved";
        assert!(has(lost)(&run.frame(Vec::new())));

        let lines = find(&run.frame(Vec::new()), "Lines").center();
        run.click(lines);
        run.drag(pos2(x(0.0), y(1_000.0)), pos2(x(0.05), y(1_000.0)));
        assert!(run.looked().and_then(|looked| looked.selection).is_some());
        assert_eq!(fs::read_to_string(&path).expect("read"), fitted);
        assert!(!has(lost)(&run.frame(Vec::new())), "until the next drag");
    }

    /// Runs frames until the brush has painted and the sound is drawn again.
    fn painted(run: &mut Run) {
        let started = std::time::Instant::now();
        loop {
            run.frame(Vec::new());
            let looked = run.looked().expect("drawn");
            if !looked.brush.busy() && !looked.stale && looked.redrawing.is_none() {
                return;
            }
            assert!(started.elapsed() < DEADLINE, "never painted");
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Paint paints a drag over the sound, which plays as painted; Save as WAV writes it beside
    /// its file, and Undo paint takes it back. Select selects again.
    #[test]
    fn a_brush_paints_the_sound() {
        let scratch = Scratch::new("spectrogram-paint");
        let mut run = Run::new();
        let drawn = run.buzzing(&scratch);
        let (left, right, _) = image(&drawn);
        let [one, two] = ["1 kHz", "2 kHz"].map(|label| find(&drawn, label).center().y);
        let wav = |run: &Run| run.looked().expect("drawn").sound.wav();
        let buzz = wav(&run);
        run.click(find(&drawn, "Paint").center());
        let drawn = run.frame(Vec::new());
        assert!(has("Size")(&drawn) && has("Level")(&drawn), "{drawn:?}");
        // Clicks the button labeled `label` as last drawn.
        let button = |run: &mut Run, label: &str| {
            let at = find(&run.frame(Vec::new()), label).center();
            run.click(at);
        };
        run.drag(pos2(left + 20.0, two), pos2(right - 20.0, two));
        painted(&mut run);
        let painted_buzz = wav(&run);
        assert_eq!(painted_buzz.len(), buzz.len());
        assert_ne!(painted_buzz, buzz);
        assert_eq!(run.looked().and_then(|looked| looked.selection), None);

        button(&mut run, "Save as WAV");
        let path = brush::painted_path(&scratch.0.join("buzz.wav"));
        assert_eq!(fs::read(&path).expect("saved"), painted_buzz);
        run.until(has("Saved as buzz-painted.wav"));

        button(&mut run, "Undo paint");
        painted(&mut run);
        assert_eq!(wav(&run), buzz);
        button(&mut run, "Select");
        run.drag(pos2(left + 20.0, one), pos2(right - 20.0, one));
        assert!(run.looked().and_then(|looked| looked.selection).is_some());
    }

    /// Record writes what it recorded into its folder and shows its spectrogram, beside an earlier
    /// recording. One that can't start says why, and one stopped before any sound came writes
    /// nothing and says so.
    #[test]
    fn a_recording_is_saved_and_shown() {
        let scratch = Scratch::new("spectrogram-record");
        fs::write(scratch.0.join("recording.wav"), buzz()).expect("written");
        let mut run = Run::new();
        run.ears.taped = Some(Ok(buzz()));
        run.spectrograms.record(scratch.0.clone(), &mut run.ears);
        assert_eq!(run.spectrograms.recording(), Some(scratch.0.as_path()));
        let drawn = run.until(has("Recording: 0.5 s"));
        run.click(find(&drawn, "Stop and save").center());
        let saved = scratch.0.join("recording-2.wav");
        assert_eq!(
            fs::read(&saved).expect("saved").len(),
            buzz().len() + 4_800 * 2
        );
        assert_eq!(run.spectrograms.recording(), None);
        assert_eq!(run.spectrograms.shown(), Some(saved.as_path()));
        run.until(has("Loudest"));

        run.ears.taped = None;
        run.spectrograms.record(scratch.0.clone(), &mut run.ears);
        run.until(has("There's no input device to record from"));

        run.spectrograms.recording = None;
        run.ears.taped = Some(Ok(square(48, 0)));
        run.spectrograms.record(scratch.0.clone(), &mut run.ears);
        let drawn = run.until(has("Stop and save"));
        run.click(find(&drawn, "Stop and save").center());
        run.until(has(
            "Nothing was recorded: no sound came from the microphone",
        ));
        assert!(!scratch.0.join("recording-3.wav").exists());
        assert_eq!(run.spectrograms.shown(), Some(saved.as_path()));
    }

    /// A drag selects a stretch, which Play plays; a click marks where to play from instead, and
    /// while playing plays from there. The cursor's time, frequency and level show below.
    #[test]
    fn a_drag_selects_and_a_click_marks() {
        let scratch = Scratch::new("spectrogram-select");
        let mut run = Run::new();
        let drawn = run.buzzing(&scratch);
        let (left, right, y) = image(&drawn);
        let x = |seconds: f32| left + (right - left) * seconds / 0.1;
        run.drag(pos2(x(0.02), y), pos2(x(0.06), y));
        let [from, to] = run
            .looked()
            .and_then(|looked| looked.selection)
            .expect("selected");
        assert!(
            (from - 0.02).abs() < 0.001 && (to - 0.06).abs() < 0.001,
            "{from} {to}"
        );
        let drawn = run.frame(Vec::new());
        assert!(
            drawn
                .iter()
                .any(|(text, _)| text.starts_with("0.020 s to 0.060 s")),
            "{drawn:?}"
        );
        run.click(find(&drawn, "Play").center());
        assert_eq!(run.ears.asked, [([from, to], false)]);
        run.click(pos2(x(0.05), y));
        let looked = run.looked().expect("drawn");
        assert_eq!(looked.selection, None);
        let marker = looked.marker.expect("marked");
        assert!((marker - 0.05).abs() < 0.001, "{marker}");
        assert_eq!(run.ears.asked[1], ([marker, 0.1], false), "played from it");
        let kilohertz = find(&drawn, "1 kHz").center().y;
        let drawn = run.frame(vec![Event::PointerMoved(pos2(x(0.03), kilohertz))]);
        let readout = drawn.iter().find(|(text, _)| text.ends_with("dBFS"));
        let (readout, _) = readout.unwrap_or_else(|| panic!("{drawn:?}"));
        assert!(
            readout.starts_with("0.030") && readout.contains("Hz"),
            "{readout}"
        );
    }

    /// A pinch or Cmd+scroll zooms time about the cursor, which stays where it shows; with
    /// Option, frequency. Scrolling pans, within the sound, and a double click shows it whole
    /// again, drawn again for what's shown.
    #[test]
    fn zooming_and_panning_keep_within_the_sound() {
        let scratch = Scratch::new("spectrogram-zoom");
        let mut run = Run::new();
        let drawn = run.buzzing(&scratch);
        let (left, right, y) = image(&drawn);
        let at = pos2(left + (right - left) * 0.25, y);
        run.frame(vec![Event::PointerMoved(at)]);
        run.frame(vec![Event::Zoom(4.0)]);
        let span = run.looked().expect("drawn").span;
        let [from, to] = span.seconds;
        assert!((to - from - 0.025).abs() < 1e-9, "{span:?}");
        // The cursor was a quarter across, at 0.025 s as the labels place it, and still is.
        assert!((from + (to - from) * 0.25 - 0.025).abs() < 1e-4, "{span:?}");
        let whole = run.looked().expect("drawn").sound.whole();
        assert_eq!(span.hz, whole.hz);
        run.frame(vec![
            Event::ModifiersChanged(Modifiers::ALT),
            Event::Zoom(2.0),
        ]);
        run.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        let hz = run.looked().expect("drawn").span.hz;
        let octaves = log2f(hz[1] / hz[0]);
        assert!(
            (octaves * 2.0 - log2f(whole.hz[1] / whole.hz[0])).abs() < 1e-3,
            "{hz:?}"
        );
        // Far left: the span stops at the sound's start, as long as it was. egui smooths the
        // wheel over frames.
        run.frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(4_000.0, 0.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        }]);
        for _ in 0..120 {
            if run.looked().expect("drawn").span.seconds[0] == 0.0 {
                break;
            }
            run.frame(Vec::new());
        }
        run.until(|_| true);
        let span = run.looked().expect("drawn").span;
        assert_eq!(span.seconds[0], 0.0);
        assert!((span.seconds[1] - 0.025).abs() < 1e-9, "{span:?}");
        let drawn = run.looked().expect("drawn").drawn.images[0].span;
        assert_eq!(drawn, span, "drawn again for what's shown");
        run.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false, true, false] {
            run.frame(vec![Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        assert_eq!(run.looked().expect("drawn").span, whole);
    }

    /// Compared with another sound, the window shows where they differ over both's length, and
    /// names the regions. F flips between the sounds, Play plays the one shown, a region's button
    /// zooms to it, and Stop comparing shows the sound alone.
    #[test]
    fn a_comparison_flips_between_the_sounds() {
        let scratch = Scratch::new("spectrogram-compare");
        let mut run = Run::new();
        run.buzzing(&scratch);
        let hum = scratch.0.join("hum.wav");
        // 250 Hz, a fifth of a second.
        fs::write(&hum, square(192, 9_600)).expect("written");
        run.spectrograms.compare(hum);
        let drawn = run.until(has("Distance"));
        for text in [
            "Spectrogram: buzz.wav against hum.wav",
            "buzz.wav",
            "hum.wav",
            "Difference",
            "Stop comparing",
            "Zoom to it",
        ] {
            assert!(has(text)(&drawn), "{text}: {drawn:?}");
        }
        let looked = run.looked().expect("drawn");
        assert_eq!(
            (looked.view, looked.span.seconds),
            (View::Difference, [0.0, 0.2])
        );
        let compared = looked.drawn.compared.as_ref().expect("compared");
        assert!(compared.distance_db > 1.0, "{compared:?}");
        let f = Event::Key {
            key: Key::F,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        run.frame(vec![Event::PointerMoved(find(&drawn, "Distance").center())]);
        run.frame(vec![f.clone()]);
        assert_eq!(run.looked().expect("drawn").view, View::Sound);
        run.frame(vec![f]);
        assert_eq!(run.looked().expect("drawn").view, View::Against);
        let drawn = run.frame(Vec::new());
        run.click(find(&drawn, "Play").center());
        assert_eq!(run.ears.asked, [([0.0, 0.2], false)], "the hum plays");
        run.click(find(&drawn, "Difference").center());
        assert_eq!(run.ears.stops, 1, "what played isn't shown");
        let drawn = run.until(has("Zoom to it"));
        run.click(find(&drawn, "Zoom to it").center());
        let looked = run.looked().expect("drawn");
        assert_ne!(looked.span, looked.whole());
        let drawn = run.frame(Vec::new());
        run.click(find(&drawn, "Stop comparing").center());
        let looked = run.looked().expect("drawn");
        assert!(looked.against.is_none() && looked.view == View::Sound);
        assert!(looked.span.seconds[1] <= 0.1, "{:?}", looked.span);
        let drawn = run.until(has("Loudest"));
        assert!(has("Spectrogram: buzz.wav")(&drawn), "{drawn:?}");
    }

    /// Round steps are 1, 2 or 5 times a power of 10, and labels say Hz or kHz as round values
    /// need.
    #[test]
    fn steps_and_labels_are_round() {
        let (step, values) = round_steps(0.0, 0.1, 0.011);
        let shown: Vec<String> = values.iter().map(|value| format!("{value:.2}")).collect();
        assert_eq!(
            (step, shown.join(" ")),
            (0.02, "0.00 0.02 0.04 0.06 0.08 0.10".to_owned())
        );
        assert_eq!(round_steps(0.31, 1.0, 0.3).1, vec![0.5, 1.0]);
        assert_eq!(
            round_steps(985.0, 1_050.0, 20.0).1,
            vec![1_000.0, 1_020.0, 1_040.0]
        );
        for (hz, label) in [
            (440.0, "440 Hz"),
            (23.4375, "23.4 Hz"),
            (1_000.0, "1 kHz"),
            (1_070.0, "1.07 kHz"),
            (20_000.0, "20 kHz"),
        ] {
            assert_eq!(hertz(hz), label);
        }
        assert_eq!([1.0, 0.02, 0.0005, 30.0].map(digits), [0, 2, 4, 0]);
    }

    /// Out-of-bounds coordinates return `None` without overflowing the image's index math.
    #[test]
    fn levels_outside_the_drawn_image_return_none() {
        let scratch = Scratch::new("level-bounds");
        let mut run = Run::new();
        let _ = run.buzzing(&scratch);
        let looked = run.looked().expect("drawn");
        assert!(looked.level(0, 0.02, 440.0).is_some());
        for (seconds, hz) in [
            (-1.0, 440.0),
            (1e30, 440.0),
            (0.02, -10.0),
            (0.02, 1e30),
            (f64::INFINITY, f32::INFINITY),
            (f64::NAN, f32::NAN),
        ] {
            assert_eq!(looked.level(0, seconds, hz), None, "{seconds}, {hz}");
        }
    }
}
