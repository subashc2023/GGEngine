//! The game's view, which the meshes draw into, its outline of a set of IDs, and its place in the
//! frame.

use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::Vec4;
use gg_core::{Result, label};
use gg_gpu::{
    Blend, ColorImage, ComputePipeline, Device, Format, Frame, Graph, GraphicsDesc, ImageId, Pass,
    PassId, Pipeline,
};

use crate::Viewport;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/view.spv"));
static OUTLINE_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/outline.spv"));
static DISTANCES_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/outline_distances.spv"));

/// The widest an [`Outline`]'s band is, in pixels.
///
/// The glow reaches as far again. Each pixel looks `2 * MAX_OUTLINE + 1` pixels along its row and
/// column, so the cost grows with the width, not its square. The distances' shader holds
/// [`MAX_REACH`] pixels of a row in groupshared memory.
const MAX_OUTLINE: f32 = 8.0;

/// The most a pixel looks along a row for the outline's IDs, for a band of [`MAX_OUTLINE`]:
/// `MAX_REACH` in `shaders/outline_distances.slang`.
const MAX_REACH: u32 = 17;

/// A workgroup of the distances' pass, in pixels: `GROUP_X` and `GROUP_Y` in
/// `shaders/outline_distances.slang`.
const GROUP_X: u32 = 64;
const GROUP_Y: u32 = 4;

/// Shows the game's view where the main window's UI paints it, as an egui `PaintCallback`.
///
/// The view sits at the callback's rect's top left, at the view's size. It is clipped like the UI
/// clips the callback, and drawn in the UI's order. So the view can be a panel among the UI's,
/// under some and over others, rather than at [`RenderData::viewport`]'s origin under the whole UI.
///
/// [`RenderData::viewport`]: crate::RenderData::viewport
#[derive(Debug)]
pub struct ViewCallback;

/// An outline round what the game's view shows of a set of IDs' draws, such as an entity's and its
/// descendants'.
///
/// It's drawn into the view, so it shows wherever the view does, and as the view is read back. It
/// rings the shape that the IDs' pixels on top make together. It rings inside that shape too, where
/// another ID's draw covers part, but not what's hidden. It is a solid band `width` pixels past
/// their edge, with its outer edge smoothed, then a glow fading over as far again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline<'a> {
    /// Sorted, without 0 (draws of no entity) or repeats. An empty slice outlines nothing. The
    /// renderer searches them as they are and checks them only in debug builds.
    pub ids: &'a [u64],
    /// The band's color, in linear RGBA, alpha not premultiplied. The glow's color is the same at
    /// up to half the alpha.
    pub color: Vec4,
    /// The band's width, in the view's pixels: at most 8. A wider band draws 8. 0 or less, or NaN,
    /// outlines nothing. The glow reaches as far again.
    pub width: f32,
}

impl Outline<'_> {
    /// Whether it has IDs and a width.
    pub(crate) fn shows(&self) -> bool {
        !self.ids.is_empty() && self.width > 0.0
    }
}

/// Draws the view's image into the frame where it's placed ([`Placed`]).
pub(crate) struct ViewPass {
    pipeline: Pipeline,
}

impl ViewPass {
    pub(crate) fn new(device: &Arc<Device>, format: Format) -> Result<Self> {
        let pipeline = Pipeline::graphics(
            device,
            &GraphicsDesc {
                name: "view",
                spirv: SPIRV,
                vertex: c"vertex_main",
                mesh: None,
                fragment: Some(c"fragment_main"),
                format,
                blend: Blend::Opaque,
                depth_write: false,
                ids_write: false,
                depth_bias: 0.0,
                depth_clamp: false,
            },
        )?;
        Ok(Self { pipeline })
    }

    /// Draws the view's image, `placed` within `view`, the view's rect in the pass's target.
    ///
    /// [`Pass::sampled`] gave this pass the image's index. The draw stays within the view, and
    /// within `clip` of the target if given. A placement that covers none of the view draws
    /// nothing.
    ///
    /// # Panics
    ///
    /// - If the pass's target is of another format than the pass's.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        view: Viewport,
        image: u32,
        placed: Placed,
        clip: Option<Viewport>,
    ) {
        let Some(covered) = placed.covers(view) else {
            return;
        };
        let scissor = match clip {
            Some(clip) => match covered.within(clip) {
                Some(scissor) => scissor,
                None => return,
            },
            None => covered,
        };
        pass.set_viewport(covered.origin, covered.size);
        // After the viewport, because setting the viewport sets the scissor to it.
        pass.set_scissor(scissor.origin, scissor.size);
        pass.set_pipeline(&self.pipeline);
        let push = ViewPush {
            origin: [0, 1].map(|axis| view.origin[axis] as f32 + placed.at[axis] as f32),
            scale: [0, 1].map(|axis| placed.size[axis] as f32 / placed.shown[axis] as f32),
            size: placed.size,
            image,
            pad: 0,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
    }
}

/// Where the view's image shows within the view, and how large.
///
/// The image is scaled to `shown`, blending texels where it isn't at its own size. The rest of the
/// view is the frame's clear color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    /// The image's top left from the view's, in the target's pixels. Negative where it's cut off.
    pub at: [i32; 2],
    /// How large the image shows, in the target's pixels. Neither side is 0.
    pub shown: [u32; 2],
    /// The image's own size, in texels. Neither side is 0.
    pub size: [u32; 2],
}

impl Placed {
    /// An image `size` texels across and down at the view's top left, a pixel a texel.
    pub fn whole(size: [u32; 2]) -> Self {
        Self {
            at: [0, 0],
            shown: size,
            size,
        }
    }

