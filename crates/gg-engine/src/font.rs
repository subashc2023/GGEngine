//! Fonts: TrueType and OpenType files that layers load or text names, `.font` files that draw one
//! as text (gg-type), and the engine's own.
//!
//! [`Context::draw_text`] and, for a [`Text`], the world shape text with kerning, lay it out in
//! lines, and draw it as glyphs of multi-channel signed distance fields, which gg-msdf makes. So
//! glyphs draw crisp at any size.
//!
//! - Glyphs bake as text first draws them, into pages that every font shares. A frame bakes at
//!   most [`MOST_BAKED`] as it's handed off, on the job system's threads. A text missing a glyph
//!   draws nothing until all of them are baked, and captures count it as streaming.
//! - Each character draws from the first font of a chain that has it: the text's font, the game's
//!   fallback fonts, the engine's own (Inter, Noto Sans Arabic, Noto Sans Hebrew), then the
//!   pictures of what players press ([`icons`]). The engine's faces are bold for a font of weight
//!   600 or more. A character no font has draws the text's font's `.notdef`, except whitespace and
//!   control characters, which draw nothing.
//! - Lines run both ways, as gg-bidi resolves them. A text's first strong character sets its
//!   direction for all its lines, and [`Align::Start`] is the side it starts on.
//!
//! What text costs is bounded whoever wrote it, a stranger's world included. A text draws at most
//! its first [`MOST_TEXT`] bytes, and a frame at most [`MOST_FRAME_TEXT`] bytes of text.
//!
//! [`Context::draw_text`]: crate::Context::draw_text

mod bake;
mod face;
pub(crate) mod icons;
mod layout;
mod pages;
mod shapes;

use std::mem;

use gg_core::math::{Mat4, Vec2, Vec4};
use gg_renderer::{Glyph, Texture, Textures};
use tracing::warn;

use bake::EM;
#[cfg(feature = "dev")]
pub(crate) use face::read;
pub(crate) use face::{Face, cook, load};
#[cfg(any(feature = "dev", test))]
pub(crate) use face::{INTER, INTER_BOLD};
#[cfg(any(doc, test))]
pub(crate) use layout::MOST_TEXT;
use pages::Pages;
#[cfg(doc)]
use shapes::MOST_FRAME_TEXT;
use shapes::{Scratch, Shapes};

use crate::codes;
pub use crate::registry::Font;
use crate::{Component, Reflect};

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
    /// Across: the side the text starts on, its middle or the side it ends on, for every line
    /// alike ([`Align`]). Down: top, middle or bottom of the box. The box runs from the first
    /// line's ascent to the last line's descent.
    pub align: [Align; 2],
}

/// What a text adds to its [`TextStyle`]: spacing, a fade, an outline and a shadow.
///
/// The canvas takes it with a text. In the world it's a component, beside an entity's [`Text`].
/// `TextEffects::default()` adds nothing. Its lengths are in ems, so they scale with the text. An
/// outline, or a shadow's grown edge, reaches about 0.11 em, as far as a glyph's cell does: a
/// [`Panel`](crate::Panel) with soft edges makes a wider glow.
///
/// A name over a busy scene reads by an outline in a dark hue of the scene, about 0.07, and a
/// crisp shadow of the same hue straight down, about -0.06, which makes its lower edge heavier.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct TextEffects {
    /// How much more room is between letters. 0.1 to 0.3 opens up small capitals, and a little
    /// below 0 tightens a large title.
    pub tracking: f32,
    /// How far apart baselines are. 0 is the font's own distance, about 1.2.
    pub line: f32,
    /// What the text's alpha is scaled by at its box's top, then its bottom, as at a scrolling
    /// list's edge. Each line takes one value, its middle's.
    #[reflect(default = [1.0; 2])]
    pub fade: [f32; 2],
    /// How far the outline reaches past the letters. 0 has none.
    #[reflect(min = 0.0)]
    pub outline: f32,
    /// The outline's linear RGBA. It's left out under the letters, so a text whose colors' alphas
    /// fade alike fades as one.
    #[reflect(color, default = Vec4::W)]
    pub outline_color: Vec4,
    /// How far the shadow is set off from the letters, across then up. At 0 it's a glow.
    pub shadow: Vec2,
    /// How far the shadow's edge fades to each side.
    #[reflect(min = 0.0)]
    pub shadow_softness: f32,
    /// The shadow's linear RGBA. An alpha of 0 has none. It falls from the letters and the outline,
    /// under all of them.
    #[reflect(color)]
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
        let outline = (outline > 0.0 && self.outline_color.w > 0.0).then_some(Coat {
            color: self.outline_color,
            grow: outline,
            under: Some(color.w),
            ..own
        });
        shadow.into_iter().chain(outline).chain([own])
    }
}

