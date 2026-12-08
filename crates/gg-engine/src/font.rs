//! Fonts: TrueType and OpenType files that layers load or text names, and the engine's own, Inter.
//!
//! Each font bakes on load into a field: a data texture of multi-channel signed distance fields.
//! The field holds one per glyph of Windows-1252's printable characters, so glyphs draw crisp at
//! any size. [`Context::draw_text`] and, for a [`Text`], the world shape text with kerning, lay it
//! out in lines, and draw it as those glyphs.
//!
//! What text costs is bounded whoever wrote it, a stranger's world included. A text draws at most
//! its first [`MOST_TEXT`] bytes, and a frame at most [`MOST_FRAME_TEXT`] bytes of text.
//!
//! [`Context::draw_text`]: crate::Context::draw_text

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::mem;
use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;
use std::vec::Drain;

use fdsm::bezier::scanline::FillRule;
use fdsm::bezier::{Point, Segment};
use fdsm::correct_error::{ErrorCorrectionConfig, correct_error_mtsdf};
use fdsm::generate::generate_mtsdf;
use fdsm::render::correct_sign_mtsdf;
use fdsm::shape::{Contour, Shape};
use gg_core::math::{Mat4, Vec2, Vec4};
use gg_core::{Error, Result};
use gg_renderer::{Glyph, MAX_TEXTURE_SIZE, Texels, Texture, Textures};
use harfrust::{Direction, Feature, ShapeOptions, ShapePlan, ShaperData, Tag, UnicodeBuffer};
use image::{ImageBuffer, Rgba};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use tracing::{debug, warn};

use crate::ecs::hasher::{Keyed, Mixed};
use crate::package::{self, Files};
use crate::{Component, EntityId, Reflect, dirs, jobs};

/// The engine's font, for text that names none: Inter regular, with tabular digits, like the UI.
pub(crate) static INTER: &[u8] = include_bytes!("../assets/fonts/Inter/Inter-Regular.ttf");

/// A font that [`Context::add_font`](crate::Context::add_font) or named text loaded.
///
/// It is the font's index in its context, held by [`TextStyle`] and [`Text`]. Scenes, recordings,
/// snapshots and the tool API name it like a texture: by asset ID, else by path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Font(u32);

impl Font {
    pub(crate) fn new(index: usize) -> Self {
        Self(u32::try_from(index).expect("fewer than 2^32 fonts"))
    }

    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// How text is drawn: font, size, color, and which point of it is its origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    /// `None` is the engine's own, Inter.
    pub font: Option<Font>,
    /// The font's em, in the drawn space's units after its transform. Baselines are about 1.2 of
    /// it apart.
    pub size: f32,
    /// In linear RGBA, alpha not multiplied in.
    pub color: Vec4,
    /// The point of the text's box at its origin, across then down.
    ///
    /// Across: left, middle or right, for every line alike. Down: top, middle or bottom of the
    /// box. The box runs from the first line's ascent to the last line's descent.
    pub align: [Align; 2],
}

/// What text on the canvas adds to its [`TextStyle`]: spacing, a fade, an outline and a shadow.
///
/// `TextEffects::default()` adds nothing. Its lengths are in ems, so they scale with the text. An
/// outline, or a shadow's grown edge, reaches about 0.07 em, as far as a font's field does: a
/// [`Panel`](crate::Panel) with soft edges makes a wider glow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextEffects {
    /// How much more room is between letters. 0.1 to 0.3 opens up small capitals, and a little
    /// below 0 tightens a large title.
    pub tracking: f32,
    /// How far apart baselines are. 0 is the font's own distance, about 1.2.
    pub line: f32,
    /// What the text's alpha is scaled by at its box's top, then its bottom, as at a scrolling
    /// list's edge. Each line takes one value, its middle's.
    pub fade: [f32; 2],
    /// How far the outline reaches past the letters. 0 has none.
    pub outline: f32,
    /// The outline's linear RGBA. It's left out under the letters, so a text whose colors' alphas
    /// fade alike fades as one.
    pub outline_color: Vec4,
    /// How far the shadow is set off from the letters, across then up. At 0 it's a glow.
    pub shadow: Vec2,
    /// How far the shadow's edge fades to each side.
    pub shadow_softness: f32,
    /// The shadow's linear RGBA. An alpha of 0 has none. It falls from the letters and the outline,
    /// under all of them.
    pub shadow_color: Vec4,
}

impl Default for TextEffects {
    fn default() -> Self {
        Self {
            tracking: 0.0,
            line: 0.0,
            fade: [1.0; 2],
            outline: 0.0,
            outline_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            shadow: Vec2::ZERO,
            shadow_softness: 0.0,
            shadow_color: Vec4::ZERO,
        }
    }
}

/// A text's glyphs drawn once in one color: its shadow's, its outline's or its own.
struct Coat {
    color: Vec4,
    /// In ems, across then up.
    set_off: Vec2,
    /// [`Glyph`]'s.
    grow: f32,
    softness: f32,
    under: Option<f32>,
}

impl TextEffects {
    /// What draws a text of `color`, the undermost first.
    ///
    /// Each coat goes under the whole text, so no letter's outline covers its neighbor.
    fn coats(&self, color: Vec4) -> impl Iterator<Item = Coat> {
        let texels = |ems: f32| ems.max(0.0) * EM as f32;
        let own = Coat {
            color,
            set_off: Vec2::ZERO,
            grow: 0.0,
            softness: 0.0,
            under: None,
        };
        let outline = texels(self.outline);
        let shadow = (self.shadow_color.w > 0.0).then(|| Coat {
            color: self.shadow_color,
            set_off: self.shadow,
            grow: outline,
            softness: texels(self.shadow_softness),
            under: None,
        });
        let outline = (outline > 0.0 && self.outline_color.w > 0.0).then(|| Coat {
            color: self.outline_color,
            grow: outline,
            under: Some(color.w),
            ..own
        });
        shadow.into_iter().chain(outline).chain([own])
    }
}

/// Where along a text box's axis its origin is: [`TextStyle::align`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum Align {
    /// Its left, or its top.
    #[default]
    Start,
    /// Its middle.
    Center,
    /// Its right, or its bottom.
    End,
}

/// Text the world draws at its entity.
///
/// Like [`Context::draw_text`](crate::Context::draw_text) with a [`TextStyle`] of its fields.
/// Glyphs lie in the transform's XY plane facing +Z, like a sprite. Picking them finds the entity.
/// Default: "Text" in the engine's font, an em a unit tall, white, centered.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct Text {
    /// What it says. `\n` ends a line. Only its first 64 KiB draw.
    #[reflect(default = String::from("Text"))]
    pub text: String,
    /// The font, by ID or path. None is the engine's own, Inter.
    pub font: Option<Font>,
    /// How tall the font's em is, in the transform's units.
    #[reflect(min = 0.0, default = 1.0)]
    pub size: f32,
    /// In linear RGBA, alpha not multiplied in.
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
    /// Which point of the box is at the entity's origin, across then down: start, middle or end.
    #[reflect(default = CENTERED)]
    pub align: [Align; 2],
}

