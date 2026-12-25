//! Panels: a UI's rectangles, rounded, shaded, bordered and softened, drawn on the engine's quad by
//! their own shader.

use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::math::{Vec2, Vec4};

use crate::Texture;

/// `shaders/panel.slang`, compiled by the build.
pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/panel.spv"));

/// The same for the canvas's pass ([`Added::canvas`](crate::shader::Added::canvas)).
pub(crate) static CANVAS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/panel_canvas.spv"));

/// A rectangle centered on its origin in its XY plane, facing +Z, for a UI's surfaces, shades,
/// highlights and glows.
///
/// It draws like a [`Circle`](crate::Circle): blended by straight alpha over what's drawn before
/// it, its edges smoothed over a pixel at any size. Narrower than a pixel, it draws a pixel wide
/// and fainter by as much. Its lengths are in its own units, which the draw's transform takes to
/// the world's or the canvas's. `Panel::default()` is a white unit square.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    /// Across, then up. One unit each by default.
    pub size: Vec2,
    /// Its corners' colors: top left, top right, bottom left, bottom right. Linear RGBA, alpha not
    /// premultiplied. White by default.
    ///
    /// Between them, colors ease rather than go straight, so a shade has no visible line where it
    /// starts or ends.
    pub colors: [Vec4; 4],
    /// How round its corners are, at most half its smaller side. 0 by default.
    pub radius: f32,
    /// How far in from its edge it fades to nothing, eased, for shadows and glows. 0 (the default)
    /// is crisp.
    pub softness: f32,
    /// How thick its border is, in from its edge. 0 by default.
    pub border: f32,
    /// The border's linear RGBA, over the panel's own colors.
    pub border_color: Vec4,
    /// Shows only where this texture's alpha does, stretched over it, in the panel's colors. `None`
    /// (the default) shows it whole. Until the texture has streamed, nothing shows.
    pub mask: Option<Texture>,
    /// A band of light across it, leaning like a reflection: where its middle is, from 0 at the
    /// left edge to 1 at the right, and its half width, in shares of the panel's width.
    ///
    /// A width of 0 (the default) has none. Moving it from below 0 to past 1 sweeps the panel.
    pub shine: Vec2,
    /// The band's linear RGB at its middle, added to the panel's color, and in alpha how far the
    /// panel's own alpha rises to whole under it.
    pub shine_color: Vec4,
    /// How much shows from the left, from 0 for none to 1 (the default) for all, its edge leaning
    /// as the shine does and soft.
    pub reveal: f32,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            size: Vec2::ONE,
            colors: [Vec4::ONE; 4],
            radius: 0.0,
            softness: 0.0,
            border: 0.0,
            border_color: Vec4::ZERO,
            mask: None,
            shine: Vec2::ZERO,
            shine_color: Vec4::ZERO,
            reveal: 1.0,
        }
    }
}

impl Panel {
    /// A panel `size` across and up of one color.
    pub fn plain(size: Vec2, color: Vec4) -> Self {
        Self {
            size,
            colors: [color; 4],
            ..Self::default()
        }
    }

    /// A panel `size` across and up, shading from `left` to `right`.
    pub fn across(size: Vec2, left: Vec4, right: Vec4) -> Self {
        Self {
            size,
            colors: [left, right, left, right],
            ..Self::default()
        }
    }

    /// A panel `size` across and up, shading from `top` to `bottom`.
    pub fn down(size: Vec2, top: Vec4, bottom: Vec4) -> Self {
        Self {
            size,
            colors: [top, top, bottom, bottom],
            ..Self::default()
        }
    }

    pub(crate) fn params(&self) -> Params {
        Params {
            colors: self.colors.map(|color| color.to_array()),
            border_color: self.border_color.to_array(),
            shine_color: self.shine_color.to_array(),
            size: self.size,
            shine: self.shine,
            radius: self.radius,
            softness: self.softness,
            border: self.border,
            reveal: self.reveal,
            mask: self.mask.unwrap_or(Texture::WHITE),
        }
    }
}

/// What `shaders/panel.slang` takes per panel, an instance of its draw.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct Params {
    colors: [[f32; 4]; 4],
    border_color: [f32; 4],
    shine_color: [f32; 4],
    size: Vec2,
    shine: Vec2,
    radius: f32,
    softness: f32,
    border: f32,
    reveal: f32,
    mask: Texture,
}

const _: () = {
    assert!(size_of::<Params>() == 132);
    assert!(offset_of!(Params, colors) == 0);
    assert!(offset_of!(Params, border_color) == 64);
    assert!(offset_of!(Params, shine_color) == 80);
    assert!(offset_of!(Params, size) == 96);
    assert!(offset_of!(Params, shine) == 104);
    assert!(offset_of!(Params, radius) == 112);
    assert!(offset_of!(Params, mask) == 128);
};
