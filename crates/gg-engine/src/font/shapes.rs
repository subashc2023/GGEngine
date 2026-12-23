//! Text shaped, in ems, and kept between frames, so text drawn again isn't shaped again.
//!
//! A line is shaped in pieces of one face, one script and one direction, in the order they're
//! shown, left to right. gg-bidi resolves its directions, as the text's first strong character sets
//! the direction of all its lines.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};

use gg_bidi::{Bidi, Class};
use gg_core::math::Vec2;
use harfrust::{Direction, ShapeOptions, Tag, UnicodeBuffer};
use skrifa::charmap::Charmap;
use skrifa::{FontRef, MetadataProvider};

#[cfg(doc)]
use super::Fonts;
use super::face::{self, Face};
use super::pages::{self, Pages};
use super::{Chain, FaceId, ICONS_FACE, MOST_CHAIN, icons};
use crate::ecs::hasher::{Keyed, Mixed};

/// Frames a shaped text is kept unused before its room is taken back.
pub(super) const KEPT_FRAMES: u64 = 60;

/// The most bytes of text a context lays out in a frame, found kept or shaped: 1 MiB.
///
/// A text that would take the frame past it draws nothing that frame, and warns
/// `engine.too_much_text` once a run. Texts kept past it, in bytes or glyphs, keep only those the
/// ending frame drew.
pub(super) const MOST_FRAME_TEXT: usize = 1 << 20;

/// Texts shaped in recent frames, so text drawn again isn't shaped again.
///
/// Each is kept by its font and text, in ems, apart from size, color, alignment and transform. A
/// text unused for [`KEPT_FRAMES`] frames leaves. Past [`MOST_FRAME_TEXT`] glyphs or bytes kept, a
/// frame's end keeps only the texts that frame drew. Texts, glyphs and lines live in shared arenas,
/// compacted into spares once more than half of any is left over. So it allocates nothing once its
/// arenas and spares have grown to what recent frames drew.
#[derive(Default)]
pub(super) struct Shapes {
    /// Counts [`Fonts::place`] calls: frames.
    frame: u64,
    /// The key each kept text hashes to, to its entry. Its key is keyed, so it needs no more.
    by_key: HashMap<u64, u32, Mixed>,
    pub(super) keyed: Keyed,
    pub(super) entries: Vec<Kept>,
    /// Entries not in use.
    free: Vec<u32>,
    pub(super) texts: String,
    pub(super) glyphs: Vec<Shaped>,
    /// Each line's width in ems.
    pub(super) widths: Vec<f32>,
    /// The glyphs entries in use hold. The rest of `glyphs` is left over.
    pub(super) live: usize,
    /// The bytes of `texts`, and the lines of `widths`, entries in use hold, like `live`.
    pub(super) live_text: usize,
    live_widths: usize,
    spare_texts: String,
    spare_glyphs: Vec<Shaped>,
    spare_widths: Vec<f32>,
}

/// A text shaped: its key, the face it's shaped in first, whether it runs right to left, and its
/// ranges in the arenas. `used` is the last frame that drew it; `None` while not in use.
pub(super) struct Kept {
    key: u64,
    pub(super) face: FaceId,
    pub(super) rtl: bool,
    text: Range<usize>,
    pub(super) glyphs: Range<usize>,
    pub(super) widths: Range<usize>,
    pub(super) used: Option<u64>,
}

/// A glyph shaped, in ems: its advance, its offset from the pen, its line, and which glyph it is.
///
/// A line's glyphs are in the order they're shown, left to right.
#[derive(Clone, Copy)]
pub(super) struct Shaped {
    pub(super) advance: f32,
    pub(super) offset: Vec2,
    pub(super) line: u32,
    /// Where its cluster's characters start in the whole text, in bytes.
    pub(super) at: u32,
    /// Its place in [`Pages::glyphs`]. `None` draws nothing: whitespace or a control character
    /// that no font has.
    pub(super) glyph: Option<u32>,
    /// Whether its piece runs right to left, so its cluster's characters go from its right.
    pub(super) rtl: bool,
}

impl Shapes {
    /// The entry holding `text` shaped in face `face` first, if kept, marked used this frame.
    pub(super) fn find(&mut self, key: u64, face: FaceId, text: &str) -> Option<u32> {
        let &at = self.by_key.get(&key)?;
        let shape = &mut self.entries[at as usize];
        if shape.face != face || self.texts[shape.text.clone()] != *text {
            return None;
        }
        shape.used = Some(self.frame);
        Some(at)
    }

