//! Text laid out: its glyphs placed in aligned lines, measured, wrapped, and its carets.

use std::mem;
use std::ops::Range;
use std::vec::Drain;

use gg_core::math::{Mat4, Vec2};
use gg_renderer::Glyph;
use tracing::warn;

use super::bake::RANGE;
use super::face::Lines;
#[cfg(doc)]
use super::shapes::Shapes;
use super::shapes::{MOST_FRAME_TEXT, Shaped, Shaper};
use super::{Align, Fonts, TextEffects, TextStyle};
use crate::EntityId;
use crate::codes;

/// The most bytes of a text that draw, measure and wrap: 64 KiB.
///
/// A longer text does so only for its start, cut at a character's start, and warns
/// `engine.text_too_long` once a run. Shaping keeps 32 bytes a glyph, so a text from a stranger,
/// such as a server's state, keeps about 2 MiB. The cut also keeps a glyph's byte offset,
/// [`Shaped::at`], within its `u32`. The engine's and the repo's games' texts are at most 0.5 KiB.
pub(crate) const MOST_TEXT: usize = 1 << 16;

impl Fonts {
    /// The glyphs drawing `text` in `style` with its origin at `transform`.
    ///
    /// Each is a transform and glyph, for entity `id` (0 for none), as [`Context::draw_text`] says.
    /// A text drawn in the same font in recent frames isn't shaped again: [`Shapes`] keeps it.
    /// Inter draws if the style names no font, or for a stand-in.
    ///
    /// A text with a glyph not baked yet draws nothing, and its glyphs bake at the frame's
    /// [`place`](Self::place). Only `text`'s first [`MOST_TEXT`] bytes draw. A text that would take
    /// the frame past [`MOST_FRAME_TEXT`] bytes draws nothing, and is neither hashed nor shaped.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    ///
    /// [`Context::draw_text`]: crate::Context::draw_text
    pub(crate) fn lay_out(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        id: u64,
    ) -> Drain<'_, (Mat4, Glyph, u64)> {
        let effects = TextEffects::default();
        self.lay_out_with(transform, text, style, id, text.len(), &effects)
    }

    /// Like [`lay_out`](Self::lay_out), with `effects` and only the glyphs of `text`'s first
    /// `shown` bytes.
    ///
    /// They go where the whole text puts them, so a text typed out a character at a time stays
    /// still as it grows. The shadow's glyphs come first, then the outline's, then the text's own.
    /// A line's width counts the tracking between its glyphs, not after its last, so centered and
    /// right aligned text stays true.
    pub(crate) fn lay_out_with(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        id: u64,
        shown: usize,
        effects: &TextEffects,
    ) -> Drain<'_, (Mat4, Glyph, u64)> {
        let text = self.cut(text, id);
        if self.laid_out + text.len() > MOST_FRAME_TEXT {
            if !mem::replace(&mut self.warned_full, true) {
                warn!(
                    code = codes::ENGINE_TOO_MUCH_TEXT.as_str(),
                    entity = EntityId::new(id).map(|id| id.to_string()),
                    bytes = text.len(),
                    most = MOST_FRAME_TEXT,
                    "A text of {} bytes would take the frame past the {MOST_FRAME_TEXT} bytes of \
                     text a frame draws, so it draws nothing this frame. Later frames past it \
                     aren't warned of",
                    text.len()
                );
            }
            return self.glyphs.drain(..);
        }
        self.laid_out += text.len();
        let at = self.shaped(text, style);
        let Self {
            faces,
            pages,
            glyphs,
            shapes,
            baseline: first,
            ..
        } = self;
        let shape = &shapes.entries[at as usize];
        let laid = &shapes.glyphs[shape.glyphs.clone()];
        // It draws whole or not at all, so a text never shows with letters missing.
        let mut ready = true;
        for shaped in laid.iter().filter(|shaped| (shaped.at as usize) < shown) {
            if let Some(glyph) = shaped.glyph {
                ready &= pages.ready(glyph);
            }
        }
        if !ready {
            return glyphs.drain(..);
        }
        let lines = lines_of(faces, shape.face);
        let advance = lines.advance_of(effects.line);
        let widths = &shapes.widths[shape.widths.clone()];
        let height = lines.height(widths.len(), advance);
        let top = match style.align[1] {
            Align::Start => 0.0,
            Align::Center => height / 2.0,
            Align::End => height,
        };
        let across = start_side(style.align[0], shape.rtl);
        let start = |width: f32| match across {
            Align::Start => 0.0,
            Align::Center => -width / 2.0,
            Align::End => -width,
        };
        *first = (top - lines.ascent) * style.size;
        // Of line `line`, whose glyphs start at `from`.
        let width = |line: u32, from: usize| {
            widths[line as usize] + tracked(&laid[from..], line, effects.tracking)
        };
        // A line's alpha, by how far down the box its middle is.
        let faded = |line: u32| line_fade(effects.fade, lines, advance, height, line);
        for coat in effects.coats(style.color) {
            // Each line's pen and baseline go on glyph by glyph and line by line, as shaping left
            // them, so a kept text draws bit for bit as one shaped afresh.
            let (mut line, mut baseline) = (0, top - lines.ascent);
            let (mut pen, mut alpha) = (start(width(0, 0)), faded(0));
            for (i, shaped) in laid.iter().enumerate() {
                while line < shaped.line {
                    line += 1;
                    baseline -= advance;
                    (pen, alpha) = (start(width(line, i)), faded(line));
                }
                let origin = Vec2::new(pen + shaped.offset.x, baseline + shaped.offset.y);
                pen += shaped.advance + effects.tracking;
                let glyph = shaped.glyph.filter(|_| (shaped.at as usize) < shown);
                let Some((page, placed)) = glyph.and_then(|glyph| pages.drawn(glyph)) else {
                    continue;
                };
                let [low, high] = placed.plane;
                let middle = (origin + coat.set_off + (low + high) / 2.0) * style.size;
                let size = (high - low) * style.size;
                let quad =
                    Mat4::from_translation(middle.extend(0.0)) * Mat4::from_scale(size.extend(1.0));
                let glyph = Glyph {
                    color: coat.color.with_w(coat.color.w * alpha),
                    field: page,
                    rect: placed.rect,
                    range: RANGE as f32,
                    grow: coat.grow,
                    softness: coat.softness,
                    under: (coat.under).map(|over| over.with_w(over.w * alpha)),
                };
                glyphs.push((transform * quad, glyph, id));
            }
        }
        glyphs.drain(..)
    }

    /// Makes room for laying out texts of `glyphs` glyphs each, their coats' included, with as
    /// much again to spare.
    pub(crate) fn reserve_glyphs(&mut self, glyphs: usize) {
        // Each lay-out drains them.
        if self.glyphs.capacity() < glyphs {
            self.glyphs.reserve(2 * glyphs);
        }
    }

    /// The first line's baseline of the text [`lay_out`](Self::lay_out) laid out last, up from its
    /// origin, in the units of its style's size.
    ///
    /// A text the frame's [`MOST_FRAME_TEXT`] refuses lays nothing out, so it leaves the baseline
    /// at the text before it. Read it only after a text drew glyphs.
    pub(crate) fn baseline(&self) -> f32 {
        self.baseline
    }

    /// `text`'s first [`MOST_TEXT`] bytes, cut at a character's start: what of it draws.
    ///
    /// The first text cut warns `engine.text_too_long`, naming entity `id` (0 for none), and the
    /// text by its first bytes, as a game's UI measures and wraps text no entity holds.
    fn cut<'t>(&mut self, text: &'t str, id: u64) -> &'t str {
        let cut = &text[..text.floor_char_boundary(MOST_TEXT)];
        if cut.len() < text.len() && !mem::replace(&mut self.warned_long, true) {
            let start = crate::reflect::shown(text);
            warn!(
                code = codes::ENGINE_TEXT_TOO_LONG.as_str(),
                entity = EntityId::new(id).map(|id| id.to_string()),
                text = start,
                bytes = text.len(),
                most = MOST_TEXT,
                "A text of {} bytes starting {start:?} is past the {MOST_TEXT} bytes a text \
                 draws, so only its first {} draw, measure and wrap. Later texts past it aren't \
                 warned of",
                text.len(),
                cut.len()
            );
        }
        cut
    }

    /// The entry of [`Shapes`] holding `text` shaped in `style`'s font, shaped now unless it's
    /// kept.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(super) fn shaped(&mut self, text: &str, style: &TextStyle) -> u32 {
        let chain = self.chain(self.face_of(style.font));
        let Self {
            faces,
            pages,
            scratch,
            shapes,
            ..
        } = self;
        let mut shaper = Shaper {
            chain,
            faces,
            pages,
            scratch,
        };
        shapes.of(&mut shaper, text)
    }

    /// What `read` makes of `text` shaped in `style`'s font.
    ///
    /// The text is kept shaped for drawing and the next read, like one drawn. Where that would keep
    /// more than [`MOST_FRAME_TEXT`], it's shaped for this read alone, because reads aren't counted
    /// against the frame's text.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    fn read<R>(&mut self, text: &str, style: &TextStyle, read: impl FnOnce(Read<'_>) -> R) -> R {
        let chain = self.chain(self.face_of(style.font));
        let lines = lines_of(&self.faces, chain.first());
        let Self {
            faces,
            pages,
            scratch,
            shapes,
            ..
        } = self;
        let mut shaper = Shaper {
            chain,
            faces,
            pages,
            scratch,
        };
        if shapes.live.max(shapes.live_text) + text.len() <= MOST_FRAME_TEXT {
            let at = shapes.of(&mut shaper, text);
            let shape = &shapes.entries[at as usize];
            return read(Read {
                lines,
                rtl: shape.rtl,
                glyphs: &shapes.glyphs[shape.glyphs.clone()],
                widths: &shapes.widths[shape.widths.clone()],
            });
        }
        let (glyphs, widths) = (shapes.glyphs.len(), shapes.widths.len());
        let rtl = shaper.shape(text, (&mut shapes.glyphs, &mut shapes.widths));
        let made = read(Read {
            lines,
            rtl,
            glyphs: &shapes.glyphs[glyphs..],
            widths: &shapes.widths[widths..],
        });
        shapes.glyphs.truncate(glyphs);
        shapes.widths.truncate(widths);
        made
    }

    /// [`measure_with`](Self::measure_with) no effects.
    #[cfg(test)]
    pub(crate) fn measure(&mut self, text: &str, style: &TextStyle) -> Vec2 {
        self.measure_with(text, style, &TextEffects::default())
    }

    /// The size of `text` in `style` with `effects`' tracking and line, across then down, in
    /// `style.size` units.
    ///
    /// It is the widest line's advance and the box's height, which [`lay_out`](Self::lay_out)
    /// aligns by. A game's UI fits nodes to text with it. It shares `lay_out`'s memory, and bakes
    /// nothing.
    /// It measures only what draws: `text`'s first [`MOST_TEXT`] bytes.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(crate) fn measure_with(
        &mut self,
        text: &str,
        style: &TextStyle,
        effects: &TextEffects,
    ) -> Vec2 {
        let text = self.cut(text, 0);
        let size = self.read(text, style, |read| {
            let Read {
                lines,
                glyphs,
                widths,
                ..
            } = read;
            let (mut widest, mut from) = (0.0_f32, 0);
            for (line, width) in (0..).zip(widths) {
                widest = widest.max(width + tracked(&glyphs[from..], line, effects.tracking));
                from += on_line(&glyphs[from..], line);
            }
            let height = lines.height(widths.len(), lines.advance_of(effects.line));
            Vec2::new(widest, height)
        });
        size * style.size
    }

    /// How far across its line the caret before byte `at` of `text` is, from the line's left, in
    /// `style.size` units, with `tracking` ems more between letters.
    ///
    /// The caret is on the side `at`'s character starts on: its left if it runs left to right,
    /// its right if right to left. Past a line's last character, it's on the side that character
    /// ends on. Within characters that draw as one glyph, such as a ligature, it's as far across
    /// the glyph as `at` is into their bytes. It reads the whole text's shape, so asking for each
    /// byte of a text shapes it once.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(crate) fn caret(&mut self, text: &str, style: &TextStyle, tracking: f32, at: usize) -> f32 {
        let text = self.cut(text, 0);
        let at = at.min(text.len());
        let (line, bytes) = line_of(text, at);
        let across = self.read(text, style, |read| {
            caret_in(read.line(line), bytes, at, tracking, read.rtl)
        });
        across * style.size
    }

    /// The byte of `text`'s first line whose caret is nearest `x` across it, from its left, in
    /// `style.size` units, with `tracking` ems more between letters.
    ///
    /// It's where a click puts the caret: [`caret`](Self::caret) puts it back at about `x`.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(crate) fn byte_at(
        &mut self,
        text: &str,
        style: &TextStyle,
        tracking: f32,
        x: f32,
    ) -> usize {
        let text = self.cut(text, 0);
        let (_, bytes) = line_of(text, 0);
        let x = x / style.size;
        self.read(text, style, |read| {
            byte_in(read.line(0), &text[..bytes.end], x, tracking)
        })
    }

    /// Appends the horizontal `(left, right)` visual selection spans in `style.size` units for
    /// bytes in `range` of `text`'s first line, coalescing adjacent spans.
    ///
    /// Clears `into` first. Bidirectional text can split a single logical byte range into multiple
    /// disjoint visual spans. Allocates nothing once `into` and scratch buffers have grown.
    ///
    /// # Panics
    ///
    /// - If `style`'s font is another context's.
    pub(crate) fn selection(
        &mut self,
        text: &str,
        style: &TextStyle,
        tracking: f32,
        range: Range<usize>,
        into: &mut Vec<(f32, f32)>,
    ) {
        into.clear();
        let text = self.cut(text, 0);
        let (_, line_bytes) = line_of(text, 0);
        let sel_start = range.start.max(line_bytes.start).min(line_bytes.end);
        let sel_end = range.end.max(line_bytes.start).min(line_bytes.end);
        if sel_start >= sel_end {
            return;
        }
        let mut starts = mem::take(&mut self.scratch.cluster_starts);
        self.read(text, style, |read| {
            let glyphs = read.line(0);
            starts.clear();
            starts.extend(glyphs.iter().map(|glyph| glyph.at));
            starts.sort_unstable();
            starts.dedup();
            for cluster in clusters(glyphs, tracking) {
                let c_start = cluster.at;
                let next_idx = starts.partition_point(|&start| start <= c_start as u32);
                let c_end = starts.get(next_idx).map_or(line_bytes.end, |&start| {
                    (start as usize).min(line_bytes.end)
                });
                let o_start = sel_start.max(c_start);
                let o_end = sel_end.min(c_end);
                if o_start >= o_end || c_end <= c_start {
                    continue;
                }
                let len = (c_end - c_start) as f32;
                let f0 = (o_start - c_start) as f32 / len;
                let f1 = (o_end - c_start) as f32 / len;
                let width = cluster.right - cluster.left;
                let (lo, hi) = if !cluster.rtl {
                    (cluster.left + width * f0, cluster.left + width * f1)
                } else {
                    (cluster.right - width * f1, cluster.right - width * f0)
                };
                if hi <= lo {
                    continue;
                }
                if let Some((_, prev_hi)) = into.last_mut()
                    && (lo - *prev_hi).abs() <= 1e-4
                {
                    *prev_hi = (*prev_hi).max(hi);
                } else {
                    into.push((lo, hi));
                }
            }
        });
        self.scratch.cluster_starts = starts;
        for (lo, hi) in into.iter_mut() {
            *lo *= style.size;
            *hi *= style.size;
        }
    }

    /// Writes `text` into `into` with a space made a line break wherever the line would be wider
    /// than `width` canvas units in `style`, with `tracking` ems more between letters.
    ///
    /// Only spaces break, each into a `\n`, so `into` has the same characters at the same bytes.
    /// A word wider than `width` overflows its own line. A line's width is its characters'
    /// advances, in text order. Allocates nothing once `into` and what it keeps have grown. It
    /// writes only what draws: `text`'s first [`MOST_TEXT`] bytes.
    pub(crate) fn wrap(
        &mut self,
        text: &str,
        style: &TextStyle,
        tracking: f32,
        width: f32,
        into: &mut String,
    ) {
        let text = self.cut(text, 0);
        into.clear();
        into.push_str(text);
        let width = width / style.size;
        // What each byte's cluster advances the pen, tracking included.
        let mut advances = mem::take(&mut self.scratch.advances);
        advances.clear();
        advances.resize(text.len() + 1, 0.0);
        self.read(text, style, |read| {
            for glyph in read.glyphs {
                advances[glyph.at as usize] += glyph.advance + tracking;
            }
        });
        // The bytes passed, how far the line has come, tracking after its last glyph included, and
        // its last space: its byte and how far the line came past it.
        let (mut passed, mut pen, mut space) = (0, 0.0, None::<(usize, f32)>);
        let mut pass = |pen: &mut f32, end: usize| {
            *pen += advances[passed.min(end)..end].iter().sum::<f32>();
            passed = passed.max(end);
        };
        let ends = text
            .match_indices([' ', '\n', '\u{2028}'])
            .map(|(at, _)| at);
        for end in ends.chain([text.len()]) {
            pass(&mut pen, end);
            if pen - tracking > width
                && let Some((at, past)) = space.take()
            {
                into.replace_range(at..=at, "\n");
                // The word may be too wide still: it's alone on its line now, and overflows it.
                pen -= past;
            }
            match text[end..].chars().next() {
                Some('\n' | '\u{2028}') => (pen, space) = (0.0, None),
                Some(_) => {
                    pass(&mut pen, end + 1);
                    space = Some((end, pen));
                }
                None => {}
            }
        }
        self.scratch.advances = advances;
    }
}

