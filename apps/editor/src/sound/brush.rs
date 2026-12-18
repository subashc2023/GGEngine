//! Painting a sound's spectrogram with a brush, which gg-engine makes sound by Griffin-Lim
//! ([`DecodedSound::painted`]).
//!
//! - Paint raises what's under the brush to its level; Erase lowers it to silence. Select drags
//!   to select and click to mark, as without a brush.
//! - A drag paints a stroke, and a click a dot. The brush's size is in points on screen, so a
//!   stroke paints finer zoomed in. Letting go paints it on a thread, and strokes made meanwhile
//!   wait their turn.
//! - Undo paint takes back the last stroke painted. Save as WAV writes the sound as painted beside
//!   its file, as `<name>-painted.wav`, never over it.
//! - Painting changes the sound shown, not its file. A sound file written meanwhile, by a drag of
//!   its lines or anything else, is read again, and the painting is lost.

use std::mem;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use gg_engine::egui::{self, Color32, Painter, Pos2, Shape, Stroke, vec2};
use gg_engine::{DecodedSound, SoundBrush, SoundStroke};
use tracing::warn;

use super::{Axes, unused};
use crate::codes;

/// The brush's least and most radius, in points, and its first.
const SIZES: [f32; 2] = [2.0, 80.0];
const FIRST_SIZE: f32 = 12.0;

/// The level Paint paints first, in dBFS.
const FIRST_LEVEL: f32 = -24.0;

/// The most strokes Undo paint takes back.
const MOST_UNDONE: usize = 32;

/// How far the pointer moves before a stroke takes another point, in points.
const STEP: f32 = 2.0;

/// The colors strokes waiting to be painted draw in, and the brush's outline.
const PAINTED: Color32 = Color32::from_rgba_premultiplied(90, 90, 90, 90);
const ERASED: Color32 = Color32::from_rgba_premultiplied(0, 50, 90, 110);
const OUTLINE: Color32 = Color32::from_rgb(220, 220, 220);

/// What the image's drags do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tool {
    #[default]
    Select,
    Paint,
    Erase,
}

/// What the brush's controls asked of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Nothing,
    Undo,
    Save,
}

/// A brush, its strokes, and the sounds they were painted over.
pub(super) struct Brush {
    pub(super) tool: Tool,
    /// Its radius on screen, in points.
    size: f32,
    level_db: f32,
    /// The stroke being drawn, with its last point on screen.
    drawing: Option<(SoundStroke, Pos2)>,
    /// Strokes made and not yet painted, in order.
    waiting: Vec<SoundStroke>,
    /// The strokes painting on a thread, and the sound they make.
    painting: Option<(Vec<SoundStroke>, Receiver<DecodedSound>)>,
    /// The sound before each stroke painted, the last the latest.
    undo: Vec<DecodedSound>,
    /// Whether the sound shown is painted and not saved.
    unsaved: bool,
    /// The file the sound was last saved as, or why it couldn't be.
    saved: Option<Result<PathBuf, String>>,
}

impl Default for Brush {
    fn default() -> Self {
        Self {
            tool: Tool::Select,
            size: FIRST_SIZE,
            level_db: FIRST_LEVEL,
            drawing: None,
            waiting: Vec::new(),
            painting: None,
            undo: Vec::new(),
            unsaved: false,
            saved: None,
        }
    }
}

impl Brush {
    /// Whether drags paint.
    pub(super) fn active(&self) -> bool {
        self.tool != Tool::Select
    }

    /// Whether strokes wait or paint.
    pub(super) fn busy(&self) -> bool {
        !self.waiting.is_empty() || self.painting.is_some() || self.drawing.is_some()
    }

    /// Drops the strokes and what Undo paint would take back, as the sound's file is read again.
    pub(super) fn forget(&mut self) {
        let tool = self.tool;
        let (size, level_db) = (self.size, self.level_db);
        *self = Self {
            tool,
            size,
            level_db,
            ..Self::default()
        };
    }