/// Where a text's origin is by default: the middle of its box, both ways.
const CENTERED: [Align; 2] = [Align::Center; 2];

impl Default for Text {
    fn default() -> Self {
        Self {
            text: "Text".to_owned(),
            font: None,
            size: 1.0,
            color: Vec4::ONE,
            align: CENTERED,
        }
    }
}

impl Text {
    /// How it's drawn.
    pub fn style(&self) -> TextStyle {
        TextStyle {
            font: self.font,
            size: self.size,
            color: self.color,
            align: self.align,
        }
    }
}

/// Texels an em spans in a field.
///
/// Text above about this many pixels keeps corners and curves. Windows-1252's glyphs fit a field
/// about 1,024 texels square.
const EM: f64 = 48.0;

/// How far a field's distances reach, in texels.
///
/// They run from `-RANGE / 2` outside a glyph's edge to `RANGE / 2` inside, held as 0 to 1. Cells
/// reach as far past the outline, so the field fades out before the edge. Text down to an em of
/// `EM / RANGE` pixels keeps a pixel to smooth edges over.
const RANGE: f64 = 8.0;

/// Texels between cells, holding the farthest outside a glyph.
///
/// So a linear sampler at one cell's edge takes nothing of another's.
const GAP: u32 = 1;

/// The most bytes a font's file may hold, above the largest (CJK) fonts' some 20 MiB.
const MAX_FILE: u64 = 1 << 28;

/// Windows-1252's characters that aren't Latin-1's. A field also holds printable ASCII and Latin-1.
const WINDOWS_1252: [char; 27] = [
    '€', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', 'Ž', '‘', '’', '“', '”', '•', '–',
    '—', '˜', '™', 'š', '›', 'œ', 'ž', 'Ÿ',
];

/// The characters a field holds: those Windows-1252 prints, except the soft hyphen.
///
/// The soft hyphen draws only at a line break, and fonts such as Inter leave it out.
fn characters() -> impl Iterator<Item = char> {
    let latin = (' '..='~')
        .chain('\u{a0}'..='\u{ac}')
        .chain('\u{ae}'..='\u{ff}');
    latin.chain(WINDOWS_1252)
}

/// Features text is shaped without: glyph substitutions the field may lack (ligatures, contextual
/// alternates).
///
/// Kerning and mark positioning stay.
fn features() -> [Feature; 5] {
    let off = |tag: &[u8; 4]| Feature::new(Tag::new(tag), 0, ..);
    [
        off(b"liga"),
        off(b"clig"),
        off(b"dlig"),
        off(b"calt"),
        off(b"rlig"),
    ]
}

/// A baked font: its file's bytes and shaping, its glyphs' places in the field, its line metrics.
pub(crate) struct Baked {
    bytes: Box<[u8]>,
    shaping: ShaperData,
    /// For left-to-right Latin text without [`features`].
    plan: ShapePlan,
    /// The glyphs of [`characters`] and the font's `.notdef`.
    glyphs: Glyphs,
    /// Font units in an em.
    units_per_em: f32,
    lines: Lines,
}

/// Glyphs by ID, in order. Each is placed in the field, or `None` with no outline (a space).
type Glyphs = Vec<(u32, Option<Placed>)>;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Placed {
    /// The cell in the field: top left, then bottom right, in texture coordinates.
    rect: [Vec2; 2],
    /// The cell about the origin on the baseline: bottom left, then top right, in ems, +Y up.
    plane: [Vec2; 2],
}

/// Line metrics, in ems: ascent above the baseline, descent below it (negative), gap between lines.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lines {
    ascent: f32,
    descent: f32,
    gap: f32,
}

impl Lines {
    /// The distance between baselines.
    fn advance(&self) -> f32 {
        self.ascent - self.descent + self.gap
    }

    /// The distance between baselines `line` apart, or the font's own for 0.
    fn advance_of(&self, line: f32) -> f32 {
        if line == 0.0 { self.advance() } else { line }
    }

    /// The height of a box of `count` lines, `advance` apart.
    fn height(&self, count: usize, advance: f32) -> f32 {
        self.ascent - self.descent + (count - 1) as f32 * advance
    }
}

impl Baked {
    /// Where glyph `id` is in the field.
    ///
    /// The glyph was shaped from the character of `line` at byte `cluster`. `None` if it has no
    /// outline. A glyph or character the font lacks gets the `.notdef`'s place. Whitespace and
    /// control characters are the exception: they draw nothing.
    fn placed(&self, id: u32, line: &str, cluster: u32) -> Option<Placed> {
        let found = self.glyphs.binary_search_by_key(&id, |&(id, _)| id);
        if id != 0
            && let Ok(at) = found
        {
            return self.glyphs[at].1;
        }
        let character = line.get(cluster as usize..)?.chars().next()?;
        if character.is_whitespace() || character.is_control() {
            return None;
        }
        let notdef = self.glyphs.binary_search_by_key(&0, |&(id, _)| id);
        notdef.ok().and_then(|at| self.glyphs[at].1)
    }
}

/// A font's field texture and, once baked, the font.
///
/// `baked` is `None` for the engine's own until text is drawn in it. It is also `None` for a
/// stand-in, which draws in Inter until its file comes.
struct Slot {
    field: Texture,
    baked: Option<Baked>,
}

/// A context's fonts, by handle index, and the engine's own.
///
/// It also keeps what drawing text shapes into, between texts. So drawing allocates nothing once a
/// text as long has been drawn.
pub(crate) struct Fonts {
    /// Inter. Its field texture exists from the start, so no texture's index depends on when text
    /// is first drawn in Inter. That first drawing bakes Inter.
    inter: Slot,
    /// Inter's baked field size and texels, until [`place`](Self::place) puts them in its texture.
    unplaced: Option<([u32; 2], Vec<u8>)>,
    fonts: Vec<Slot>,
    buffer: Option<UnicodeBuffer>,
    glyphs: Vec<(Mat4, Glyph, u64)>,
    shapes: Shapes,
    /// The first baseline of the text laid out last: see [`Fonts::baseline`].
    baseline: f32,
    /// The bytes of text laid out this frame, up to [`MOST_FRAME_TEXT`].
    laid_out: usize,
    /// Whether a text was cut at [`MOST_TEXT`], and whether a frame's text passed
    /// [`MOST_FRAME_TEXT`]: each warns once a run.
    warned_long: bool,
    warned_full: bool,
}

/// Frames a shaped text is kept unused before its room is taken back.
const KEPT_FRAMES: u64 = 60;

/// The most bytes of a text that draw, measure and wrap: 64 KiB.
///
/// A longer text does so only for its start, cut at a character's start, and warns
/// `engine.text_too_long` once a run. Shaping keeps 56 bytes a glyph (with glam's `scalar-math`),
/// so a text from a stranger, such as a server's state, keeps about 3.5 MiB. The cut also keeps a
/// glyph's byte offset, [`Shaped::at`], within its `u32`. The engine's and the repo's games' texts
/// are at most 0.5 KiB.
pub(crate) const MOST_TEXT: usize = 1 << 16;

