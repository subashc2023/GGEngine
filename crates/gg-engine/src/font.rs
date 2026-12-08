//! Fonts: TrueType and OpenType files that layers load or text names, and the engine's own, Inter.
//!
//! Each font bakes on load into a field: a data texture of multi-channel signed distance fields,
//! which gg-msdf makes. The field holds one per glyph of Windows-1252's printable characters and of
//! the four arrows, so glyphs draw crisp at any size. The engine's own fonts ship baked, with
//! pictures of what players press among their glyphs ([`icons`]). [`Context::draw_text`] and, for a
//! [`Text`], the world shape text with kerning, lay it out in lines, and draw it as those glyphs.
//!
//! What text costs is bounded whoever wrote it, a stranger's world included. A text draws at most
//! its first [`MOST_TEXT`] bytes, and a frame at most [`MOST_FRAME_TEXT`] bytes of text.
//!
//! [`Context::draw_text`]: crate::Context::draw_text

mod bake;
mod baked;
pub(crate) mod icons;
mod layout;
mod shapes;

use gg_core::math::{Mat4, Vec2, Vec4};
use gg_renderer::{Glyph, Texels, Texture, Textures};
use harfrust::UnicodeBuffer;

use bake::EM;
pub(crate) use baked::{Bake, Baked, INTER_BOLD, cook, load};
#[cfg(any(feature = "dev", test))]
pub(crate) use baked::{INTER, bake};
#[cfg(any(doc, test))]
pub(crate) use layout::MOST_TEXT;
#[cfg(doc)]
use shapes::MOST_FRAME_TEXT;
use shapes::Shapes;

use crate::{Component, Reflect};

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
        let outline = (outline > 0.0 && self.outline_color.w > 0.0).then_some(Coat {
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
    /// is first drawn in Inter. That first drawing loads Inter.
    inter: Slot,
    /// Inter's field's size and texels, from when it loads until [`place`](Self::place) puts them
    /// in its texture.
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

impl Fonts {
    /// No fonts except the engine's. Its field is a one-texel texture in `textures` until it loads.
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

    /// Puts Inter's field in its texture if it loaded since the last call, and ends the frame for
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
}

#[cfg(test)]
mod tests;
