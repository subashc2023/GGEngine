//! Lines: straight lines a width in the view's pixels, drawn on the engine's quad by their own
//! shader.
//!
//! Lines are drawn as quads rather than Vulkan's lines. Vulkan's lines share one width per draw,
//! and wide and smooth lines are optional features. As quads, a run of lines of any widths is one
//! instanced draw, and draws the same on every device.

use std::mem::offset_of;

use gg_core::math::{Vec3, Vec4};

use crate::ShaderData;

/// `shaders/line.slang`, compiled by the build.
pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/line.spv"));

/// A straight line from `from` to `to`, in the space the draw's transform takes to the world's.
///
/// It's `width` pixels wide at any distance and any transform's scale. Its ends are squared off
/// half its width past its points, so lines meeting at a point leave no gap. A translucent color
/// shows darker where they overlap, though. Its edges are smoothed over a pixel. It blends by
/// straight alpha over what's drawn before it, and tests depth without writing depth. It's cut at
/// the near plane.
///
/// It tests depth as if nearer the camera by what a face it lies on comes nearer across its width.
/// So a face sloping up to 76 degrees from facing the camera hides none of it. Something in front
/// of it by less than that still shows it: 0.6% of the distance for 2 pixels wide in a 1080
/// pixel high view of 60 degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub from: Vec3,
    pub to: Vec3,
    /// Linear RGBA, alpha not premultiplied.
    pub color: Vec4,
    /// In the view's pixels. A line thinner than a pixel draws a pixel wide and fainter by as much,
    /// so it neither breaks up nor vanishes.
    pub width: f32,
}

impl Line {
    pub(crate) fn params(&self) -> Params {
        Params {
            from: self.from,
            to: self.to,
            color: self.color.to_array(),
            width: self.width,
        }
    }
}

/// What `shaders/line.slang` takes per line, an instance of its draw.
#[repr(C)]
#[derive(Clone, Copy, ShaderData)]
pub(crate) struct Params {
    from: Vec3,
    to: Vec3,
    color: [f32; 4],
    width: f32,
}

const _: () = {
    assert!(offset_of!(Params, from) == 0);
    assert!(offset_of!(Params, to) == 12);
    assert!(offset_of!(Params, color) == 24);
    assert!(offset_of!(Params, width) == 40);
    assert!(size_of::<Params>() == 44);
};
