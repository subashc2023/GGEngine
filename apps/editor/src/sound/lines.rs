//! A sound file's pitch lines and noise bands over its spectrogram, to drag.
//!
//! Each tone's frequency draws as a line through its points, and each band of noise as its edges
//! over its time, as gg-engine's [`SoundLines`] finds them in the file's text.
//!
//! - A drag moves a curve's point in time and frequency, a tone's single frequency up or down, or
//!   a band's edge up or down. A point stays between its neighbors in time, and a band's edges a
//!   semitone apart.
//! - Letting go writes the file with only the moved numbers rewritten, and the window decodes and
//!   draws it again.
//! - The file is read again when something else writes it, such as `gg fit-sound`: the window
//!   looks every half second whether its text changed. A drag of a file written meanwhile isn't
//!   saved, and the window says so.

use std::fs;
use std::path::{Path, PathBuf};

use gg_engine::SoundLines;
use gg_engine::egui::{Color32, CursorIcon, Painter, Pos2, Rect, Stroke, pos2};

use super::Axes;

/// How near the pointer must be to a point or an edge to drag it, in points.
const REACH: f32 = 6.0;

/// The frequencies a sound file's filters and tones keep to, in Hz: from 10 to just under half its
/// 48 kHz rate.
const LOWEST_HZ: f32 = 10.0;
const HIGHEST_HZ: f32 = 23_990.0;

/// The least a band's edges stay apart, as a ratio: a semitone.
const SEMITONE: f32 = 1.059_463_1;

/// The decimals written: seconds as a fit writes them, and frequencies.
const SECONDS_DECIMALS: usize = 4;
const HZ_DECIMALS: usize = 1;

/// The colors of tones' lines, of bands' edges and fill, and of what's held or pointed at.
const TONE: Color32 = Color32::from_rgb(255, 200, 60);
const BAND: Color32 = Color32::from_rgb(255, 110, 200);
const BAND_FILL: Color32 = Color32::from_rgba_premultiplied(28, 12, 22, 28);
const HELD: Color32 = Color32::WHITE;

/// A sound file's text and the lines found in it, as the window drags them.
pub(super) struct Lines {
    path: PathBuf,
    /// The file's text, with what a drag moved.
    text: String,
    /// The file's text as last read or written.
    saved: String,
    read: SoundLines,
    pub(super) shown: bool,
    held: Option<Handle>,
    /// Whether a drag moved anything since the file was written.
    moved: bool,
}

/// What a drag holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handle {
    Point { tone: usize, point: usize },
    Low(usize),
    High(usize),
}