    /// The entry holding `text` shaped by `shaper`, shaped now unless it's kept.
    pub(super) fn of(&mut self, shaper: &mut Shaper<'_>, text: &str) -> u32 {
        let face = shaper.chain.first();
        let key = self.keyed.hash_one((face, text));
        if let Some(at) = self.find(key, face, text) {
            return at;
        }
        let _zone = gg_core::zone!();
        let from = (self.glyphs.len(), self.widths.len());
        let rtl = shaper.shape(text, (&mut self.glyphs, &mut self.widths));
        self.keep(key, face, rtl, text, from);
        self.by_key[&key]
    }

    /// Keeps the glyphs and lines shaped last, from `glyphs` and `widths` on, as `text` shaped in
    /// face `face` first, running right to left if `rtl`.
    pub(super) fn keep(
        &mut self,
        key: u64,
        face: FaceId,
        rtl: bool,
        text: &str,
        (glyphs, widths): (usize, usize),
    ) {
        let start = self.texts.len();
        self.texts.push_str(text);
        let shape = Kept {
            key,
            face,
            rtl,
            text: start..self.texts.len(),
            glyphs: glyphs..self.glyphs.len(),
            widths: widths..self.widths.len(),
            used: Some(self.frame),
        };
        self.live += shape.glyphs.len();
        self.live_text += shape.text.len();
        self.live_widths += shape.widths.len();
        // A key another text hashes to too gives its entry to the text drawn now.
        if let Some(&at) = self.by_key.get(&key) {
            let old = &mut self.entries[at as usize];
            self.live -= old.glyphs.len();
            self.live_text -= old.text.len();
            self.live_widths -= old.widths.len();
            *old = shape;
            return;
        }
        let at = match self.free.pop() {
            Some(at) => {
                self.entries[at as usize] = shape;
                at
            }
            None => {
                self.entries.push(shape);
                self.make_room();
                u32::try_from(self.entries.len() - 1).expect("fewer than 2^32 texts")
            }
        };
        self.by_key.insert(key, at);
    }

    /// Gives `by_key` twice the room of the most entries, plus one, so it never grows again
    /// until `entries` does.
    ///
    /// Each removal can leave a tombstone that takes a free bucket until the next rehash. Once
    /// the free buckets run out, std's hashbrown rehashes in place, without allocating, only while
    /// the table is at most half full. Past half, it grows instead. A text drawn new each frame,
    /// such as a counter, inserts and removes a key a frame, so a table between half and full grew
    /// once in some steady frame, by where its keys hashed.
    fn make_room(&mut self) {
        let room = 2 * (self.entries.len() + 1);
        self.by_key.reserve(room.saturating_sub(self.by_key.len()));
    }

    /// Ends a frame: texts unused for [`KEPT_FRAMES`] leave, and the arenas are compacted once
    /// more than half of any of them is left over.
    ///
    /// Past [`MOST_FRAME_TEXT`] glyphs or bytes kept, the texts the ending frame didn't draw leave
    /// too. A frame lays out at most that many bytes, so what's kept stays under twice it, in
    /// bytes, and in glyphs for fonts of at most a glyph a byte.
    pub(super) fn end_frame(&mut self) {
        let ending = self.frame;
        self.frame += 1;
        let frame = self.frame;
        let full = self.live.max(self.live_text) > MOST_FRAME_TEXT;
        let leaves = |used: u64| used + KEPT_FRAMES < frame || (full && used < ending);
        for (at, shape) in (0..).zip(&mut self.entries) {
            if shape.used.is_some_and(leaves) {
                shape.used = None;
                self.by_key.remove(&shape.key);
                self.live -= shape.glyphs.len();
                self.live_text -= shape.text.len();
                self.live_widths -= shape.widths.len();
                self.free.push(at);
            }
        }
        let over = |arena: usize, live: usize| arena > 2 * live.max(256);
        if over(self.glyphs.len(), self.live)
            || over(self.texts.len(), self.live_text)
            || over(self.widths.len(), self.live_widths)
        {
            self.compact();
        }
    }