/// The most bytes of text a context lays out in a frame, found kept or shaped: 1 MiB.
///
/// A text that would take the frame past it draws nothing that frame, and warns
/// `engine.too_much_text` once a run. Texts kept past it, in bytes or glyphs, keep only those the
/// ending frame drew.
const MOST_FRAME_TEXT: usize = 1 << 20;

/// Texts shaped in recent frames, so text drawn again isn't shaped again.
///
/// Each is kept by its font and text, in ems, apart from size, color, alignment and transform. A
/// text unused for [`KEPT_FRAMES`] frames leaves. Past [`MOST_FRAME_TEXT`] glyphs or bytes kept, a
/// frame's end keeps only the texts that frame drew. Texts, glyphs and lines live in shared arenas,
/// compacted into spares once more than half of any is left over. So it allocates nothing once its
/// arenas and spares have grown to what recent frames drew.
#[derive(Default)]
struct Shapes {
    /// Counts [`Fonts::place`] calls: frames.
    frame: u64,
    /// The key each kept text hashes to, to its entry. Its key is keyed, so it needs no more.
    by_key: HashMap<u64, u32, Mixed>,
    keyed: Keyed,
    entries: Vec<Kept>,
    /// Entries not in use.
    free: Vec<u32>,
    texts: String,
    glyphs: Vec<Shaped>,
    /// Each line's width in ems.
    widths: Vec<f32>,
    /// The glyphs entries in use hold. The rest of `glyphs` is left over.
    live: usize,
    /// The bytes of `texts`, and the lines of `widths`, entries in use hold, like `live`.
    live_text: usize,
    live_widths: usize,
    spare_texts: String,
    spare_glyphs: Vec<Shaped>,
    spare_widths: Vec<f32>,
}

/// A text shaped in a font: its key, the font baked (`None` for Inter), and its ranges in the
/// arenas. `used` is the last frame that drew it; `None` while not in use.
struct Kept {
    key: u64,
    font: Option<u32>,
    text: Range<usize>,
    glyphs: Range<usize>,
    widths: Range<usize>,
    used: Option<u64>,
}

/// A glyph shaped, in ems: its advance, its offset from the pen, its line and its place in the
/// field (`None` if it draws nothing).
#[derive(Clone, Copy)]
struct Shaped {
    advance: f32,
    offset: Vec2,
    line: u32,
    /// Where its character starts in the whole text, in bytes, for drawing only a text's start.
    at: u32,
    placed: Option<Placed>,
}

impl Shapes {
    /// The entry holding `text` in `font`, if kept, marked used this frame.
    fn find(&mut self, key: u64, font: Option<u32>, text: &str) -> Option<u32> {
        let &at = self.by_key.get(&key)?;
        let shape = &mut self.entries[at as usize];
        if shape.font != font || self.texts[shape.text.clone()] != *text {
            return None;
        }
        shape.used = Some(self.frame);
        Some(at)
    }