impl Lines {
    /// The lines of the sound file at `path`, or `None` if it isn't a sound file or doesn't read.
    pub(super) fn read(path: &Path) -> Option<Self> {
        let sound_file = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("sound"));
        if !sound_file {
            return None;
        }
        let text = fs::read_to_string(path).ok()?;
        Some(Self {
            path: path.to_owned(),
            read: SoundLines::read(&text),
            saved: text.clone(),
            text,
            shown: true,
            held: None,
            moved: false,
        })
    }

    /// Whether there are any lines or bands to draw.
    pub(super) fn any(&self) -> bool {
        !self.read.tones.is_empty() || !self.read.bands.is_empty()
    }

    /// The text as dragged.
    #[cfg(test)]
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// Reads the file again if something else wrote it since, unless a drag holds it. Says
    /// whether it did.
    ///
    /// It compares the text, not the file's time, because Windows advances a file's time only
    /// every 15 ms or so: two writes that close look like one.
    pub(super) fn reread(&mut self) -> bool {
        if self.held.is_some() {
            return false;
        }
        let Ok(text) = fs::read_to_string(&self.path) else {
            return false;
        };
        if text == self.text {
            return false;
        }
        self.read = SoundLines::read(&text);
        self.saved.clone_from(&text);
        self.text = text;
        true
    }

    /// The point or edge nearest `pointer`, within reach.
    pub(super) fn under(&self, axes: Axes, pointer: Pos2) -> Option<Handle> {
        let mut nearest: Option<(f32, Handle)> = None;
        let mut near = |distance: f32, handle| {
            if distance < REACH && nearest.is_none_or(|(least, _)| distance < least) {
                nearest = Some((distance, handle));
            }
        };
        // Along a line from `from` to `to` seconds at `hz`: how far up or down the pointer is.
        let along = |[from, to]: [f32; 2], hz: f32| {
            let [left, right] = [from, to].map(|seconds| axes.x(f64::from(seconds)));
            let inside = (left - REACH..=right + REACH).contains(&pointer.x);
            if inside {
                (pointer.y - axes.y(hz)).abs()
            } else {
                f32::INFINITY
            }
        };
        for (tone, line) in self.read.tones.iter().enumerate() {
            for (point, at) in line.points.iter().enumerate() {
                let distance = match &at.seconds {
                    Some(seconds) => {
                        let x = axes.x(f64::from(line.seconds[0] + seconds.value));
                        pointer.distance(pos2(x, axes.y(at.hz.value)))
                    }
                    None => along(line.seconds, at.hz.value),
                };
                near(distance, Handle::Point { tone, point });
            }
        }
        for (band, edges) in self.read.bands.iter().enumerate() {
            near(along(edges.seconds, edges.low.value), Handle::Low(band));
            near(along(edges.seconds, edges.high.value), Handle::High(band));
        }
        nearest.map(|(_, handle)| handle)
    }

    /// Holds the point or edge at `pointer`, if one's within reach. Says whether it did.
    pub(super) fn grab(&mut self, axes: Axes, pointer: Pos2) -> bool {
        self.held = self.under(axes, pointer);
        self.held.is_some()
    }

    pub(super) fn holding(&self) -> bool {
        self.held.is_some()
    }

    /// Moves what's held to `pointer`, in the text.
    pub(super) fn drag(&mut self, axes: Axes, pointer: Pos2) {
        let Some(held) = self.held else {
            return;
        };
        let hz = axes.hz(pointer.y).clamp(LOWEST_HZ, HIGHEST_HZ);
        let text = match held {
            Handle::Point { tone, point } => {
                let line = &self.read.tones[tone];
                let at = &line.points[point];
                // The later number first, so the earlier's bytes stay where they were.
                let text = at.hz.replaced(&self.text, hz, HZ_DECIMALS);
                match &at.seconds {
                    Some(seconds) => {
                        let time = |point: usize| {
                            let at = line.points.get(point)?.seconds.as_ref();
                            at.map(|seconds| seconds.value)
                        };
                        let earliest = point.checked_sub(1).and_then(time).unwrap_or(0.0);
                        let latest = time(point + 1).unwrap_or(f32::MAX);
                        let from_start = axes.seconds(pointer.x) as f32 - line.seconds[0];
                        let moved = from_start.clamp(earliest, latest.max(earliest));
                        seconds.replaced(&text, moved, SECONDS_DECIMALS)
                    }
                    None => text,
                }
            }
            Handle::Low(band) => {
                let edges = &self.read.bands[band];
                let hz = hz.min(edges.high.value / SEMITONE);
                edges.low.replaced(&self.text, hz, HZ_DECIMALS)
            }
            Handle::High(band) => {
                let edges = &self.read.bands[band];
                let hz = hz.max(edges.low.value * SEMITONE);
                edges.high.replaced(&self.text, hz, HZ_DECIMALS)
            }
        };
        if text != self.text {
            self.read = SoundLines::read(&text);
            self.text = text;
            self.moved = true;
        }
    }

    /// Lets go of what's held, writing the file if it moved. Says whether it wrote the file, or
    /// why it didn't: it couldn't, or something else wrote the file since it was last read. The
    /// next [`reread`](Self::reread) then takes the file as it is, without the drag.
    pub(super) fn let_go(&mut self) -> Result<bool, String> {
        self.held = None;
        if !std::mem::take(&mut self.moved) {
            return Ok(false);
        }
        let now = fs::read_to_string(&self.path)
            .map_err(|error| format!("Can't read {}: {error}", self.path.display()))?;
        if now != self.saved {
            let name = super::name(&self.path);
            return Err(format!(
                "{name} changed during the drag, so the drag wasn't saved"
            ));
        }
        gg_core::files::write_whole(&self.path, self.text.as_bytes())
            .map_err(|error| format!("Can't write {}: {error}", self.path.display()))?;
        self.saved.clone_from(&self.text);
        Ok(true)
    }

    /// Draws the lines and bands in `axes`, what's held or under `hovered` brighter.
    pub(super) fn paint(&self, painter: &Painter, axes: Axes, hovered: Option<Pos2>) {
        let lit = self
            .held
            .or_else(|| hovered.and_then(|at| self.under(axes, at)));
        let x = |seconds: f32| axes.x(f64::from(seconds));
        for (band, edges) in self.read.bands.iter().enumerate() {
            let [left, right] = edges.seconds.map(x);
            let [low, high] = [edges.low.value, edges.high.value].map(|hz| axes.y(hz));
            painter.rect_filled(
                Rect::from_x_y_ranges(left..=right, high..=low),
                0.0,
                BAND_FILL,
            );
            for (y, handle) in [(low, Handle::Low(band)), (high, Handle::High(band))] {
                let color = if lit == Some(handle) { HELD } else { BAND };
                painter.line_segment([pos2(left, y), pos2(right, y)], Stroke::new(1.5, color));
            }
        }
        for (tone, line) in self.read.tones.iter().enumerate() {
            let [start, end] = line.seconds;
            let placed: Vec<Pos2> = (line.points.iter())
                .map(|point| {
                    let seconds = point.seconds.as_ref().map_or(0.0, |at| at.value);
                    pos2(x(start + seconds), axes.y(point.hz.value))
                })
                .collect();
            let (Some(first), Some(last)) = (placed.first(), placed.last()) else {
                continue;
            };
            // Held before the first point and after the last, to the tone's ends.
            let mut path = vec![pos2(x(start).min(first.x), first.y)];
            path.extend(&placed);
            path.push(pos2(x(end).max(last.x), last.y));
            painter.line(path, Stroke::new(1.5, TONE));
            for (point, at) in placed.into_iter().enumerate() {
                let held = lit == Some(Handle::Point { tone, point });
                let (radius, color) = if held { (4.5, HELD) } else { (3.0, TONE) };
                if line.points[point].seconds.is_some() || held {
                    painter.circle_filled(at, radius, color);
                }
            }
        }
    }

    /// The cursor over `handle`: a hand for a point, up and down for a single frequency or an
    /// edge.
    pub(super) fn cursor(&self, handle: Handle) -> CursorIcon {
        match handle {
            Handle::Point { tone, point }
                if self.read.tones[tone].points[point].seconds.is_some() =>
            {
                CursorIcon::Grab
            }
            _ => CursorIcon::ResizeVertical,
        }
    }
}