    /// The tools, the brush's size and level, Undo paint and Save as WAV, with whether strokes are
    /// painting and where the sound was saved. `paints` says whether the sound shown may be
    /// painted: not the one it's compared with.
    pub(super) fn controls(&mut self, ui: &mut egui::Ui, paints: bool) -> Asked {
        let mut asked = Asked::Nothing;
        ui.horizontal(|ui| {
            ui.add_enabled_ui(paints, |ui| {
                for (tool, label, tip) in [
                    (Tool::Select, "Select", "Drags select, and a click marks"),
                    (
                        Tool::Paint,
                        "Paint",
                        "Drags paint the level set, and a click a dot",
                    ),
                    (
                        Tool::Erase,
                        "Erase",
                        "Drags erase to silence, and a click a dot",
                    ),
                ] {
                    ui.selectable_value(&mut self.tool, tool, label)
                        .on_hover_text(tip);
                }
            });
            if !paints {
                self.tool = Tool::Select;
            }
            if self.active() {
                ui.separator();
                let size = egui::Slider::new(&mut self.size, SIZES[0]..=SIZES[1])
                    .suffix(" pt")
                    .text("Size");
                ui.add(size).on_hover_text("The brush's radius on screen");
                if self.tool == Tool::Paint {
                    let level = egui::Slider::new(&mut self.level_db, -80.0..=0.0)
                        .suffix(" dBFS")
                        .text("Level");
                    ui.add(level)
                        .on_hover_text("The level painted, as the spectrogram reads it");
                }
            }
            ui.separator();
            let undo = egui::Button::new("Undo paint");
            let can_undo = !self.undo.is_empty() && !self.busy();
            if ui.add_enabled(can_undo, undo).clicked() {
                asked = Asked::Undo;
            }
            let save = egui::Button::new("Save as WAV");
            let tip = "Writes the sound as painted beside its file, as <name>-painted.wav";
            let can_save = self.unsaved && !self.busy();
            if ui.add_enabled(can_save, save).on_hover_text(tip).clicked() {
                asked = Asked::Save;
            }
            if self.busy() {
                ui.spinner();
                ui.label("Painting");
            } else if let Some(saved) = &self.saved {
                match saved {
                    Ok(path) => ui.label(format!("Saved as {}", super::name(path))),
                    Err(why) => ui.colored_label(ui.visuals().error_fg_color, why.as_str()),
                };
            }
        });
        asked
    }