    /// The entry holding `text` in `font`, which `baked` is, shaped now unless it's kept.
    fn of(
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
    fn keep(&mut self, key: u64, font: Option<u32>, text: &str, (glyphs, widths): (usize, usize)) {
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
    fn end_frame(&mut self) {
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
    fn forget(&mut self) {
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

impl Fonts {
    /// No fonts except the engine's. Its field is a one-texel texture in `textures` until it bakes.
    pub(crate) fn new(textures: &mut Textures) -> Self {
        let field = textures.add("Inter field", [1, 1], [0; 4].as_slice(), Texels::Data);
        let field = field.expect("a texel takes a texture");
        Self {
            inter: Slot { field, baked: None },
            unplaced: None,
            fonts: Vec::new(),
            buffer: None,
            glyphs: Vec::new(),
            shapes: Shapes::default(),
            baseline: 0.0,
            laid_out: 0,
            warned_long: false,
            warned_full: false,
        }
    }

    /// Puts Inter's field in its texture if it baked since the last call, and ends the frame for
    /// the texts kept shaped and laid out.
    ///
    /// Called as a frame is handed off.
    pub(crate) fn place(&mut self, textures: &mut Textures) {
        self.shapes.end_frame();
        self.laid_out = 0;
        if let Some((size, pixels)) = self.unplaced.take() {
            let field = self.inter.field;
            let replaced = textures.replace("Inter field", field, size, pixels, Texels::Data);
            replaced.expect("its field fits a texture");
        }
    }

    pub(crate) fn inter_field(&self) -> Texture {
        self.inter.field
    }

    /// Takes a font and hands out its handle. `baked` is `None` for a stand-in.
    pub(crate) fn push(&mut self, field: Texture, baked: Option<Baked>) -> Font {
        let font = Font::new(self.fonts.len());
        self.fonts.push(Slot { field, baked });
        font
    }

    #[cfg(feature = "dev")]
    pub(crate) fn field(&self, font: Font) -> Texture {
        self.fonts[font.index()].field
    }

    /// Has `font` draw as `baked` from now on. Its field texture is already replaced.
    #[cfg(feature = "dev")]
    pub(crate) fn set(&mut self, font: Font, baked: Baked) {
        self.fonts[font.index()].baked = Some(baked);
        self.shapes.forget();
    }

    /// The glyphs drawing `text` in `style` with its origin at `transform`.
    ///
    /// Each is a transform and glyph, for entity `id` (0 for none), as [`Context::draw_text`] says.
    /// A text drawn in the same font in recent frames isn't shaped again: [`Shapes`] keeps it.
    /// Inter draws if the style names no font, or for a stand-in. Inter bakes the first time,
    /// unless [`bake_inter_ahead`] has baked it. The bake takes about 50 ms in release and 140 ms
    /// in debug, and its field waits for [`place`](Self::place).
    ///
    /// Only `text`'s first [`MOST_TEXT`] bytes draw. A text that would take the frame past
    /// [`MOST_FRAME_TEXT`] bytes draws nothing, and is neither hashed nor shaped.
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
        self.lay_out_start(transform, text, style, id, text.len())
    }

    /// Like [`lay_out`](Self::lay_out), with only the glyphs of `text`'s first `shown` bytes.
    ///
    /// They go where the whole text puts them, so a text typed out a character at a time stays
    /// still as it grows.
    pub(crate) fn lay_out_start(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        id: u64,
        shown: usize,
    ) -> Drain<'_, (Mat4, Glyph, u64)> {
        self.lay_out_with(transform, text, style, id, shown, &TextEffects::default())
    }

    /// Like [`lay_out_start`](Self::lay_out_start), with `effects`.
    ///
    /// The shadow's glyphs come first, then the outline's, then the text's own. A line's width counts the tracking between its glyphs, not
    /// after its last, so centered and right aligned text stays true.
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
                    code = "engine.too_much_text",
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
        let shaped_in = self.shaped_in(style);
        let Self {
            inter,
            unplaced,
            fonts,
            buffer,
            glyphs,
            shapes,
            baseline: first,
            ..
        } = self;
        let (field, baked) = baked(inter, unplaced, fonts, style.font);
        let at = shapes.of(baked, shaped_in, text, buffer);
        let shape = &shapes.entries[at as usize];
        let lines = baked.lines;
        let advance = lines.advance_of(effects.line);
        let widths = &shapes.widths[shape.widths.clone()];
        let height = lines.height(widths.len(), advance);
        let top = match style.align[1] {
            Align::Start => 0.0,
            Align::Center => height / 2.0,
            Align::End => height,
        };
        let start = |width: f32| match style.align[0] {
            Align::Start => 0.0,
            Align::Center => -width / 2.0,
            Align::End => -width,
        };
        *first = (top - lines.ascent) * style.size;
        let laid = &shapes.glyphs[shape.glyphs.clone()];
        // Of line `line`, whose glyphs start at `from`.
        let width = |line: u32, from: usize| {
            widths[line as usize] + tracked(&laid[from..], line, effects.tracking)
        };
        // A line's alpha, by how far down the box its middle is.
        let [above, below] = effects.fade;
        let faded = |line: u32| {
            let middle = (lines.ascent - lines.descent) / 2.0 + line as f32 * advance;
            above + (below - above) * middle / height
        };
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
                let Some(placed) = shaped.placed.filter(|_| (shaped.at as usize) < shown) else {
                    continue;
                };
                let [low, high] = placed.plane;
                let middle = (origin + coat.set_off + (low + high) / 2.0) * style.size;
                let size = (high - low) * style.size;
                let quad =
                    Mat4::from_translation(middle.extend(0.0)) * Mat4::from_scale(size.extend(1.0));
                let glyph = Glyph {
                    color: coat.color.with_w(coat.color.w * alpha),
                    field,
                    rect: placed.rect,
                    range: RANGE as f32,
                    grow: coat.grow,
                    softness: coat.softness,
                    under: coat.under.map(|over| over * alpha),
                };
                glyphs.push((transform * quad, glyph, id));
            }
        }
        glyphs.drain(..)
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
        let cut = cut(text);
        if cut.len() < text.len() && !mem::replace(&mut self.warned_long, true) {
            let start = crate::reflect::shown(text);
            warn!(
                code = "engine.text_too_long",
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

    /// The font `style`'s text is shaped in, as [`Shapes`] keeps it: `None` for Inter, drawn for no
    /// font or a stand-in.
    fn shaped_in(&self, style: &TextStyle) -> Option<u32> {
        let font = style.font?;
        let slot = self.fonts.get(font.index())?;
        slot.baked.is_some().then_some(font.0)
    }

    /// What `read` makes of `text` shaped in `style`'s font: its line metrics, glyphs and lines'
    /// widths, in ems.
    ///
    /// The text is kept shaped for drawing and the next read, like one drawn. Where that would keep
    /// more than [`MOST_FRAME_TEXT`], it's shaped for this read alone, because reads aren't counted
    /// against the frame's text.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    fn read<R>(
        &mut self,
        text: &str,
        style: &TextStyle,
        read: impl FnOnce(Lines, &[Shaped], &[f32]) -> R,
    ) -> R {
        let shaped_in = self.shaped_in(style);
        let Self {
            inter,
            unplaced,
            fonts,
            buffer,
            shapes,
            ..
        } = self;
        let (_, baked) = baked(inter, unplaced, fonts, style.font);
        if shapes.live.max(shapes.live_text) + text.len() <= MOST_FRAME_TEXT {
            let at = shapes.of(baked, shaped_in, text, buffer);
            let shape = &shapes.entries[at as usize];
            let glyphs = &shapes.glyphs[shape.glyphs.clone()];
            return read(baked.lines, glyphs, &shapes.widths[shape.widths.clone()]);
        }
        let (glyphs, widths) = (shapes.glyphs.len(), shapes.widths.len());
        let into = (&mut shapes.glyphs, &mut shapes.widths);
        shape(baked, text, buffer, into);
        let made = read(
            baked.lines,
            &shapes.glyphs[glyphs..],
            &shapes.widths[widths..],
        );
        shapes.glyphs.truncate(glyphs);
        shapes.widths.truncate(widths);
        made
    }

    /// The size of `text` in `style`, across then down, in `style.size` units.
    ///
    /// It is the widest line's advance and the box's height, which [`lay_out`](Self::lay_out)
    /// aligns by. A game's UI fits nodes to text with it. It shares `lay_out`'s memory and baking.
    /// It measures only what draws: `text`'s first [`MOST_TEXT`] bytes.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(crate) fn measure(&mut self, text: &str, style: &TextStyle) -> Vec2 {
        self.measure_with(text, style, &TextEffects::default())
    }

    /// Like [`measure`](Self::measure), with `effects`' tracking and line.
    pub(crate) fn measure_with(
        &mut self,
        text: &str,
        style: &TextStyle,
        effects: &TextEffects,
    ) -> Vec2 {
        let text = self.cut(text, 0);
        let size = self.read(text, style, |lines, glyphs, widths| {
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

    /// How far across its line byte `at` of `text` starts, in `style.size` units, with `tracking`
    /// ems more between letters: where a caret goes.
    ///
    /// It reads the whole text's shape, so asking for each byte of a text shapes it once.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(crate) fn caret(&mut self, text: &str, style: &TextStyle, tracking: f32, at: usize) -> f32 {
        let text = self.cut(text, 0);
        let start = &text.as_bytes()[..at.min(text.len())];
        let line = start.iter().filter(|&&byte| byte == b'\n').count();
        let across = self.read(text, style, |_, glyphs, _| {
            let glyphs = glyphs.iter().filter(|glyph| glyph.line as usize == line);
            let before = glyphs.take_while(|glyph| (glyph.at as usize) < at);
            before.map(|glyph| glyph.advance + tracking).sum::<f32>()
        });
        across * style.size
    }

    /// Writes `text` into `into` with a space made a line break wherever the line would be wider
    /// than `width` canvas units in `style`, with `tracking` ems more between letters.
    ///
    /// Only spaces break, each into a `\n`, so `into` has the same characters at the same bytes.
    /// A word wider than `width` overflows its own line. Allocates nothing once `into` has grown.
    /// It writes only what draws: `text`'s first [`MOST_TEXT`] bytes.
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
        self.read(text, style, |_, glyphs, _| {
            // The glyphs not passed yet, how far the line has come, tracking after its last glyph
            // included, and its last space: its byte and how far the line came past it.
            let (mut glyphs, mut pen, mut space) = (glyphs, 0.0, None::<(usize, f32)>);
            let mut pass = |pen: &mut f32, end: usize| {
                let count = glyphs.partition_point(|glyph| (glyph.at as usize) < end);
                for glyph in &glyphs[..count] {
                    *pen += glyph.advance + tracking;
                }
                glyphs = &glyphs[count..];
            };
            let ends = text.match_indices([' ', '\n']).map(|(at, _)| at);
            for end in ends.chain([text.len()]) {
                pass(&mut pen, end);
                if pen - tracking > width
                    && let Some((at, past)) = space.take()
                {
                    into.replace_range(at..=at, "\n");
                    // The word may be too wide still: it's alone on its line now, and overflows it.
                    pen -= past;
                }
                match text.as_bytes().get(end) {
                    Some(b'\n') => (pen, space) = (0.0, None),
                    Some(_) => {
                        pass(&mut pen, end + 1);
                        space = Some((end, pen));
                    }
                    None => {}
                }
            }
        });
    }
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

/// `text`'s first [`MOST_TEXT`] bytes, cut at a character's start: what of it draws.
pub(crate) fn cut(text: &str) -> &str {
    &text[..text.floor_char_boundary(MOST_TEXT)]
}

/// Shapes `text` in `baked`, appending its glyphs and each line's width, in ems, to `into`.
///
/// `buffer` is what shaping takes and gives back between texts.
fn shape(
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
        let positions = shaped.glyph_positions();
        widths.push(positions.iter().map(|at| at.x_advance as f32).sum::<f32>() / units);
        for (info, at) in shaped.glyph_infos().iter().zip(positions) {
            glyphs.push(Shaped {
                advance: at.x_advance as f32 / units,
                offset: Vec2::new(at.x_offset as f32 / units, at.y_offset as f32 / units),
                line: number,
                at: (line_start + info.cluster as usize) as u32,
                placed: baked.placed(info.glyph_id, line, info.cluster),
            });
        }
        unshaped = shaped.clear();
    }
    *buffer = Some(unshaped);
}

/// The field and baked font of `font` in `fonts`, or `inter`'s for none or a stand-in.
///
/// It bakes Inter the first time, and Inter's field waits in `unplaced` for [`Fonts::place`].
///
/// # Panics
///
/// If `font` is another context's.
fn baked<'f>(
    inter: &'f mut Slot,
    unplaced: &mut Option<([u32; 2], Vec<u8>)>,
    fonts: &'f [Slot],
    font: Option<Font>,
) -> (Texture, &'f Baked) {
    let slot = font.map(|font| match fonts.get(font.index()) {
        Some(slot) => slot,
        None => panic!("{font:?} is a font of another context"),
    });
    if let Some(found) = slot.and_then(|slot| Some((slot.field, slot.baked.as_ref()?))) {
        return found;
    }
    let baked = inter.baked.get_or_insert_with(|| {
        let Bake {
            size,
            pixels,
            baked,
        } = bake_inter();
        *unplaced = Some((size, pixels));
        baked
    });
    (inter.field, &*baked)
}

/// What a font bakes into.
///
/// It holds the field's size and RGBA8 rows ([`Field`]), for a data texture, and the font drawing
/// through it.
pub(crate) struct Bake {
    pub(crate) size: [u32; 2],
    pub(crate) pixels: Vec<u8>,
    pub(crate) baked: Baked,
}

/// Reads and bakes font `name`'s file at `path`, as [`Context::add_font`] says.
///
/// Fails with `engine.bad_font` if the file:
///
/// - can't be read;
/// - isn't a regular file;
/// - is over 256 MiB;
/// - isn't a TrueType or OpenType font with outlines;
/// - has glyphs that don't fit a field of [`MAX_TEXTURE_SIZE`] texels square (see [`field`]).
///
/// [`Context::add_font`]: crate::Context::add_font
pub(crate) fn bake(name: &str, path: &Path) -> Result<Bake> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let bad = |problem: String| {
        let message = format!("font {name:?} at {} {problem}", path.display());
        Error::new("engine.bad_font", message)
    };
    // One byte past the most, so a longer file is refused.
    let bytes = dirs::read_file(path, MAX_FILE + 1)
        .map_err(|error| bad("can't be read".to_owned()).with_source(error))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(bad(format!("is more than {} MiB", MAX_FILE >> 20)));
    }
    bake_bytes(name, path, bytes.into_boxed_slice())
}