/// Where along a box's axis its origin is: a text's ([`TextStyle::align`]) or the canvas's.
///
/// A text starts across on its left, or on its right if its first strong character runs right to
/// left, as Arabic and Hebrew do. The canvas starts across on the view's left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum Align {
    /// The side it starts on across, or its top.
    #[default]
    Start,
    /// Its middle.
    Center,
    /// The side it ends on across, or its bottom.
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

/// The most glyphs a frame bakes as it's handed off: about 10 ms of one thread's work.
///
/// A text of more new glyphs than this draws some frames later.
pub(crate) const MOST_BAKED: usize = 64;

/// The most texels of cells a frame bakes, past its first glyph: about 64 letters' at [`EM`].
///
/// So a font of large glyphs takes more frames, not a long one.
const MOST_BAKED_TEXELS: u32 = 1 << 18;

/// The most fallback fonts a game names: gg-api's `Project::MOST_FALLBACK_FONTS`.
///
/// Builds without `dev` have no gg-api, so the number is here too, and builds with it check the
/// two agree. The package's reader refuses more.
pub(crate) const MOST_FALLBACK_FONTS: usize = 8;
#[cfg(feature = "dev")]
const _: () = assert!(MOST_FALLBACK_FONTS == gg_api::Project::MOST_FALLBACK_FONTS);

/// A face's place in [`Fonts`]'s faces: the engine's own first, as `face::OWN` orders them, then
/// games'.
type FaceId = u32;

/// The engine's faces, as `face::OWN` orders them.
const INTER_FACE: FaceId = 0;
const INTER_BOLD_FACE: FaceId = 1;
const ARABIC_FACE: FaceId = 2;
const HEBREW_FACE: FaceId = 4;

/// The pictures of what players press, which no file holds.
const ICONS_FACE: FaceId = FaceId::MAX;

/// Weights from this one up fall back to the engine's bold faces.
const BOLD: f32 = 600.0;

/// The most faces in a text's chain: its own, the fallback fonts, the engine's three and the icons.
const MOST_CHAIN: usize = MOST_FALLBACK_FONTS + 5;

/// Whether `text` runs right to left, by its first strong character, so it starts on the right.
pub(crate) fn right_to_left(text: &str) -> bool {
    gg_bidi::direction(text) == Some(gg_bidi::Direction::RightToLeft)
}

/// A text's chain of faces, the text's own first: the faces its characters may draw from.
#[derive(Clone, Copy)]
pub(super) struct Chain {
    faces: [FaceId; MOST_CHAIN],
    len: usize,
}

impl Chain {
    pub(super) fn faces(&self) -> &[FaceId] {
        &self.faces[..self.len]
    }

    pub(super) fn first(&self) -> FaceId {
        self.faces[0]
    }

    fn push(&mut self, face: FaceId) {
        if !self.faces().contains(&face) {
            self.faces[self.len] = face;
            self.len += 1;
        }
    }
}

/// A context's fonts, by handle index, the faces they and the engine's draw from, and the pages of
/// glyphs baked from them.
///
/// It also keeps what drawing text shapes into, between texts. So drawing allocates nothing once a
/// text as long has been drawn, and its glyphs baked.
pub(crate) struct Fonts {
    /// Faces by [`FaceId`]: the engine's own, each read the first time a text draws from it, then
    /// games'.
    faces: Vec<Option<Face>>,
    /// Each font's face, by handle index. `None` is a stand-in, which draws in Inter until its file
    /// comes.
    fonts: Vec<Option<FaceId>>,
    /// The game's fallback fonts, ahead of the engine's.
    fallback: Vec<Font>,
    pages: Pages,
    scratch: Scratch,
    glyphs: Vec<(Mat4, Glyph, u64)>,
    shapes: Shapes,
    /// The first baseline of the text laid out last: see [`Fonts::baseline`].
    baseline: f32,
    /// The bytes of text laid out this frame, up to [`MOST_FRAME_TEXT`].
    laid_out: usize,
    /// The glyphs the last frame's texts waited for.
    waited: u32,
    /// Each warns once a run: whether a text was cut at [`MOST_TEXT`], a frame's text passed
    /// [`MOST_FRAME_TEXT`], or the pages were too full for a frame's glyphs.
    warned_long: bool,
    warned_full: bool,
    warned_pages: bool,
    /// The faces a glyph failed to bake from, each warned of once.
    warned_glyphs: Vec<FaceId>,
}