    /// Moves the entries in use into the spare arenas, in order, and swaps them in.
    fn compact(&mut self) {
        let (texts, glyphs, widths) = (
            &mut self.spare_texts,
            &mut self.spare_glyphs,
            &mut self.spare_widths,
        );
        texts.clear();
        glyphs.clear();
        widths.clear();
        for shape in self.entries.iter_mut().filter(|shape| shape.used.is_some()) {
            let start = texts.len();
            texts.push_str(&self.texts[shape.text.clone()]);
            shape.text = start..texts.len();
            let start = glyphs.len();
            glyphs.extend_from_slice(&self.glyphs[shape.glyphs.clone()]);
            shape.glyphs = start..glyphs.len();
            let start = widths.len();
            widths.extend_from_slice(&self.widths[shape.widths.clone()]);
            shape.widths = start..widths.len();
        }
        std::mem::swap(&mut self.texts, texts);
        std::mem::swap(&mut self.glyphs, glyphs);
        std::mem::swap(&mut self.widths, widths);
    }

    /// Forgets every text, as when a font's glyphs or the fallback fonts change.
    pub(super) fn forget(&mut self) {
        self.by_key.clear();
        self.free.clear();
        self.free.extend(0..self.entries.len() as u32);
        for shape in &mut self.entries {
            shape.used = None;
        }
        self.texts.clear();
        self.glyphs.clear();
        self.widths.clear();
        self.live = 0;
        self.live_text = 0;
        self.live_widths = 0;
    }
}

/// What a text is shaped by: its chain of faces, the faces, the glyphs they've been shaped into,
/// and what shaping reuses.
pub(super) struct Shaper<'a> {
    pub(super) chain: Chain,
    pub(super) faces: &'a mut [Option<Face>],
    pub(super) pages: &'a mut Pages,
    pub(super) scratch: &'a mut Scratch,
}

/// What shaping reuses between texts, so it allocates nothing once it has shaped a line as long.
#[derive(Default)]
pub(crate) struct Scratch {
    buffer: Option<UnicodeBuffer>,
    bidi: Bidi,
    /// A line's runs of one face, in text order: where each starts, and its face.
    faces: Vec<(usize, FaceId)>,
    /// A line's runs of one script, in text order, as `faces`.
    scripts: Vec<(usize, gg_bidi::Script)>,
    /// A line's pieces, in the order they're shown.
    pieces: Vec<Piece>,
    /// What each byte's cluster advances the pen, as [`Fonts::wrap`] reads a text.
    pub(super) advances: Vec<f32>,
    /// Sorted unique cluster start byte offsets for a line, reused by [`Fonts::selection`].
    pub(super) cluster_starts: Vec<u32>,
    /// Whether the paragraph being shaped has no small letter: see [`face::features`].
    capitals: bool,
}

/// Bytes of a line in one face, one script and one direction.
struct Piece {
    bytes: Range<usize>,
    face: FaceId,
    script: gg_bidi::Script,
    rtl: bool,
}