    /// The part of `view` the image covers, if any.
    fn covers(&self, view: Viewport) -> Option<Viewport> {
        let side = |axis: usize| {
            let start = i64::from(self.at[axis]).max(0);
            let end = (i64::from(self.at[axis]) + i64::from(self.shown[axis]))
                .min(i64::from(view.size[axis]));
            (end > start).then(|| {
                let start = start as u32;
                (view.origin[axis] + start, end as u32 - start)
            })
        };
        let ((x, width), (y, height)) = (side(0)?, side(1)?);
        Some(Viewport {
            origin: [x, y],
            size: [width, height],
        })
    }
}

/// Draws an outline into the view's image, of [`ColorImage::FORMAT`], from the IDs its draws wrote
/// beside it.
///
/// One pass finds how far along its row each pixel is from the nearest of the outline's IDs. A
/// second pass then draws.
pub(crate) struct OutlinePass {
    distances: ComputePipeline,
    pipeline: Pipeline,
}

/// The outline's two passes in a frame's graph, the view's size, and the images they use.
pub(crate) struct OutlinePlan {
    find: PassId,
    draw: PassId,
    size: [u32; 2],
    ids: ImageId,
    distances: ImageId,
}

impl OutlinePass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let distances = ComputePipeline::new(
            device,
            "outline distances",
            DISTANCES_SPIRV,
            c"distances_main",
        )?;
        let pipeline = Pipeline::graphics(
            device,
            &GraphicsDesc {
                name: "outline",
                spirv: OUTLINE_SPIRV,
                vertex: c"vertex_main",
                mesh: None,
                fragment: Some(c"fragment_main"),
                format: ColorImage::FORMAT,
                blend: Blend::Alpha,
                depth_write: false,
                ids_write: false,
                depth_bias: 0.0,
                depth_clamp: false,
            },
        )?;
        Ok(Self {
            distances,
            pipeline,
        })
    }

    /// Declares the passes outlining the view, `size` pixels, in its `color`, from its `ids`, over
    /// the view's tonemapping pass.
    pub(crate) fn plan(
        graph: &mut Graph,
        color: ImageId,
        ids: ImageId,
        size: [u32; 2],
    ) -> OutlinePlan {
        let distances = graph.scalar("outline distances", size);
        let find = (graph.compute(label!("outline distances")))
            .sample(ids)
            .overwrite(distances)
            .add();
        let draw = (graph.render(label!("outline")))
            .keep(color)
            .sample(distances)
            .add();
        OutlinePlan {
            find,
            draw,
            size,
            ids,
            distances,
        }
    }

    /// Records `plan`'s passes, uploading the outline's `ids` for the first.
    pub(crate) fn record(
        &self,
        frame: &mut Frame<'_>,
        plan: &OutlinePlan,
        outline: Outline<'_>,
    ) -> Result<()> {
        debug_assert!(
            outline.ids.first() != Some(&0) && outline.ids.is_sorted_by(|a, b| a < b),
            "an outline's IDs are sorted, without 0 or repeats"
        );
        let width = outline.width.min(MAX_OUTLINE);
        let reach = reach(width);
        let mut pass = frame.compute(plan.find);
        let push = DistancePush {
            list: pass.upload(bytemuck::cast_slice(outline.ids))?.address(),
            size: plan.size,
            image: pass.sampled(plan.ids),
            target: pass.storage(plan.distances, 0),
            count: outline.ids.len() as u32,
            reach,
        };
        pass.set_pipeline(&self.distances);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size;
        pass.dispatch([across.div_ceil(GROUP_X), down.div_ceil(GROUP_Y), 1]);
        drop(pass);
        let mut pass = (frame.render(plan.draw)).expect("the graph's own images are always there");
        pass.set_pipeline(&self.pipeline);
        let push = OutlinePush {
            color: outline.color.to_array(),
            image: pass.sampled(plan.distances),
            width,
            reach,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
        Ok(())
    }
}

/// How far along a row the outline looks for its IDs, in pixels, for a band `width` wide.
///
/// It looks as far as its glow reaches, plus one pixel, so the distances' end isn't an edge of the
/// outline.
fn reach(width: f32) -> u32 {
    let reach = (2.0 * width).ceil() as u32 + 1;
    debug_assert!(
        reach <= MAX_REACH,
        "a band of {width} pixels reaches {reach}"
    );
    reach
}

/// What the view pass pushes: `Push` in `shaders/view.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct ViewPush {
    /// The image's top left in the target, in pixels.
    origin: [f32; 2],
    /// The image's texels per target pixel, across and down.
    scale: [f32; 2],
    /// The image's size, in texels.
    size: [u32; 2],
    /// The view's image's index in the bindless set.
    image: u32,
    pad: u32,
}

/// What the outline's first pass pushes: `Push` in `shaders/outline_distances.slang`, field for
/// field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct DistancePush {
    /// The IDs' address. Each ID is uploaded as little-endian halves, low first, like the view's
    /// IDs hold them.
    list: u64,
    size: [u32; 2],
    /// The view's IDs' index among the bindless set's textures, and the distances' among its
    /// storage images.
    image: u32,
    target: u32,
    count: u32,
    reach: u32,
}

/// What the outline's second pass pushes: `Push` in `shaders/outline.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct OutlinePush {
    /// Linear RGBA, alpha not premultiplied.
    color: [f32; 4],
    /// The distances' index in the bindless set.
    image: u32,
    /// The band's width in pixels.
    width: f32,
    reach: u32,
}