impl Fonts {
    /// No fonts except the engine's, and the pages' textures reserved in `textures`.
    ///
    /// # Panics
    ///
    /// If `textures` hasn't room for the pages, as a context's has as it's made.
    pub(crate) fn new(textures: &mut Textures) -> Self {
        Self {
            faces: (0..face::OWN.len()).map(|_| None).collect(),
            fonts: Vec::new(),
            fallback: Vec::new(),
            pages: Pages::new(textures),
            scratch: Scratch::default(),
            glyphs: Vec::new(),
            shapes: Shapes::default(),
            baseline: 0.0,
            laid_out: 0,
            waited: 0,
            warned_long: false,
            warned_full: false,
            warned_pages: false,
            warned_glyphs: Vec::new(),
        }
    }

    /// The glyphs the last frame's texts waited for, as [`place`](Self::place) returned it.
    pub(crate) fn waited(&self) -> u32 {
        self.waited
    }

    /// The pages' textures, made or not, in the order `textures` reserved them.
    pub(crate) fn pages(&self) -> &[Texture] {
        self.pages.textures()
    }

    /// Takes a font and hands out its handle. `face` is `None` for a stand-in.
    pub(crate) fn push(&mut self, face: Option<Face>) -> Font {
        let font = Font::new(self.fonts.len());
        let face = face.map(|face| self.add_face(face));
        self.fonts.push(face);
        font
    }

    /// The handle of a font that draws as the engine's bold face.
    pub(crate) fn push_bold(&mut self) -> Font {
        let font = Font::new(self.fonts.len());
        self.fonts.push(Some(INTER_BOLD_FACE));
        font
    }

    fn add_face(&mut self, face: Face) -> FaceId {
        self.faces.push(Some(face));
        FaceId::try_from(self.faces.len() - 1).expect("fewer than 2^32 faces")
    }

    /// Has `font` draw as `face` from now on, as when its file changes or a stand-in's comes.
    ///
    /// Its glyphs bake again as text next draws them.
    #[cfg(feature = "dev")]
    pub(crate) fn set(&mut self, font: Font, face: Face) {
        match self.fonts[font.index()] {
            Some(id) if id as usize >= face::OWN.len() => {
                self.faces[id as usize] = Some(face);
                self.pages.forget(id);
            }
            _ => self.fonts[font.index()] = Some(self.add_face(face)),
        }
        self.shapes.forget();
    }

