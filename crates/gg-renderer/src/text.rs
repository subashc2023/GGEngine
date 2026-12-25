//! Glyphs: a font's letters, crisp at any size.
//!
//! A glyph is drawn from its font's distance field on the engine's quad, by its own shader.

use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::math::{Vec2, Vec4};

use crate::Texture;
use crate::light::LUMINANCE;

/// `shaders/text.slang`, compiled by the build.
pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/text.spv"));

/// The same for the canvas's pass ([`Added::canvas`](crate::shader::Added::canvas)).
pub(crate) static CANVAS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/text_canvas.spv"));

/// A glyph of text, drawn from its font's multi-channel signed distance field.
///
/// The field is a [data](crate::Texels::Data) texture. Its red, green and blue hold distances to
/// the glyph's edges. Their median is the distance to the nearest edge, which keeps corners sharp.
/// The median is 0.5 at the edge, rising inside and falling outside. Its alpha holds the true
/// distance, in the same way, which `grow` and `softness` read.
///
/// A glyph is a unit square centered on its origin in its XY plane, facing +Z, like a sprite. It
/// shows `rect` of the field (top left at its top left, +Y up), filled with `color` inside the
/// glyph. The draw's transform places, sizes and turns it.
///
/// Its edge is smoothed over a pixel at any size. The edge is sharp while the field's texels are no
/// larger than pixels. Where they're larger, it blurs rather than aliasing the way a glyph drawn
/// smaller than its field aliases. It blends by straight alpha over what's drawn before it. It
/// tests depth without writing it. Where it's fully transparent it draws nothing, so picks there
/// find what's behind it.
///
/// Its edge pixels cover less where its color is light, and more where it's dark. Blending light
/// would otherwise make light text on dark look up to twice as heavy as dark text on light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    /// Linear RGBA, alpha not premultiplied.
    pub color: Vec4,
    /// Sampled linearly, clamped to its edges.
    pub field: Texture,
    /// The part of `field` shown, top left then bottom right, in texture coordinates. (0, 0) is the
    /// field's top left and (1, 1) its bottom right.
    pub rect: [Vec2; 2],
    /// How far the field's distances reach, in its texels. A field value of 0 is `-range / 2` and
    /// 1 is `range / 2`.
    pub range: f32,
    /// How far past its edge it's filled, in the field's texels, with round corners. 0 for none.
    ///
    /// With `softness`, it reaches at most half a pixel short of `range / 2`, where the field ends.
    pub grow: f32,
    /// How far its edge fades to each side, in the field's texels. 0 is crisp.
    pub softness: f32,
    /// `Some` leaves the glyph itself out, so only what `grow` adds shows: an outline, to draw
    /// under the same glyph in the color given.
    ///
    /// The two then meet with no gap and no overlap, so they fade together as one.
    pub under: Option<Vec4>,
}

/// How much of the way a glyph's coverage bends to what blending encoded colors would show, for
/// white and for black: 0.8 of `c * (1 - c)`, about an exponent of 1.8.
///
/// By the encoded ink of a stem of Inter, white on black is then 1.27 times as heavy as black on
/// white at 12 pixels an em and 1.11 at 28, from 2 and 1.35. The rest of the way would thin white
/// text over what isn't black, down to 0.8 of its weight over middle gray.
const BEND: f32 = 0.8;

/// How far the coverage `c` of a glyph of `color` bends: by this times `c * (1 - c)`. Up for dark
/// text, which most often lies on something light, and down for light.
fn bend(color: Vec4) -> f32 {
    let luminance = color.truncate().dot(LUMINANCE);
    // About how light the eye finds it, 0 to 1.
    let lightness = luminance.clamp(0.0, 1.0).sqrt();
    BEND * (1.0 - 2.0 * lightness)
}

impl Glyph {
    pub(crate) fn params(&self) -> Params {
        Params {
            color: self.color.to_array(),
            rect: self.rect,
            field: self.field,
            range: self.range,
            grow: self.grow,
            softness: self.softness,
            under: self.under.map_or(-1.0, |over| over.w),
            bend: bend(self.under.unwrap_or(self.color)),
        }
    }
}

/// What `shaders/text.slang` takes per glyph, an instance of its draw.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct Params {
    color: [f32; 4],
    rect: [Vec2; 2],
    field: Texture,
    range: f32,
    grow: f32,
    softness: f32,
    /// Below 0 for none.
    under: f32,
    /// [`bend`] of the glyph drawn over it, or its own.
    bend: f32,
}

const _: () = {
    assert!(size_of::<Params>() == 56);
    assert!(offset_of!(Params, color) == 0);
    assert!(offset_of!(Params, rect) == 16);
    assert!(offset_of!(Params, field) == 32);
    assert!(offset_of!(Params, range) == 36);
    assert!(offset_of!(Params, grow) == 40);
    assert!(offset_of!(Params, softness) == 44);
    assert!(offset_of!(Params, under) == 48);
    assert!(offset_of!(Params, bend) == 52);
};
