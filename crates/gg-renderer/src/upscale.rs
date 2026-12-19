//! The view rendered below its size and upscaled to it (`shaders/upscale.slang`), as
//! [`RenderData::render_scale`](crate::RenderData::render_scale) asks.
//!
//! The view's draws render at the scaled size. Under TAA, the resolve upscales the colors
//! ([`taa`](crate::taa)), so the passes after it run at the view's own size, and this pass upscales
//! only the IDs, where something reads them. Otherwise the passes after the draws run at the scaled
//! size, and this pass upscales the colors and IDs before the canvas. The tonemapping sharpens the
//! colors it upscaled ([`SHARPNESS`]). The canvas, tonemap and outline draw at the view's own size.

use std::mem::offset_of;
use std::sync::Arc;
use std::thread;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_gpu::{Blend, Device, Format, GraphicsDesc, Pass, Pipeline};

use crate::parallel;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/upscale.spv"));

/// The least render scale. Below it, the view would blur past use.
pub const MIN_RENDER_SCALE: f32 = 0.25;

/// How far the tonemapping sharpens the colors this pass upscales: half of RCAS's most
/// (`shaders/tonemap.slang`'s `sharpened`).
///
/// Sharpening trades softness for flicker in motion, about one for one. Half keeps a third more
/// fine detail for a quarter more flicker. At full strength, a scale of 0.75 under SMAA is as
/// sharp as scale 1 and flickers twice as much as unsharpened (docs/DEFECTS.md's Rendering).
pub(crate) const SHARPNESS: f32 = 0.5;

/// The size a view of `size` pixels renders at by `scale`, as
/// [`RenderData::render_scale`](crate::RenderData::render_scale) says. A non-finite scale renders
/// at the view's size.
pub(crate) fn rendered(size: [u32; 2], scale: f32) -> [u32; 2] {
    let scale = if scale.is_finite() {
        scale.clamp(MIN_RENDER_SCALE, 1.0)
    } else {
        1.0
    };
    size.map(|side| ((side as f32 * scale).round() as u32).clamp(side.min(1), side))
}

/// Extra mip-level bias under TAA, sharpening texture sampling by half a mip level.
pub(crate) const TAA_MIP_BIAS: f32 = -0.5;

const _: () = assert!(TAA_MIP_BIAS.to_bits() == (-0.5_f32).to_bits());

/// What textures' derivatives are scaled by in a view of `size` pixels rendered at `rendered`: its
/// share of them, so each texture shows at the level that the view's own size would take.
///
/// Otherwise textures would blur twice, by their levels and by the upscaling. Sponza at a scale of
/// 0.65 comes 1 dB nearer to itself at 1 under TAA, and 0.3 dB under SMAA, aliasing and all.
pub(crate) fn mip_scale(rendered: [u32; 2], size: [u32; 2]) -> f32 {
    (rendered[1].max(1) as f32 / size[1].max(1) as f32).min(1.0)
}

/// Texture-derivative scale for mip selection: `mip_scale`, sharpened by `2^-0.5` under TAA.
pub(crate) fn texture_scale(rendered: [u32; 2], size: [u32; 2], antialiased: bool) -> f32 {
    let scale = mip_scale(rendered, size);
    if antialiased {
        scale * std::f32::consts::FRAC_1_SQRT_2
    } else {
        scale
    }
}

/// `Push` in `shaders/upscale.slang`.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct UpscalePush {
    colors: u32,
    ids: u32,
    rendered: [u32; 2],
    size: [u32; 2],
}

const _: () = {
    assert!(size_of::<UpscalePush>() <= 128);
    assert!(size_of::<UpscalePush>() == 24);
    assert!(offset_of!(UpscalePush, colors) == 0);
    assert!(offset_of!(UpscalePush, ids) == 4);
    assert!(offset_of!(UpscalePush, rendered) == 8);
    assert!(offset_of!(UpscalePush, size) == 16);
};

/// Upscales the view's colors and IDs, its colors alone where nothing reads the IDs, or its IDs
/// alone where TAA upscaled the colors.
pub(crate) struct UpscalePass {
    with_ids: Pipeline,
    colors: Pipeline,
    ids: Pipeline,
}

impl UpscalePass {
    /// Makes the pipelines, each on a thread of its own: [`parallel`] says why.
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let _zone = gg_core::zone!();
        thread::scope(|scope| {
            let pipeline = |name, fragment, format, ids_write| {
                parallel::make(scope, move || {
                    let desc = GraphicsDesc::new(name, SPIRV, fragment, format, Blend::Opaque);
                    Pipeline::graphics(device, &GraphicsDesc { ids_write, ..desc })
                })
            };
            let with_ids = pipeline("upscale", c"fragment_main", Format::HDR.with_ids(), true);
            let colors = pipeline("upscale colors", c"colors_main", Format::HDR, false);
            let ids = pipeline("upscale ids", c"ids_main", Format::IDS, false);
            Ok(Self {
                with_ids: with_ids.made()?,
                colors: colors.made()?,
                ids: ids.made()?,
            })
        })
    }

    /// Draws the rendered `colors`, and `ids` if the pass draws them, over the whole of `pass`'s
    /// targets, `size` pixels.
    ///
    /// They are sampled through those indices and `rendered` pixels.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        colors: u32,
        ids: Option<u32>,
        rendered: [u32; 2],
        size: [u32; 2],
    ) {
        pass.set_pipeline(match ids {
            Some(_) => &self.with_ids,
            None => &self.colors,
        });
        let push = UpscalePush {
            colors,
            ids: ids.unwrap_or(0),
            rendered,
            size,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
    }

    /// Draws the rendered `ids`, `rendered` pixels, by the nearest texel over the whole of `pass`'s
    /// lone target of IDs, `size` pixels.
    pub(crate) fn draw_ids(
        &self,
        pass: &mut Pass<'_, '_>,
        ids: u32,
        rendered: [u32; 2],
        size: [u32; 2],
    ) {
        pass.set_pipeline(&self.ids);
        let push = UpscalePush {
            colors: 0,
            ids,
            rendered,
            size,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes round to the nearest pixel, never below 1 or past the view's, and scales out of range
    /// clamp.
    #[test]
    fn rendered_sizes_round_and_clamp() {
        assert_eq!(rendered([3024, 1890], 0.5), [1512, 945]);
        assert_eq!(rendered([1280, 720], 1.0), [1280, 720]);
        assert_eq!(rendered([1280, 720], 2.0), [1280, 720]);
        assert_eq!(rendered([1280, 720], 0.0), [320, 180]);
        assert_eq!(rendered([1280, 720], f32::NAN), [1280, 720]);
        assert_eq!(rendered([1, 3], 0.25), [1, 1]);
        assert_eq!(rendered([0, 720], 0.5), [0, 360]);
    }

    /// `texture_scale` matches `mip_scale` without TAA and shifts mip selection by `TAA_MIP_BIAS`
    /// (`-0.5` levels) under TAA.
    #[test]
    fn texture_scale_biases_mips_under_taa() {
        for (rendered, size) in [
            ([1920, 1080], [1920, 1080]),
            ([1280, 720], [1920, 1080]),
            ([960, 540], [1920, 1080]),
        ] {
            let base = mip_scale(rendered, size);
            assert_eq!(texture_scale(rendered, size, false), base);
            let biased = texture_scale(rendered, size, true);
            assert!(
                (gg_core::math::libm::log2f(biased)
                    - (gg_core::math::libm::log2f(base) + TAA_MIP_BIAS))
                    .abs()
                    < 1.0e-6,
                "{rendered:?}/{size:?}: biased={biased} base={base}"
            );
        }
    }
}
