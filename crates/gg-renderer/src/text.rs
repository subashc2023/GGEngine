//! Glyphs: a font's letters, crisp at any size.
//!
//! A glyph is drawn from its font's distance field on the engine's quad, by its own shader.

use bytemuck::NoUninit;
use gg_core::math::{Vec2, Vec4};

use crate::Texture;

/// `shaders/text.slang`, compiled by the build.
pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/text.spv"));

/// A glyph of text, drawn from its font's multi-channel signed distance field.
///
/// The field is a [data](crate::Texels::Data) texture. Its red, green and blue hold distances to
/// the glyph's edges. Their median is the distance to the nearest edge, which keeps corners sharp.
/// The median is 0.5 at the edge, rising inside and falling outside.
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
}

impl Glyph {
    pub(crate) fn params(&self) -> Params {
        Params {
            color: self.color.to_array(),
            rect: self.rect,
            field: self.field,
            range: self.range,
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
}
