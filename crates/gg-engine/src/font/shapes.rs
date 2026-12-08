//! Text shaped, in ems, and kept between frames, so text drawn again isn't shaped again.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};

use gg_core::math::Vec2;
use harfrust::{Direction, Feature, ShapeOptions, ShapePlan, ShaperData, Tag, UnicodeBuffer};
use skrifa::FontRef;

#[cfg(doc)]
use super::Fonts;
use super::baked::{Baked, Placed};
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

/// A text shaped in a font: its key, the font baked (`None` for Inter), and its ranges in the
/// arenas. `used` is the last frame that drew it; `None` while not in use.
pub(super) struct Kept {
    key: u64,
    font: Option<u32>,
    text: Range<usize>,
    pub(super) glyphs: Range<usize>,
    pub(super) widths: Range<usize>,
    pub(super) used: Option<u64>,
}

/// A glyph shaped, in ems: its advance, its offset from the pen, its line and its place in the
/// field (`None` if it draws nothing).
#[derive(Clone, Copy)]
pub(super) struct Shaped {
    pub(super) advance: f32,
    pub(super) offset: Vec2,
    pub(super) line: u32,
    /// Where its character starts in the whole text, in bytes, for drawing only a text's start.
    pub(super) at: u32,
    pub(super) placed: Option<Placed>,
}

impl Shapes {
    /// The entry holding `text` in `font`, if kept, marked used this frame.
    pub(super) fn find(&mut self, key: u64, font: Option<u32>, text: &str) -> Option<u32> {
        let &at = self.by_key.get(&key)?;
        let shape = &mut self.entries[at as usize];
        if shape.font != font || self.texts[shape.text.clone()] != *text {
            return None;
        }
        shape.used = Some(self.frame);
        Some(at)
    }

    /// The entry holding `text` in `font`, which `baked` is, shaped now unless it's kept.
    pub(super) fn of(
        &mut self,
        baked: &Baked,
        font: Option<u32>,
        text: &str,
        buffer: &mut Option<UnicodeBuffer>,
    ) -> u32 {
        let key = self.keyed.hash_one((font, text));
        if let Some(at) = self.find(key, font, text) {
            return at;
        }
        let from = (self.glyphs.len(), self.widths.len());
        shape(baked, text, buffer, (&mut self.glyphs, &mut self.widths));
        self.keep(key, font, text, from);
        self.by_key[&key]
    }

    /// Keeps the glyphs and lines shaped last, from `glyphs` and `widths` on, as `text` in `font`.
    pub(super) fn keep(
        &mut self,
        key: u64,
        font: Option<u32>,
        text: &str,
        (glyphs, widths): (usize, usize),
    ) {
        let start = self.texts.len();
        self.texts.push_str(text);
        let shape = Kept {
            key,
            font,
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

    /// Forgets every text, as when a font's glyphs change.
    #[cfg(feature = "dev")]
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

/// Shapes `text` in `baked`, appending its glyphs and each line's width, in ems, to `into`.
///
/// `buffer` is what shaping takes and gives back between texts.
pub(super) fn shape(
    baked: &Baked,
    text: &str,
    buffer: &mut Option<UnicodeBuffer>,
    (glyphs, widths): (&mut Vec<Shaped>, &mut Vec<f32>),
) {
    let font = FontRef::new(&baked.bytes).expect("it read as it baked");
    let shaper = baked.shaping.shaper(&font).build();
    let features = features();
    let units = baked.units_per_em;
    let mut unshaped = buffer.take().unwrap_or_default();
    let mut start = 0;
    for (number, line) in (0..).zip(text.split('\n')) {
        let line_start = start;
        start += line.len() + 1;
        let line = line.strip_suffix('\r').unwrap_or(line);
        unshaped.push_str(line);
        // Set as the plan was made for, because shaping checks it.
        unshaped.set_direction(Direction::LeftToRight);
        unshaped.set_script(harfrust::script::LATIN);
        let options = ShapeOptions::new().plan(Some(&baked.plan));
        let shaped = shaper.shape(unshaped, options.features(&features));
        let mut width = 0.0;
        for (info, at) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            // An icon isn't in the font's file, so to the shaper it's missing.
            let icon = (info.glyph_id == 0).then(|| baked.icon(line, info.cluster));
            let (id, advance) =
                (icon.flatten()).unwrap_or((info.glyph_id, at.x_advance as f32 / units));
            width += advance;
            glyphs.push(Shaped {
                advance,
                offset: Vec2::new(at.x_offset as f32 / units, at.y_offset as f32 / units),
                line: number,
                at: (line_start + info.cluster as usize) as u32,
                placed: baked.placed(id, line, info.cluster),
            });
        }
        widths.push(width);
        unshaped = shaped.clear();
    }
    *buffer = Some(unshaped);
}

/// Features text is shaped without: glyph substitutions the field may lack (ligatures, contextual
/// alternates).
///
/// Kerning and mark positioning stay.
pub(super) fn features() -> [Feature; 5] {
    let off = |tag: &[u8; 4]| Feature::new(Tag::new(tag), 0, ..);
    [
        off(b"liga"),
        off(b"clig"),
        off(b"dlig"),
        off(b"calt"),
        off(b"rlig"),
    ]
}

/// What shapes left-to-right Latin text in the font in `bytes`, without [`features`].
///
/// The error says what's wrong with the font, a panic in reading it included.
pub(super) fn shaping(bytes: &[u8]) -> std::result::Result<(ShaperData, ShapePlan), String> {
    // harfrust can panic on a malformed font. The panic is the file's doing.
    let shaping = panic::catch_unwind(AssertUnwindSafe(|| {
        let font = FontRef::new(bytes).map_err(|error| error.to_string())?;
        let shaping = ShaperData::new(&font);
        let shaper = shaping.shaper(&font).build();
        let direction = Direction::LeftToRight;
        let latin = Some(harfrust::script::LATIN);
        let plan = ShapePlan::new(&shaper, direction, latin, None, &features());
        Ok((shaping, plan))
    }));
    shaping.unwrap_or_else(|_| Err("its reading panicked on it".to_owned()))
}