/// What [`Fonts::read`] gives: a text's line metrics, whether it runs right to left, and its glyphs
/// and lines' widths, in ems.
struct Read<'a> {
    lines: Lines,
    rtl: bool,
    glyphs: &'a [Shaped],
    widths: &'a [f32],
}

impl<'a> Read<'a> {
    /// The glyphs of line `line`, as shown, left to right.
    fn line(&self, line: u32) -> &'a [Shaped] {
        let start = self.glyphs.partition_point(|glyph| glyph.line < line);
        let end = self.glyphs.partition_point(|glyph| glyph.line <= line);
        &self.glyphs[start..end]
    }
}

/// The line metrics of face `face` in `faces`, which is read.
fn lines_of(faces: &[Option<super::Face>], face: super::FaceId) -> Lines {
    let face = faces[face as usize].as_ref();
    face.expect("a text's own face is read as its chain is made")
        .lines
}

/// Which side of its box a text's origin is across, left to right: `align`'s side of a text that
/// runs right to left if `rtl`. A right-to-left text starts on the right.
fn start_side(align: Align, rtl: bool) -> Align {
    match (align, rtl) {
        (Align::Start, true) => Align::End,
        (Align::End, true) => Align::Start,
        (align, _) => align,
    }
}

/// The number of `text`'s line that byte `at` is on, and its bytes, without a `\r` before its
/// `\n`.
fn line_of(text: &str, at: usize) -> (u32, Range<usize>) {
    let at = text.floor_char_boundary(at.min(text.len()));
    let start = text[..at].rfind(['\n', '\u{2028}']).map_or(0, |pos| {
        pos + text[pos..].chars().next().map_or(1, char::len_utf8)
    });
    let line = text[..start].matches(['\n', '\u{2028}']).count();
    let end = text[start..]
        .find(['\n', '\u{2028}'])
        .map_or(text.len(), |off| start + off);
    let end =
        end - usize::from(text[start..end].ends_with('\r') && !text[end..].starts_with('\u{2028}'));
    (line as u32, start..end)
}

