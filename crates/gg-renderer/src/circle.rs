//! Circles: discs and rings, drawn on the engine's quad by their own shader.

use std::mem::offset_of;

use gg_core::math::Vec4;

use crate::ShaderData;

/// `shaders/circle.slang`, compiled by the build.
pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/circle.spv"));

/// The same for the canvas's pass ([`Added::canvas`](crate::shader::Added::canvas)).
pub(crate) static CANVAS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/circle_canvas.spv"));

/// A disc or ring filling a unit square centered on its origin in its XY plane, facing +Z.
///
/// It draws like a sprite. The draw's transform places, sizes and turns it; an uneven scale
/// draws an ellipse. It blends by straight alpha over what's drawn before it, testing depth without
/// writing it. Its edges are smoothed over a pixel at any size. Less than a pixel across, it draws
/// a pixel across and fainter by its area, so it neither flickers nor leaves a speck. Where it's
/// fully transparent it draws nothing, so picks there find what's behind it. `Circle::default()` is
/// a white disc.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    /// Linear RGBA, alpha not premultiplied. White by default.
    pub color: Vec4,
    /// How far in from its edge it's filled, as a fraction of its radius.
    ///
    /// 1 (the default) or more fills a disc. Less draws a ring: 0.1 draws one a tenth of the radius
    /// thick.
    pub thickness: f32,
    /// How far in from its edges it fades beyond the smoothed pixel, as a fraction of its radius.
    ///
    /// 0 (the default) is crisp.
    pub fade: f32,
}

impl Default for Circle {
    fn default() -> Self {
        Self {
            color: Vec4::ONE,
            thickness: 1.0,
            fade: 0.0,
        }
    }
}

impl Circle {
    pub(crate) fn params(&self) -> Params {
        Params {
            color: self.color.to_array(),
            thickness: self.thickness,
            fade: self.fade,
        }
    }
}

/// What `shaders/circle.slang` takes per circle, an instance of its draw.
#[repr(C)]
#[derive(Clone, Copy, ShaderData)]
pub(crate) struct Params {
    color: [f32; 4],
    thickness: f32,
    fade: f32,
}

const _: () = {
    assert!(offset_of!(Params, color) == 0);
    assert!(offset_of!(Params, thickness) == 16);
    assert!(offset_of!(Params, fade) == 20);
    assert!(size_of::<Params>() == 24);
};