    /// Paints from the image's input while a brush is chosen. Says whether the input was its.
    pub(super) fn handle(&mut self, ui: &egui::Ui, response: &egui::Response, axes: Axes) -> bool {
        if !self.active() {
            return false;
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let point = |at: Pos2| (axes.seconds(at.x).max(0.0), axes.hz(at.y));
        if response.drag_started()
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            self.drawing = Some((self.stroke(axes, point(origin)), origin));
        }
        if let (Some((stroke, last)), Some(pointer)) =
            (&mut self.drawing, response.interact_pointer_pos())
            && pointer.distance(*last) >= STEP
        {
            stroke.points.push(point(pointer));
            *last = pointer;
        }
        if (response.drag_stopped() || !response.dragged())
            && let Some((stroke, _)) = self.drawing.take()
        {
            self.waiting.push(stroke);
        }
        if response.clicked()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let stroke = self.stroke(axes, point(pointer));
            self.waiting.push(stroke);
        }
        true
    }

    /// A stroke of the brush as it's set, its size taken from `axes`, starting at `point`.
    fn stroke(&self, axes: Axes, point: (f64, f32)) -> SoundStroke {
        let rect = axes.rect;
        SoundStroke {
            brush: SoundBrush {
                seconds: f64::from(self.size / rect.width()) * axes.length(),
                octaves: self.size / rect.height() * axes.octaves(),
                level_db: self.level_db,
                erase: self.tool == Tool::Erase,
            },
            points: vec![point],
        }
    }

    /// Takes the sound painted on the thread, if it's done, keeping `sound` for Undo paint; then
    /// starts painting the strokes waiting over the sound, if any.
    pub(super) fn paint(&mut self, ctx: &egui::Context, sound: &mut DecodedSound) -> bool {
        let mut changed = false;
        if let Some((strokes, painting)) = &self.painting {
            match painting.try_recv() {
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint();
                    return false;
                }
                Ok(painted) => {
                    self.undo.push(mem::replace(sound, painted));
                    if self.undo.len() > MOST_UNDONE {
                        self.undo.remove(0);
                    }
                    self.unsaved = true;
                    self.saved = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    let why = format!("Painting {} strokes panicked", strokes.len());
                    warn!(code = codes::EDITOR_NO_PAINT.as_str(), "{why}");
                    self.saved = Some(Err(why));
                }
            }
            self.painting = None;
        }
        if !self.waiting.is_empty() {
            let strokes = mem::take(&mut self.waiting);
            let (send, painted) = mpsc::channel();
            let (over, painting) = (sound.clone(), strokes.clone());
            crate::spawn_named("gg-ed-brush", move || {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the panel may have moved on, and then nothing waits for the sound"
                )]
                let _ = send.send(over.painted(&painting));
            });
            self.painting = Some((strokes, painted));
            ctx.request_repaint();
        }
        changed
    }

    /// Takes back the last stroke painted, giving the sound before it.
    pub(super) fn undo(&mut self) -> Option<DecodedSound> {
        let sound = self.undo.pop()?;
        self.unsaved = !self.undo.is_empty();
        self.saved = None;
        Some(sound)
    }

    /// Writes `sound` beside `path`, as `<name>-painted.wav`, or says why it couldn't.
    pub(super) fn save(&mut self, path: &Path, sound: &DecodedSound) {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let to = unused(
            path.parent().unwrap_or(Path::new("")),
            &format!("{stem}-painted"),
        );
        let saved = std::fs::write(&to, sound.wav())
            .map(|()| to.clone())
            .map_err(|error| format!("Can't write {}: {error}", to.display()));
        if let Err(why) = &saved {
            warn!(code = codes::EDITOR_SOUND_FILE.as_str(), path = %to.display(), "{why}");
        }
        self.unsaved = saved.is_err();
        self.saved = Some(saved);
    }

    /// The strokes waiting or painting, and the brush's outline at the pointer, over the image.
    pub(super) fn draw(&self, painter: &Painter, axes: Axes, hovered: Option<Pos2>) {
        let painting = self.painting.iter().flat_map(|(strokes, _)| strokes);
        let drawing = self.drawing.iter().map(|(stroke, _)| stroke);
        for stroke in painting.chain(&self.waiting).chain(drawing) {
            let brush = stroke.brush;
            let radius = vec2(
                (brush.seconds / axes.length()) as f32 * axes.rect.width(),
                brush.octaves / axes.octaves() * axes.rect.height(),
            );
            let color = if brush.erase { ERASED } else { PAINTED };
            let at = |&(seconds, hz): &(f64, f32)| Pos2::new(axes.x(seconds), axes.y(hz));
            let points: Vec<Pos2> = stroke.points.iter().map(at).collect();
            for point in &points {
                painter.add(Shape::ellipse_filled(*point, radius, color));
            }
            let width = 2.0 * radius.x.min(radius.y);
            for pair in points.windows(2) {
                painter.line_segment([pair[0], pair[1]], Stroke::new(width, color));
            }
        }
        if let Some(pointer) = hovered.filter(|_| self.active()) {
            let outline = Stroke::new(1.0, OUTLINE);
            painter.add(Shape::circle_stroke(pointer, self.size, outline));
        }
    }
}

/// Where a sound painted from `path` is saved first.
#[cfg(test)]
pub(super) fn painted_path(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}-painted.wav"))
}