    /// The fonts text falls back to ahead of the engine's faces, first to last.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn fallback(&self) -> &[Font] {
        &self.fallback
    }

    /// Has text fall back to `fonts`, in order, ahead of the engine's faces: the game's
    /// `fallback_fonts`.
    ///
    /// # Panics
    ///
    /// - If `fonts` are more than [`MOST_FALLBACK_FONTS`], which manifests and packages can't
    ///   name.
    pub(crate) fn set_fallback(&mut self, fonts: &[Font]) {
        assert!(
            fonts.len() <= MOST_FALLBACK_FONTS,
            "{} fallback fonts, past the {MOST_FALLBACK_FONTS} a game may name",
            fonts.len()
        );
        self.fallback.clear();
        self.fallback.extend(fonts);
        self.shapes.forget();
    }

    /// The face text in `font` draws from first: Inter for none or a stand-in.
    ///
    /// # Panics
    ///
    /// If `font` is another context's.
    fn face_of(&self, font: Option<Font>) -> FaceId {
        let Some(font) = font else {
            return INTER_FACE;
        };
        match self.fonts.get(font.index()) {
            Some(face) => face.unwrap_or(INTER_FACE),
            None => panic!("{font:?} is a font of another context"),
        }
    }

    /// The chain of text whose own face is `first`: it, the game's fallback fonts, the engine's
    /// faces, bold for a bold font, then the icons.
    ///
    /// Reads `first` if it's the engine's and unread.
    fn chain(&mut self, first: FaceId) -> Chain {
        self.read_face(first);
        let mut chain = Chain {
            faces: [0; MOST_CHAIN],
            len: 0,
        };
        chain.push(first);
        for &font in &self.fallback {
            if let Some(Some(face)) = self.fonts.get(font.index()) {
                chain.push(*face);
            }
        }
        let weight = self.faces[first as usize]
            .as_ref()
            .map_or(400.0, |face| face.weight);
        let bold = FaceId::from(weight >= BOLD);
        for face in [INTER_FACE, ARABIC_FACE, HEBREW_FACE] {
            chain.push(face + bold);
        }
        chain.push(ICONS_FACE);
        chain
    }

    /// Reads face `face` if it's the engine's and unread.
    fn read_face(&mut self, face: FaceId) {
        if let Some(slot @ None) = self.faces.get_mut(face as usize) {
            *slot = Some(face::OWN[face as usize].load());
        }
    }

    /// Bakes the glyphs this frame's texts waited for, up to [`MOST_BAKED`], and ends the frame for
    /// the texts kept shaped and laid out. Returns how many glyphs the frame's texts waited for.
    ///
    /// Called as a frame is handed off. It writes the glyphs' cells to their pages through
    /// `textures`. The frame drew none of them, so none moves a cell the frame draws.
    pub(crate) fn place(&mut self, textures: &mut Textures) -> u32 {
        self.waited = u32::try_from(self.pages.wanted.len()).unwrap_or(u32::MAX);
        if self.waited > 0 {
            self.bake(textures);
        }
        self.pages.end_frame();
        self.shapes.end_frame();
        self.laid_out = 0;
        self.waited
    }

    /// Bakes the first glyphs wanted, on the job system's threads.
    fn bake(&mut self, textures: &mut Textures) {
        let zone = gg_core::zone!();
        // The outlines first, here, to keep to the frame's texels.
        let (mut texels, mut outlines) = (0, Vec::new());
        let mut taken = 0;
        while let Some(&at) = self.pages.wanted.get(taken) {
            if outlines.len() == MOST_BAKED || texels > MOST_BAKED_TEXELS {
                break;
            }
            taken += 1;
            let key = self.pages.glyphs[at as usize].key;
            let (face, id) = ((key >> 32) as FaceId, key as u32);
            let outline = match face {
                ICONS_FACE => icons::outline(id),
                _ => {
                    self.read_face(face);
                    let read = self.faces[face as usize].as_ref();
                    let read = read.expect("a glyph's face is kept for the run");
                    bake::glyph(&read.bytes, id, f64::from(read.units_per_em))
                }
            };
            if let Ok(Some(outline)) = &outline {
                texels += outline.texels();
            }
            outlines.push((at, face, outline));
        }
        zone.text(outlines.len());
        let cells = crate::jobs::in_order(outlines, &|(at, face, outline)| {
            let cell = outline.and_then(|outline| outline.as_ref().map(bake::cell).transpose());
            (at, face, cell)
        });
        let mut left = Vec::new();
        for (at, face, cell) in cells {
            let cell = match cell {
                Ok(cell) => cell,
                Err(problem) => {
                    self.warn_glyph(face, &problem);
                    None
                }
            };
            if !self.pages.put(at, cell.as_ref(), textures) {
                left.push(at);
            }
        }
        if !left.is_empty() && !mem::replace(&mut self.warned_pages, true) {
            warn!(
                code = codes::ENGINE_GLYPHS_FULL.as_str(),
                glyphs = left.len(),
                pages = pages::MOST_PAGES,
                "A frame's texts draw more glyphs than the {} pages of glyphs hold, so texts \
                 missing glyphs wait until fewer are drawn. Later frames aren't warned of",
                pages::MOST_PAGES
            );
        }
        // What wasn't taken waits for the next frames, after what was taken and didn't fit.
        let wanted = &mut self.pages.wanted;
        wanted.drain(..taken);
        wanted.splice(0..0, left);
    }

    /// Warns once for face `face` that one of its glyphs can't bake, as `problem` says. The glyph
    /// draws nothing.
    fn warn_glyph(&mut self, face: FaceId, problem: &str) {
        if self.warned_glyphs.contains(&face) {
            return;
        }
        self.warned_glyphs.push(face);
        let font = match self.faces.get(face as usize) {
            Some(Some(read)) => &*read.name,
            _ => "of the engine's icons",
        };
        warn!(
            code = codes::ASSET_BAD_GLYPH.as_str(),
            font,
            "Font {font:?} {problem}, so that glyph draws nothing. Its later glyphs that can't \
             bake aren't warned of"
        );
    }
}

#[cfg(test)]
mod tests;