/// A cluster of glyphs on a line: its characters' first byte, its left and right across the line,
/// with the tracking after it, and whether it runs right to left.
#[derive(Clone, Copy)]
struct Cluster {
    at: usize,
    left: f32,
    right: f32,
    rtl: bool,
}

/// `glyphs`' clusters, left to right: a cluster's glyphs are side by side, and share its first byte.
fn clusters(glyphs: &[Shaped], tracking: f32) -> impl Iterator<Item = Cluster> {
    let mut pen = 0.0;
    let mut glyphs = glyphs.iter().peekable();
    std::iter::from_fn(move || {
        let first = glyphs.next()?;
        let left = pen;
        pen += first.advance + tracking;
        while let Some(next) = glyphs.next_if(|next| next.at == first.at) {
            pen += next.advance + tracking;
        }
        Some(Cluster {
            at: first.at as usize,
            left,
            right: pen,
            rtl: first.rtl,
        })
    })
}

/// Where the cluster of `glyphs` that starts at byte `start` ends: where the next one starts, or
/// `end`.
fn cluster_end(glyphs: &[Shaped], start: usize, end: usize) -> usize {
    let starts = glyphs.iter().map(|glyph| glyph.at as usize);
    starts
        .filter(|&at| at > start)
        .min()
        .unwrap_or(end)
        .min(end)
}