/// Like [`bake`], from `files`.
///
/// In a game's package it reads the font `tools/cook` baked, in [`Bake::bytes`]' format, with no
/// baking.
///
/// Fails like `bake`, and with `engine.bad_font` for a baked font that can't be read from the
/// package or doesn't hold together.
pub(crate) fn load(name: &str, path: &Path, files: &Files) -> Result<Bake> {
    if files.packaged().is_none() {
        return bake(name, path);
    }
    let bad = |problem: String| {
        let message = format!("font {name:?} at {} {problem}", path.display());
        Error::new("engine.bad_font", message)
    };
    let bytes = (files.read_as(path, package::Kind::Font, u64::MAX)).map_err(|error| {
        bad("can't be read from the game's package".to_owned()).with_source(error)
    })?;
    Bake::read(&bytes).map_err(|problem| bad(format!("is baked wrong in the package: {problem}")))
}

impl Bake {
    /// What `tools/cook` puts in a game's package. [`read`](Self::read) reads it back.
    ///
    /// Every number is little-endian. In order:
    ///
    /// - the field's width and height, units per em, ascent, descent, gap and glyph count;
    /// - each glyph's ID, whether it's placed, and if so its field rectangle and plane (four
    ///   floats each);
    /// - the font's file after its length;
    /// - the field's texels.
    ///
    /// A change needs the package's version moved on.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let baked = &self.baked;
        let mut bytes = Vec::with_capacity(self.pixels.len() + baked.bytes.len() + 64);
        let mut put = |data: &[u8]| bytes.extend_from_slice(data);
        put(&self.size[0].to_le_bytes());
        put(&self.size[1].to_le_bytes());
        let Lines {
            ascent,
            descent,
            gap,
        } = baked.lines;
        for number in [baked.units_per_em, ascent, descent, gap] {
            put(&number.to_le_bytes());
        }
        put(&(baked.glyphs.len() as u32).to_le_bytes());
        for &(id, placed) in &baked.glyphs {
            put(&id.to_le_bytes());
            put(&[u8::from(placed.is_some())]);
            if let Some(Placed { rect, plane }) = placed {
                for corner in rect.into_iter().chain(plane) {
                    put(&corner.x.to_le_bytes());
                    put(&corner.y.to_le_bytes());
                }
            }
        }
        put(&(baked.bytes.len() as u64).to_le_bytes());
        put(&baked.bytes);
        put(&self.pixels);
        bytes
    }

    /// The font [`bytes`](Self::bytes) wrote, with its shaping made again from its file.
    ///
    /// The error says what doesn't hold together:
    ///
    /// - a field of no texels or over [`MAX_TEXTURE_SIZE`] across;
    /// - under 1 unit per em;
    /// - texels not matching the size;
    /// - glyphs out of order;
    /// - a non-finite number;
    /// - bytes left over;
    /// - a file that doesn't shape.
    fn read(bytes: &[u8]) -> std::result::Result<Self, String> {
        let mut read = Reading { bytes, at: 0 };
        let size = [read.u32()?, read.u32()?];
        if size
            .iter()
            .any(|&side| side == 0 || side > MAX_TEXTURE_SIZE)
        {
            return Err(format!("its field is {} by {} texels", size[0], size[1]));
        }
        let units_per_em = read.float()?;
        // In a font's file it is a whole number from 1. Shaped positions divide by it.
        if units_per_em < 1.0 {
            return Err(format!("it has {units_per_em} units per em"));
        }
        let lines = Lines {
            ascent: read.float()?,
            descent: read.float()?,
            gap: read.float()?,
        };
        let count = read.u32()?;
        let mut glyphs: Glyphs = Vec::new();
        for _ in 0..count {
            let id = read.u32()?;
            if glyphs.last().is_some_and(|&(last, _)| last >= id) {
                return Err(format!("glyph {id} is out of order"));
            }
            let placed = match read.take(1)? {
                [0] => None,
                [1] => {
                    let mut corners = [Vec2::ZERO; 4];
                    for corner in &mut corners {
                        *corner = Vec2::new(read.float()?, read.float()?);
                    }
                    Some(Placed {
                        rect: [corners[0], corners[1]],
                        plane: [corners[2], corners[3]],
                    })
                }
                _ => return Err(format!("glyph {id} is neither placed nor not")),
            };
            glyphs.push((id, placed));
        }
        let file_len = usize::try_from(read.u64()?).map_err(|_| "it ends too soon")?;
        let file: Box<[u8]> = read.take(file_len)?.into();
        let pixels = read.take(size[0] as usize * size[1] as usize * 4)?.to_vec();
        if read.at != bytes.len() {
            return Err("it has bytes past its field".to_owned());
        }
        let (shaping, plan) = shaping(&file)?;
        Ok(Self {
            size,
            pixels,
            baked: Baked {
                bytes: file,
                shaping,
                plan,
                glyphs,
                units_per_em,
                lines,
            },
        })
    }
}