impl Shaper<'_> {
    /// Shapes `text`, appending its glyphs and each line's width, in ems, to `into`. Returns
    /// whether it runs right to left, by its first strong character.
    pub(super) fn shape(&mut self, text: &str, into: (&mut Vec<Shaped>, &mut Vec<f32>)) -> bool {
        let (glyphs, widths) = into;
        let rtl = super::right_to_left(text);
        let way = match rtl {
            true => gg_bidi::Direction::RightToLeft,
            false => gg_bidi::Direction::LeftToRight,
        };
        let mut para_start = 0usize;
        let mut number = 0u32;
        for raw_para in text.split('\n') {
            let para_offset = para_start;
            para_start += raw_para.len() + 1;
            let paragraph = raw_para.strip_suffix('\r').unwrap_or(raw_para);
            // By the paragraph, not the line, so that wrapping it changes no glyph's width.
            self.scratch.capitals = !paragraph.contains(char::is_lowercase);
            if !paragraph.contains('\u{2028}') {
                self.pieces(paragraph, way);
                let mut width = 0.0;
                for at in 0..self.scratch.pieces.len() {
                    width += self.shape_piece(paragraph, at, (&mut *glyphs, (para_offset, number)));
                }
                widths.push(width);
                number += 1;
                continue;
            }
            // Whole-paragraph UAX #9 resolution through rule I2, then per-visual-line L1/L2
            // reordering and shaping bounded to each visual line so Arabic letters do not join
            // across wrapped lines.
            self.scratch.bidi.resolve_paragraphs(paragraph, Some(way));
            let mut v_start = 0usize;
            let sep_len = '\u{2028}'.len_utf8();
            for visual in paragraph.split('\u{2028}') {
                let v_end = v_start + visual.len();
                self.pieces_for_visual_line(visual, v_start..v_end);
                let mut width = 0.0;
                for at in 0..self.scratch.pieces.len() {
                    width += self.shape_piece(
                        visual,
                        at,
                        (&mut *glyphs, (para_offset + v_start, number)),
                    );
                }
                widths.push(width);
                number += 1;
                v_start = v_end + sep_len;
            }
        }
        rtl
    }

    /// Splits `line` into pieces, in the order they're shown, in a paragraph with base direction
    /// `way`.
    fn pieces(&mut self, line: &str, way: gg_bidi::Direction) {
        let Scratch {
            bidi,
            faces,
            scripts,
            pieces,
            ..
        } = &mut *self.scratch;
        pieces.clear();
        if line.is_empty() {
            return;
        }
        faces.clear();
        itemize(self.faces, &self.chain, line, |at, face| {
            faces.push((at, face))
        });
        scripts.clear();
        gg_bidi::script_runs(line, |bytes, script| scripts.push((bytes.start, script)));
        bidi.resolve(line, Some(way));
        for run in bidi.runs() {
            let (from, rtl) = (pieces.len(), run.level % 2 == 1);
            let mut at = run.bytes.start;
            while at < run.bytes.end {
                let (face, face_end) = run_at(faces, at, line.len());
                let (script, script_end) = run_at(scripts, at, line.len());
                let end = face_end.min(script_end).min(run.bytes.end);
                pieces.push(Piece {
                    bytes: at..end,
                    face,
                    script,
                    rtl,
                });
                at = end;
            }
            // A right-to-left run shows its pieces from its end.
            if rtl {
                pieces[from..].reverse();
            }
        }
    }

    /// Splits a soft-wrapped `visual` line (`v_range` in the last `bidi.resolve_paragraphs`
    /// paragraph) into pieces in display order, with `Piece::bytes` relative to `visual`.
    fn pieces_for_visual_line(&mut self, visual: &str, v_range: Range<usize>) {
        let Scratch {
            bidi,
            faces,
            scripts,
            pieces,
            ..
        } = &mut *self.scratch;
        pieces.clear();
        if visual.is_empty() {
            return;
        }
        faces.clear();
        itemize(self.faces, &self.chain, visual, |at, face| {
            faces.push((at, face))
        });
        scripts.clear();
        gg_bidi::script_runs(visual, |bytes, script| scripts.push((bytes.start, script)));
        for run in bidi.line_runs(v_range.clone()) {
            let (from, rtl) = (pieces.len(), run.level % 2 == 1);
            let run_start = run.bytes.start - v_range.start;
            let run_end = run.bytes.end - v_range.start;
            let mut at = run_start;
            while at < run_end {
                let (face, face_end) = run_at(faces, at, visual.len());
                let (script, script_end) = run_at(scripts, at, visual.len());
                let end = face_end.min(script_end).min(run_end);
                pieces.push(Piece {
                    bytes: at..end,
                    face,
                    script,
                    rtl,
                });
                at = end;
            }
            // A right-to-left run shows its pieces from its end.
            if rtl {
                pieces[from..].reverse();
            }
        }
    }

    /// Shapes the piece of `line` at `at` in the line's pieces, appending its glyphs to `into`'s
    /// with its line's start in the text and number. Returns its width in ems.
    fn shape_piece(
        &mut self,
        line: &str,
        at: usize,
        (glyphs, (line_start, number)): (&mut Vec<Shaped>, (usize, u32)),
    ) -> f32 {
        let piece = &self.scratch.pieces[at];
        let (bytes, face_id, script, rtl) =
            (piece.bytes.clone(), piece.face, piece.script, piece.rtl);
        let mut push = |pages: &mut Pages, glyph: Option<(FaceId, u32)>, byte, advance, offset| {
            glyphs.push(Shaped {
                advance,
                offset,
                line: number,
                at: (line_start + byte) as u32,
                glyph: glyph.map(|(face, id)| pages.glyph(pages::key(face, id))),
                rtl,
            });
            advance
        };
        if face_id == ICONS_FACE {
            let icons = line[bytes.clone()].char_indices();
            let mut shaped = |(byte, character)| {
                let (id, advance) = icons::glyph_of(character).unwrap_or((0, 0.0));
                let glyph = Some((ICONS_FACE, id));
                push(self.pages, glyph, bytes.start + byte, advance, Vec2::ZERO)
            };
            return match rtl {
                true => icons.rev().map(&mut shaped).sum(),
                false => icons.map(&mut shaped).sum(),
            };
        }
        let first = self.chain.first();
        let read = &mut self.faces[face_id as usize];
        let face = read.get_or_insert_with(|| face::OWN[face_id as usize].load());
        let units = face.units_per_em;
        let script = harfrust::Script::from_iso15924_tag(Tag::new(&script.tag()));
        let script = script.unwrap_or(harfrust::script::UNKNOWN);
        let direction = match rtl {
            true => Direction::RightToLeft,
            false => Direction::LeftToRight,
        };
        let capitals = self.scratch.capitals;
        let features = face::features(script, capitals);
        let Some((font, data, plan)) = face.shaping(script, direction, capitals) else {
            return 0.0;
        };
        let mut unshaped = self.scratch.buffer.take().unwrap_or_default();
        unshaped.push_str(&line[bytes.clone()]);
        unshaped.set_pre_context(&line[..bytes.start]);
        unshaped.set_post_context(&line[bytes.end..]);
        // Set as the plan was made for, because shaping checks it.
        unshaped.set_direction(direction);
        unshaped.set_script(script);
        let options = ShapeOptions::new().plan(Some(plan)).features(features);
        let shaped = panic::catch_unwind(AssertUnwindSafe(|| {
            let shaper = data.shaper(&font).build();
            shaper.shape(unshaped, options)
        }));
        let Ok(shaped) = shaped else {
            return 0.0;
        };
        let mut width = 0.0;
        for (info, at) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            let byte = bytes.start + info.cluster as usize;
            // A character no face has went to the text's own, whose `.notdef` draws for it.
            let glyph = match info.glyph_id {
                0 if line[byte..].starts_with(|c: char| c.is_whitespace() || c.is_control()) => {
                    None
                }
                0 => Some((first, 0)),
                id => Some((face_id, id)),
            };
            let advance = at.x_advance as f32 / units;
            let mut offset = Vec2::new(at.x_offset as f32, at.y_offset as f32) / units;
            if capitals && line[byte..].starts_with(['‹', '›', '«', '»']) {
                offset.y += face::raised(&font, info.glyph_id) / units;
            }
            width += push(self.pages, glyph, byte, advance, offset);
        }
        self.scratch.buffer = Some(shaped.clear());
        width
    }
}