/// How far across a line of `glyphs`, in ems, the caret before byte `at` goes: see
/// [`Fonts::caret`]. The line is `line`'s bytes of its text, which runs right to left if `rtl`.
fn caret_in(glyphs: &[Shaped], line: Range<usize>, at: usize, tracking: f32, rtl: bool) -> f32 {
    // The cluster holding `at`: the last to start at or before it.
    let start = glyphs.iter().map(|glyph| glyph.at as usize);
    let Some(start) = start.filter(|&start| start <= at).max() else {
        let width = clusters(glyphs, tracking)
            .last()
            .map_or(0.0, |last| last.right);
        return if rtl { width } else { 0.0 };
    };
    let end = cluster_end(glyphs, start, line.end);
    let (mut left, mut right, mut backwards) = (f32::INFINITY, f32::NEG_INFINITY, false);
    for cluster in clusters(glyphs, tracking).filter(|cluster| cluster.at == start) {
        (left, right, backwards) = (
            left.min(cluster.left),
            right.max(cluster.right),
            cluster.rtl,
        );
    }
    let share = match at < end {
        true => (at - start) as f32 / (end - start) as f32,
        false => 1.0,
    };
    match backwards {
        false => left + (right - left) * share,
        true => right - (right - left) * share,
    }
}

/// The byte of `line`, a line of text whose glyphs are `glyphs`, whose caret is nearest `x` ems
/// across it: see [`Fonts::byte_at`].
fn byte_in(glyphs: &[Shaped], line: &str, x: f32, tracking: f32) -> usize {
    let mut found = None;
    for cluster in clusters(glyphs, tracking) {
        found = Some(cluster);
        if x < cluster.right {
            break;
        }
    }
    let Some(Cluster {
        at: start,
        left,
        right,
        rtl,
    }) = found
    else {
        return 0;
    };
    let end = cluster_end(glyphs, start, line.len());
    // The caret across the cluster before byte `at` of its characters.
    let across = |at: usize| {
        let share = (at - start) as f32 / (end - start).max(1) as f32;
        match rtl {
            false => left + (right - left) * share,
            true => right - (right - left) * share,
        }
    };
    let bytes = line[start..end].char_indices().map(|(at, _)| start + at);
    let bytes = bytes.chain([end]);
    let nearest = bytes.min_by(|&a, &b| (across(a) - x).abs().total_cmp(&(across(b) - x).abs()));
    nearest.unwrap_or(start)
}