/// [`Bake::read`]'s position in its bytes.
struct Reading<'b> {
    bytes: &'b [u8],
    at: usize,
}

impl<'b> Reading<'b> {
    fn take(&mut self, len: usize) -> std::result::Result<&'b [u8], String> {
        let end = self.at.checked_add(len).ok_or("it ends too soon")?;
        let taken = self.bytes.get(self.at..end).ok_or("it ends too soon")?;
        self.at = end;
        Ok(taken)
    }

    fn u32(&mut self) -> std::result::Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> std::result::Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    /// The next float, which must be finite.
    fn float(&mut self) -> std::result::Result<f32, String> {
        let float = f32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes"));
        float
            .is_finite()
            .then_some(float)
            .ok_or_else(|| "a number isn't finite".to_owned())
    }
}

/// What shapes left-to-right Latin text in the font in `bytes`, without [`features`].
///
/// The error says what's wrong with the font, a panic in reading it included.
fn shaping(bytes: &[u8]) -> std::result::Result<(ShaperData, ShapePlan), String> {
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

/// Starts baking the engine's font's field on the job system's other threads.
///
/// [`field_of`] keeps the field, so the first text drawn in the font doesn't bake it on the main
/// thread. Outside a pool, the font bakes at that first draw.
pub(crate) fn bake_inter_ahead() {
    jobs::spawn(|| {
        field_of(INTER).expect("the engine's font bakes");
    });
}

/// Bakes the engine's bold font, for its own UI, like [`bake`].
pub(crate) fn bake_inter_bold() -> Bake {
    let path = Path::new("gg-engine/assets/fonts/Inter/Inter-Bold.ttf");
    let bytes = include_bytes!("../assets/fonts/Inter/Inter-Bold.ttf");
    bake_bytes("Inter Bold", path, bytes[..].into()).expect("the engine's font bakes")
}

/// Bakes the engine's font like [`bake`].
fn bake_inter() -> Bake {
    let path = Path::new("gg-engine/assets/fonts/Inter/Inter-Regular.ttf");
    bake_bytes("Inter", path, INTER.into()).expect("the engine's font bakes")
}

/// Bakes font `name`'s `bytes`, read from `path`, like [`bake`].
fn bake_bytes(name: &str, path: &Path, bytes: Box<[u8]>) -> Result<Bake> {
    let start = Instant::now();
    let bad = |problem: String| {
        let message = format!("font {name:?} at {} {problem}", path.display());
        Error::new("engine.bad_font", message)
    };
    let (field, cached) = field_of(&bytes).map_err(bad)?;
    let (shaping, plan) = shaping(&bytes).map_err(bad)?;
    let [width, height] = field.size;
    debug!(
        code = "asset.font_baked",
        font = name,
        path = %path.display(),
        glyphs = field.glyphs.len(),
        width,
        height,
        cached,
        ms = crate::perf::millis(start.elapsed()),
        "Font baked"
    );
    let baked = Baked {
        bytes,
        shaping,
        plan,
        glyphs: field.glyphs,
        units_per_em: field.units_per_em,
        lines: field.lines,
    };
    Ok(Bake {
        size: field.size,
        pixels: field.pixels,
        baked,
    })
}

/// The [`field`] of the font in `bytes`, baked once a process, and whether another asker baked it.
///
/// The error says what's wrong with the font. Bytes always bake the same, so the first asker's
/// field is kept for later asks. Tests build contexts again and again, many at once, each adding
/// its fonts and the engine's. Without the keeping, they would bake each font anew, about a second
/// a font in debug. Those asking while a font bakes wait for its field or its error, as
/// [`bake_once`] says. A failed bake isn't kept, so the next ask bakes again.
///
/// Each kept font is some 2 MB of field and file, kept for the process's life. Each save that a
/// development run reloads keeps another, and the old one stays. If runs save fonts often, keep
/// only the latest few.
fn field_of(bytes: &[u8]) -> Result<(Field, bool), String> {
    bake_once(bytes, field)
}

/// Each font's field, as [`field_of`] keeps them.
static FIELDS: Mutex<Vec<Arc<Flight>>> = Mutex::new(Vec::new());

/// A font's field as its first asker bakes it.
struct Flight {
    /// The font's file, which keys it.
    bytes: Box<[u8]>,
    /// `None` until it lands. Landing wakes those waiting.
    field: Mutex<Option<Result<Field, String>>>,
    landed: Condvar,
}

/// [`field_of`], baking with `bake`, which tests control.
///
/// Only threads outside the job system's pool wait for another's bake. A pool thread may be
/// running that bake further down its own stack, because a pool thread runs others' jobs while its
/// join waits. Baking's own joins and the cook's `in_order` wait like that. Waiting there would
/// never end. So a pool thread that finds a bake in flight bakes on its own and keeps nothing. A
/// baker never waits, so every bake lands.
fn bake_once(
    bytes: &[u8],
    bake: impl FnOnce(&[u8]) -> Result<Field, String>,
) -> Result<(Field, bool), String> {
    let lock = || FIELDS.lock().expect("no thread panics holding it");
    // fdsm can panic on a malformed font. The panic is the file's doing, so it fails like an
    // unreadable font. gg-core's panic hook still logs it.
    let baked = || {
        let baked = panic::catch_unwind(AssertUnwindSafe(|| bake(bytes)));
        baked.unwrap_or_else(|_| Err("its reading panicked on it".to_owned()))
    };
    let mut fields = lock();
    if let Some(flight) = fields.iter().find(|flight| *flight.bytes == *bytes) {
        let flight = Arc::clone(flight);
        drop(fields);
        let mut field = flight.field.lock().expect("no thread panics holding it");
        if field.is_none() && jobs::on_pool() {
            drop(field);
            return baked().map(|field| (field, false));
        }
        while field.is_none() {
            field = (flight.landed.wait(field)).expect("no thread panics holding it");
        }
        let field = field.as_ref().expect("it landed").clone();
        return field.map(|field| (field, true));
    }
    let flight = Arc::new(Flight {
        bytes: bytes.into(),
        field: Mutex::new(None),
        landed: Condvar::new(),
    });
    fields.push(Arc::clone(&flight));
    drop(fields);
    let field = baked();
    if field.is_err() {
        // Removed before it lands, so later asks bake again instead of taking the error.
        lock().retain(|kept| !Arc::ptr_eq(kept, &flight));
    }
    *flight.field.lock().expect("no thread panics holding it") = Some(field.clone());
    flight.landed.notify_all();
    field.map(|field| (field, false))
}

/// What a font bakes into before its field is a texture.
///
/// - The size and tightly packed RGBA8 rows, top row first. Each texel holds distances to a
///   glyph's nearest edges in red, green and blue (multi-channel), and to its outline in alpha.
/// - The glyphs' places.
/// - The line metrics.
#[derive(Clone)]
struct Field {
    size: [u32; 2],
    pixels: Vec<u8>,
    glyphs: Glyphs,
    units_per_em: f32,
    lines: Lines,
}

/// A glyph's outline in cell texels, so every cell's size is checked before any field is made.
struct Outline {
    id: u32,
    /// Contours, +Y up from the cell's bottom row, `RANGE / 2` texels in from its edges.
    shape: Shape<Contour>,
    /// Where the cell's texels start about the origin on the baseline, in ems.
    low: Vec2,
    /// The cell's width and height, in texels.
    size: [u32; 2],
}

/// A glyph's generated field, rows from the bottom up.
struct Cell {
    id: u32,
    /// Where the texels start about the origin on the baseline, in ems.
    low: Vec2,
    image: ImageBuffer<Rgba<f32>, Vec<f32>>,
}

/// Bakes the font in `bytes` into a [`Field`] of the glyphs it maps [`characters`] to, and its
/// `.notdef`, glyph 0.
///
/// A glyph whose outline doesn't draw goes without one and draws as the `.notdef`. The error says
/// what's wrong with the font.
///
/// Fails before any field is generated if:
///
/// - an outline has a non-finite point;
/// - a cell would be over [`MAX_TEXTURE_SIZE`] across;
/// - the cells would total more texels than a field that size holds (a crafted font's can, by
///   gigabytes).
///
/// Fails after, if the cells don't pack into one field.
fn field(bytes: &[u8]) -> Result<Field, String> {
    let font = FontRef::new(bytes)
        .map_err(|error| format!("isn't a TrueType or OpenType font: {error}"))?;
    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    if metrics.units_per_em == 0 {
        return Err("has no units per em".to_owned());
    }
    let units = f64::from(metrics.units_per_em);
    let charmap = font.charmap();
    let mut ids: Vec<u32> = (characters().filter_map(|character| charmap.map(character)))
        .map(GlyphId::to_u32)
        .collect();
    ids.push(0);
    ids.sort_unstable();
    ids.dedup();
    let mut glyphs = Vec::with_capacity(ids.len());
    let mut outlines = Vec::new();
    let drawn = font.outline_glyphs();
    for id in ids {
        let Some(glyph) = drawn.get(GlyphId::new(id)) else {
            continue;
        };
        let mut pen = Pen::default();
        let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
        if glyph.draw(settings, &mut pen).is_err() {
            continue;
        }
        match outline(id, &pen.contours, units)? {
            Some(outline) => outlines.push(outline),
            None => glyphs.push((id, None)),
        }
    }
    if outlines.is_empty() {
        return Err("has no outlines of the glyphs it maps, as a font of bitmaps alone".to_owned());
    }
    // Refuses cells totaling more texels than the largest texture before making any, because they
    // couldn't pack. A texel takes 16 bytes until packed, so a crafted font's glyphs, each
    // field-sized, could take hundreds of gigabytes together. Cells made at once take 1 GiB at
    // most.
    let most = MAX_TEXTURE_SIZE;
    let texels: u64 = (outlines.iter())
        .map(|&Outline { size: [w, h], .. }| u64::from(w) * u64::from(h))
        .sum();
    if texels > u64::from(most) * u64::from(most) {
        return Err(format!(
            "has glyphs too large together for a field of {most} texels square: their cells, at \
             {EM} texels an em, take {texels} texels"
        ));
    }
    let cells = bake_glyphs(outlines);
    let (size, pixels, placed) = pack(&cells)?;
    glyphs.extend(placed);
    glyphs.sort_unstable_by_key(|&(id, _)| id);
    let em = |distance: f32| distance / metrics.units_per_em as f32;
    Ok(Field {
        size,
        pixels,
        glyphs,
        units_per_em: metrics.units_per_em as f32,
        lines: Lines {
            ascent: em(metrics.ascent),
            descent: em(metrics.descent),
            gap: em(metrics.leading),
        },
    })
}

/// The [`cell`]s of `outlines`, in order, made on the job system's threads, because each is
/// independent.
fn bake_glyphs(mut outlines: Vec<Outline>) -> Vec<Cell> {
    // A few glyphs a job, about as long as handing one out takes.
    if outlines.len() > 4 {
        let rest = outlines.split_off(outlines.len() / 2);
        let first = || bake_glyphs(outlines);
        let (mut baked, rest) = jobs::join(first, || bake_glyphs(rest));
        baked.extend(rest);
        return baked;
    }
    outlines.into_iter().map(cell).collect()
}

/// Glyph `id`'s outline in cell texels, from `contours` in font units, `units` to an em.
///
/// Returns `None` if the glyph has no outline, like a space.
///
/// Fails if a point isn't finite, or the cell would be over [`MAX_TEXTURE_SIZE`] across (a crafted
/// font's can, by far).
fn outline(id: u32, contours: &[Vec<Command>], units: f64) -> Result<Option<Outline>, String> {
    let points = || contours.iter().flatten().flat_map(Command::points);
    if !points().all(|point| point.x.is_finite() && point.y.is_finite()) {
        return Err(format!(
            "has glyph {id}, whose outline has a point that isn't a finite number"
        ));
    }
    let bounds = points().fold(None, |bounds: Option<(Point, Point)>, point| {
        Some(match bounds {
            None => (point, point),
            Some((low, high)) => (low.inf(&point), high.sup(&point)),
        })
    });
    let Some((low, high)) = bounds else {
        return Ok(None);
    };
    // Font units to cell texels, +Y up from the bottom row, `RANGE / 2` in from the edges.
    let scale = EM / units;
    let pad = RANGE / 2.0;
    let to_texels = |point: Point| {
        Point::new(
            (point.x - low.x) * scale + pad,
            (point.y - low.y) * scale + pad,
        )
    };
    let mut shape = Shape::default();
    for contour in contours {
        let segments = contour
            .iter()
            .filter_map(|command| command.segment(to_texels));
        let segments: Vec<Segment> = segments.collect();
        if !segments.is_empty() {
            shape.contours.push(Contour { segments });
        }
    }
    if shape.contours.is_empty() {
        return Ok(None);
    }
    // The sides are finite, because the points are. A NaN side would pass the check below.
    let width = ((high.x - low.x) * scale + 2.0 * pad).ceil();
    let height = ((high.y - low.y) * scale + 2.0 * pad).ceil();
    let most = MAX_TEXTURE_SIZE;
    if width > f64::from(most) || height > f64::from(most) {
        return Err(format!(
            "has glyph {id} too large for a field of {most} texels square: its cell, at {EM} \
             texels an em, would be {width}x{height}"
        ));
    }
    let em = |units_from: f64, texels_in: f64| (units_from / units - texels_in / EM) as f32;
    Ok(Some(Outline {
        id,
        shape,
        low: Vec2::new(em(low.x, pad), em(low.y, pad)),
        size: [width as u32, height as u32],
    }))
}

/// The field of `outline`'s glyph. [`field`] has checked the cell's size.
fn cell(outline: Outline) -> Cell {
    let Outline {
        id,
        shape,
        low,
        size: [width, height],
    } = outline;
    // A fixed seed, so a font bakes the same field every time.
    let colored = Shape::edge_coloring_simple(shape, 0.03, 0);
    let prepared = colored.prepare();
    let mut image = ImageBuffer::new(width, height);
    generate_mtsdf(&prepared, RANGE, &mut image);
    // Error correction comes before the signs, as fdsm requires.
    let config = ErrorCorrectionConfig::default();
    correct_error_mtsdf(&mut image, &colored, &prepared, RANGE, &config);
    correct_sign_mtsdf(&mut image, &prepared, FillRule::Nonzero);
    Cell { id, low, image }
}

/// Packs `cells` into a field on shelves, tallest first, [`GAP`] apart.
///
/// Returns the field's size, pixels and places.
fn pack(cells: &[Cell]) -> Result<([u32; 2], Vec<u8>, Glyphs), String> {
    let mut order: Vec<&Cell> = cells.iter().collect();
    order.sort_by_key(|cell| (std::cmp::Reverse(cell.image.height()), cell.id));
    let area: u64 = (order.iter())
        .map(|cell| u64::from(cell.image.width() + GAP) * u64::from(cell.image.height() + GAP))
        .sum();
    let widest = order
        .iter()
        .map(|cell| cell.image.width())
        .max()
        .unwrap_or(1);
    // The field is about square, a power of two across. Shelf packing fills some way short of it.
    let side = (area as f64 * 1.25).sqrt().ceil() as u32;
    let width = side.next_power_of_two().max(widest).min(MAX_TEXTURE_SIZE);
    let mut at = Vec::with_capacity(order.len());
    let (mut x, mut y, mut shelf) = (0, 0, 0);
    for cell in &order {
        let (w, h) = cell.image.dimensions();
        if x + w > width {
            (x, y, shelf) = (0, y + shelf + GAP, 0);
        }
        at.push([x, y]);
        x += w + GAP;
        shelf = shelf.max(h);
    }
    let height = y + shelf;
    if width < widest || height > MAX_TEXTURE_SIZE {
        let most = MAX_TEXTURE_SIZE;
        return Err(format!(
            "has more glyphs than fit a field of {most} texels square"
        ));
    }
    let mut pixels = vec![0; width as usize * height as usize * 4];
    let size = Vec2::new(width as f32, height as f32);
    let mut placed = Vec::with_capacity(order.len());
    for (cell, [x, y]) in order.into_iter().zip(at) {
        let (w, h) = cell.image.dimensions();
        for (row, texels) in cell.image.rows().enumerate() {
            // Cell rows go bottom up, and the field's rows go top down.
            let top = (y + h - 1 - row as u32) as usize;
            let start = (top * width as usize + x as usize) * 4;
            let to = &mut pixels[start..start + w as usize * 4];
            for (to, texel) in to.as_chunks_mut::<4>().0.iter_mut().zip(texels) {
                *to = texel
                    .0
                    .map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        let corner = Vec2::new(x as f32, y as f32);
        let across = Vec2::new(w as f32, h as f32);
        let ems = across / EM as f32;
        placed.push((
            cell.id,
            Some(Placed {
                rect: [corner / size, (corner + across) / size],
                plane: [cell.low, cell.low + ems],
            }),
        ));
    }
    Ok(([width, height], pixels, placed))
}

/// What a glyph's outline draws, in font units, a contour at a time.
#[derive(Default)]
struct Pen {
    contours: Vec<Vec<Command>>,
    /// Where the current contour started, and where it's got to.
    start: Option<Point>,
    last: Option<Point>,
}

/// A part of a contour, from where the previous one ended.
#[derive(Clone, Copy, Debug)]
enum Command {
    Line(Point, Point),
    Quad(Point, Point, Point),
    Cubic(Point, Point, Point, Point),
}

impl Command {
    fn points(&self) -> impl Iterator<Item = Point> {
        let (points, count) = match *self {
            Self::Line(a, b) => ([a, b, b, b], 2),
            Self::Quad(a, b, c) => ([a, b, c, c], 3),
            Self::Cubic(a, b, c, d) => ([a, b, c, d], 4),
        };
        points.into_iter().take(count)
    }

    /// The segment, with points mapped by `to`. `None` for a zero-length line, which has no
    /// direction.
    fn segment(&self, to: impl Fn(Point) -> Point) -> Option<Segment> {
        Some(match *self {
            Self::Line(a, b) if a == b => return None,
            Self::Line(a, b) => Segment::line(to(a), to(b)),
            Self::Quad(a, b, c) => Segment::quad(to(a), to(b), to(c)),
            Self::Cubic(a, b, c, d) => Segment::cubic(to(a), to(b), to(c), to(d)),
        })
    }
}

impl Pen {
    /// Adds `command` to the current contour, ending at `to`.
    ///
    /// It is ignored before any contour starts. A malformed outline's commands may come then.
    fn draw(&mut self, command: impl FnOnce(Point) -> Command, to: Point) {
        let (Some(from), Some(contour)) = (self.last, self.contours.last_mut()) else {
            return;
        };
        contour.push(command(from));
        self.last = Some(to);
    }
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        let at = Point::new(x.into(), y.into());
        (self.start, self.last) = (Some(at), Some(at));
        self.contours.push(Vec::new());
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = Point::new(x.into(), y.into());
        self.draw(|from| Command::Line(from, to), to);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let control = Point::new(cx0.into(), cy0.into());
        let to = Point::new(x.into(), y.into());
        self.draw(|from| Command::Quad(from, control, to), to);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let first = Point::new(cx0.into(), cy0.into());
        let second = Point::new(cx1.into(), cy1.into());
        let to = Point::new(x.into(), y.into());
        self.draw(|from| Command::Cubic(from, first, second, to), to);
    }

    /// Closes the current contour with a line back to its start, if it ends elsewhere.
    fn close(&mut self) {
        if let (Some(start), Some(last)) = (self.start, self.last)
            && start != last
        {
            self.draw(|from| Command::Line(from, start), start);
        }
        (self.start, self.last) = (None, None);
    }
}

#[cfg(test)]
mod tests;