/// The value of the run of `runs` that holds byte `at`, and where that run ends: the next run's
/// start, or `end`.
fn run_at<T: Copy>(runs: &[(usize, T)], at: usize, end: usize) -> (T, usize) {
    let next = runs.partition_point(|&(start, _)| start <= at);
    let ends = runs.get(next).map_or(end, |&(start, _)| start);
    (runs[next - 1].1, ends)
}

/// Gives each run of `line`'s characters drawn from one face of `chain`, in order: where it starts
/// and its face.
///
/// A character draws from the first face that has it, with two exceptions that keep a piece of one
/// face whole:
///
/// - A mark or a joiner (bidirectional class NSM or BN) stays in the face of the character before
///   it.
/// - A character of no script of its own (Common or Inherited), such as a space, a digit or
///   punctuation, stays in that face if the face has it.
///
/// A character no face has goes to the chain's first face, which draws its `.notdef`.
fn itemize(faces: &[Option<Face>], chain: &Chain, line: &str, mut run: impl FnMut(usize, FaceId)) {
    let chained = chain.faces();
    // Each face's character map, read as first needed.
    let mut maps: [Option<Option<Charmap<'_>>>; MOST_CHAIN] = Default::default();
    let mut has = |at: usize, character: char| {
        let face = chained[at];
        if face == ICONS_FACE {
            return icons::glyph_of(character).is_some();
        }
        let map = maps[at].get_or_insert_with(|| {
            let bytes = match faces.get(face as usize) {
                Some(Some(read)) => &*read.bytes,
                _ => face::OWN.get(face as usize)?.file,
            };
            Some(FontRef::new(bytes).ok()?.charmap())
        });
        map.as_ref().is_some_and(|map| map.map(character).is_some())
    };
    let mut current = None;
    for (byte, character) in line.char_indices() {
        let kept = current.filter(|&at| {
            matches!(gg_bidi::class(character), Class::NSM | Class::BN)
                || matches!(
                    gg_bidi::script(character),
                    gg_bidi::Script::COMMON | gg_bidi::Script::INHERITED
                ) && has(at, character)
        });
        let at = kept.unwrap_or_else(|| {
            (0..chained.len())
                .find(|&at| has(at, character))
                .unwrap_or(0)
        });
        if current != Some(at) {
            run(byte, chained[at]);
            current = Some(at);
        }
    }
}