/// How many glyphs `glyphs` starts with that are on `line`.
fn on_line(glyphs: &[Shaped], line: u32) -> usize {
    glyphs.iter().take_while(|glyph| glyph.line == line).count()
}

/// What `tracking` adds to the width of `line`, whose glyphs `glyphs` starts with: the room between
/// them.
fn tracked(glyphs: &[Shaped], line: u32, tracking: f32) -> f32 {
    if tracking == 0.0 {
        return 0.0;
    }
    tracking * on_line(glyphs, line).saturating_sub(1) as f32
}

/// Alpha multiplier for `line` from vertical `fade`, avoiding `0.0 / 0.0` `NaN` when the box has
/// non-positive or non-finite height.
fn line_fade([above, below]: [f32; 2], lines: Lines, advance: f32, height: f32, line: u32) -> f32 {
    if above == below || height <= 0.0 || !height.is_finite() {
        return above;
    }
    let middle = (lines.ascent - lines.descent) / 2.0 + line as f32 * advance;
    above + (below - above) * middle / height
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec4;
    use gg_renderer::Textures;

    use super::*;
    use crate::font::face::INTER;

    /// `line_fade` and `Fonts::lay_out_with` never produce `NaN` alpha when text height is zero or
    /// non-positive.
    #[test]
    fn faded_never_returns_nan_for_non_positive_height() {
        let lines = Lines {
            ascent: 0.8,
            descent: -0.2,
            gap: 0.2,
        };
        for height in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for fade in [[1.0, 1.0], [0.75, 0.25], [0.0, 1.0]] {
                for line in 0..2 {
                    let alpha = line_fade(fade, lines, 1.0, height, line);
                    assert!(!alpha.is_nan(), "height={height} fade={fade:?} line={line}");
                    assert_eq!(alpha, fade[0]);
                }
            }
        }

        // End-to-end: a 2-line text with negative line advance collapsing `height` to `0.0`.
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let inter = INTER.load();
        let line_height = inter.lines.ascent - inter.lines.descent;
        let font = fonts.push(Some(inter));
        let style = TextStyle {
            font: Some(font),
            size: 10.0,
            color: Vec4::ONE,
            align: [Align::Start; 2],
        };
        drop(fonts.lay_out(Mat4::IDENTITY, "A\nB", &style, 0));
        while fonts.place(&mut textures) > 0 {}

        for fade in [[1.0, 1.0], [0.75, 0.25]] {
            let effects = TextEffects {
                line: -line_height,
                fade,
                ..TextEffects::default()
            };
            let glyphs: Vec<_> = fonts
                .lay_out_with(Mat4::IDENTITY, "A\nB", &style, 0, 3, &effects)
                .collect();
            assert_eq!(glyphs.len(), 2);
            for (_, glyph, _) in glyphs {
                assert!(glyph.color.w.is_finite(), "{glyph:?}");
                assert_eq!(glyph.color.w, fade[0]);
            }
        }
    }

    /// Soft line breaks (`\u{2028}`) preserve whole-paragraph UAX #9 BiDi context while keeping
    /// shaping context bounded per visual line so Arabic letters do not join across lines.
    #[test]
    fn soft_breaks_preserve_bidi_context_without_cross_line_joining() {
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let style = TextStyle {
            font: None,
            size: 20.0,
            color: Vec4::ONE,
            align: [Align::Start; 2],
        };

        // RLE spanning a soft break keeps line 1's Latin run at even level 2 (after an LTR base)
        // and preserves paragraph context, while `Shaped::at` holds whole-text byte offsets.
        let soft = "\u{202B}abc \u{2028}def\u{202C}";
        let hard = "\u{202B}abc \ndef\u{202C}";
        let at_soft = fonts.shaped(soft, &style);
        let at_hard = fonts.shaped(hard, &style);
        let sep_soft = soft.find('\u{2028}').unwrap();
        let line1_start = sep_soft + '\u{2028}'.len_utf8();
        let soft_glyphs: Vec<_> = {
            let shape = &fonts.shapes.entries[at_soft as usize];
            fonts.shapes.glyphs[shape.glyphs.clone()]
                .iter()
                .map(|g| (g.line, g.at, g.rtl))
                .collect()
        };
        assert!(soft_glyphs.iter().any(|&(l, _, _)| l == 0));
        assert!(
            soft_glyphs
                .iter()
                .any(|&(l, at, _)| l == 1 && at == line1_start as u32),
            "line 1 glyph offsets must be paragraph-relative: {soft_glyphs:?}"
        );
        // `line_of` splits on both `\n` and `\u{2028}`.
        assert_eq!(line_of(soft, 0), (0, 0..sep_soft));
        assert_eq!(line_of(soft, line1_start), (1, line1_start..soft.len()));
        assert_eq!(line_of(hard, 0).0, 0);

        // Two Arabic behs separated by `\u{2028}` must shape identically to `\n` (isolated forms),
        // never joining across the visual line break as `"بب"` does.
        let joined = fonts.shaped("بب", &style);
        let soft_ar = fonts.shaped("ب\u{2028}ب", &style);
        let hard_ar = fonts.shaped("ب\nب", &style);
        let glyph_ids = |entry: u32| -> Vec<Option<u32>> {
            let shape = &fonts.shapes.entries[entry as usize];
            fonts.shapes.glyphs[shape.glyphs.clone()]
                .iter()
                .map(|g| g.glyph)
                .collect()
        };
        assert_eq!(glyph_ids(soft_ar), glyph_ids(hard_ar));
        assert_ne!(glyph_ids(soft_ar), glyph_ids(joined));
        let _ = at_hard;
    }

    /// `Fonts::selection` emits coalesced spans per visual run, splitting mixed BiDi selections
    /// across the visual discontinuity and allocating nothing once warm.
    #[test]
    fn selection_splits_bidi_runs_and_allocates_nothing_when_warm() {
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let style = TextStyle {
            font: None,
            size: 20.0,
            color: Vec4::ONE,
            align: [Align::Start; 2],
        };
        let mut spans = Vec::new();

        // Pure LTR collapses into one contiguous span matching `caret`.
        let ltr = "hello world";
        fonts.selection(ltr, &style, 0.0, 2..7, &mut spans);
        assert_eq!(spans.len(), 1);
        let c0 = fonts.caret(ltr, &style, 0.0, 2);
        let c1 = fonts.caret(ltr, &style, 0.0, 7);
        assert!((spans[0].0 - c0).abs() < 1e-3, "{spans:?} vs {c0}");
        assert!((spans[0].1 - c1).abs() < 1e-3, "{spans:?} vs {c1}");

        // Mixed LTR + Hebrew: visual order is "abc " | "גבא". Selecting logical "bc אב"
        // (bytes 1..8) selects "bc " on the left and "בא" on the right, skipping "ג" in between.
        let mixed = "abc אבג";
        let end_bet = "abc אב".len();
        fonts.selection(mixed, &style, 0.0, 1..end_bet, &mut spans);
        assert_eq!(spans.len(), 2, "two disjoint visual runs: {spans:?}");
        assert!(spans[0].0 < spans[0].1);
        assert!(spans[0].1 < spans[1].0, "unselected ג leaves a visual gap");
        assert!(spans[1].0 < spans[1].1);

        // Warmed selection allocates nothing.
        let (allocations, ()) = crate::allocations::counted(|| {
            fonts.selection(mixed, &style, 0.0, 1..end_bet, &mut spans);
        });
        assert_eq!(allocations, 0);
    }
}
