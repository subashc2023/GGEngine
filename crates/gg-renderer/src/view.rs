//! The game's view, which the meshes draw into, its outline of a set of IDs, and its place in the
//! frame.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::Vec4;
use gg_core::{Result, label};
use gg_gpu::{
    Blend, ComputePipeline, Device, Format, Frame, Graph, GraphicsDesc, ImageId, Pass, PassId,
    Pipeline,
};

use crate::Viewport;
use crate::display::OutputLight;
use crate::pipelines::Pipelines;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/view.spv"));
static OUTLINE_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/outline.spv"));
static DISTANCES_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/outline_distances.spv"));

/// The widest an [`Outline`]'s band is, in pixels.
///
/// The glow reaches as far again. Each pixel looks `2 * MAX_OUTLINE + 1` pixels along its row and
/// column, so the cost grows with the width, not its square. The distances' shader holds
/// [`MAX_REACH`] pixels of a row in groupshared memory.
const MAX_OUTLINE: f32 = 8.0;

/// The most a pixel looks along a row for the outline's shape, for a band of [`MAX_OUTLINE`]:
/// `MAX_REACH` in `shaders/outline_distances.slang`.
const MAX_REACH: u32 = 17;

/// A workgroup of the distances' pass, in pixels: `GROUP_X` and `GROUP_Y` in
/// `shaders/outline_distances.slang`.
const GROUP_X: u32 = 64;
const GROUP_Y: u32 = 4;

/// An outline round the shape a set of IDs' draws make together, such as an entity's and its
/// descendants'.
///
/// - It's drawn into the view, so it shows wherever the view does, and as the view is read back.
/// - What's in front of the shape, the canvas too, neither hides it nor cuts it: the frame draws
///   the IDs' draws again, alone, to find it. So outlining the ground rings the ground's own edges,
///   not all that stands on it.
/// - It is a solid band `width` pixels past the shape's edge, with its outer edge smoothed, then a
///   glow fading over as far again.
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

/// The view's image in a frame, for the frame's pass to draw: under the UI, or where the UI paints
/// the view.
pub(crate) struct View<'a> {
    pub(crate) pass: &'a ViewPass,
    /// [`Pass::sampled`] gave the frame's pass this index.
    pub(crate) image: u32,
    /// The view's, in pixels.
    pub(crate) size: [u32; 2],
    pub(crate) placed: ImagePlacement,
}

impl View<'_> {
    /// Draws it with its top left at `origin` of the pass's target, as [`ViewPass::draw`] says.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        origin: [u32; 2],
        light: OutputLight,
        clip: Option<Viewport>,
    ) {
        let size = self.size;
        let viewport = Viewport { origin, size };
        pass.begin_label(c"view");
        (self.pass).draw(pass, viewport, self.image, self.placed, light, clip);
        pass.end_label();
    }
}

/// Draws the view's image into the frame where it's placed ([`ImagePlacement`]).
pub(crate) struct ViewPass {
    pipelines: Pipelines,
}

impl ViewPass {
    /// A pass with no format pipelines built yet; formats build lazily via [`make`](Self::make) and
    /// [`insert`](Self::insert).
    pub(crate) fn new(device: &Arc<Device>) -> Self {
        let pipelines = Pipelines::new(device, |format| {
            GraphicsDesc::new("view", SPIRV, c"fragment_main", format, Blend::Opaque)
        });
        Self { pipelines }
    }

    /// Whether a pipeline for targets of `format` has been built.
    pub(crate) fn has(&self, format: Format) -> bool {
        self.pipelines.has(format)
    }

    /// Builds a pipeline for targets of `format` on a worker thread.
    pub(crate) fn make(&self, format: Format) -> Result<Pipeline> {
        self.pipelines.make(format)
    }

    /// Installs a pipeline built by [`make`](Self::make) for `format`.
    pub(crate) fn insert(&mut self, format: Format, pipeline: Pipeline) {
        self.pipelines.insert(format, pipeline);
    }

    /// Draws the view's image, `placed` within `view`, the view's rect in the pass's target, which
    /// shows `light`.
    ///
    /// [`Pass::sampled`] gave this pass the image's index. The draw stays within the view, and
    /// within `clip` of the target if given. A placement that covers none of the view draws
    /// nothing.
    ///
    /// # Panics
    ///
    /// - If it wasn't readied for the target's format.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        view: Viewport,
        image: u32,
        placed: ImagePlacement,
        light: OutputLight,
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
        pass.set_pipeline(self.pipelines.of(pass.format()));
        let push = ViewPush {
            origin: [0, 1].map(|axis| view.origin[axis] as f32 + placed.at[axis] as f32),
            scale: [0, 1].map(|axis| placed.size[axis] as f32 / placed.shown[axis] as f32),
            size: placed.size,
            image,
            space: light.space,
            white: light.white,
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
pub struct ImagePlacement {
    /// The image's top left from the view's, in the target's pixels. Negative where it's cut off.
    pub at: [i32; 2],
    /// How large the image shows, in the target's pixels. Neither side is 0.
    pub shown: [u32; 2],
    /// The image's own size, in texels. Neither side is 0.
    pub size: [u32; 2],
}

impl ImagePlacement {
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

/// Draws an outline into the view's images, from the depth and IDs that what's outlined left as it
/// drew alone.
///
/// One pass finds how far along its row each pixel is from the nearest that it covers. A second
/// pass then draws.
pub(crate) struct OutlinePass {
    distances: ComputePipeline,
    pipelines: Pipelines,
}

/// The outline's passes in a frame's graph, the view's size, and the images they use. It's drawn
/// into each of the view's images.
pub(crate) struct OutlinePlan {
    pub(crate) alone: Alone,
    find: PassId,
    draws: [Option<PassId>; 2],
    size: [u32; 2],
    distances: ImageId,
}

/// The passes that draw what's outlined alone ([`Outlined`](crate::mesh::Outlined)), and the images
/// they leave its shape in.
pub(crate) struct Alone {
    /// Draws what its depth shows, clearing the depth first, and that depth.
    pub(crate) solid: PassId,
    pub(crate) depth: ImageId,
    /// Draws the rest over that, if there's any, and its IDs.
    pub(crate) shaded: Option<(PassId, ImageId)>,
}

fn outline_desc(format: Format) -> GraphicsDesc<'static> {
    GraphicsDesc::new(
        "outline",
        OUTLINE_SPIRV,
        c"fragment_main",
        format,
        Blend::Alpha,
    )
}

impl OutlinePass {
    /// Creates an outline pass with its distance compute pipeline and no format pipelines yet.
    /// Format pipelines build via [`make_format`](Self::make_format) and [`insert`](Self::insert).
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let distances = ComputePipeline::new(
            device,
            "outline distances",
            DISTANCES_SPIRV,
            c"distances_main",
        )?;
        let pipelines = Pipelines::new(device, outline_desc);
        Ok(Self {
            distances,
            pipelines,
        })
    }

    /// Whether a graphics pipeline for images of `format` has been built.
    pub(crate) fn has(&self, format: Format) -> bool {
        self.pipelines.has(format)
    }

    /// Builds a graphics pipeline for images of `format` without requiring an existing
    /// [`OutlinePass`], so it can run alongside [`OutlinePass::new`] in one thread scope.
    pub(crate) fn make_format(device: &Arc<Device>, format: Format) -> Result<Pipeline> {
        Pipeline::graphics(device, &outline_desc(format))
    }

    /// Installs a graphics pipeline built by [`make_format`](Self::make_format) for `format`.
    pub(crate) fn insert(&mut self, format: Format, pipeline: Pipeline) {
        self.pipelines.insert(format, pipeline);
    }

    /// Declares the passes outlining what `alone` draws in each of the view's `images`, `size`
    /// pixels, over their tonemapping passes.
    pub(crate) fn plan(
        graph: &mut Graph,
        images: [Option<ImageId>; 2],
        alone: Alone,
        size: [u32; 2],
    ) -> OutlinePlan {
        let distances = graph.scalar("outline distances", size);
        let find = graph.compute(label!("outline distances"));
        let find = (alone.shaded.iter())
            .fold(find.sample(alone.depth), |find, &(_, ids)| find.sample(ids));
        let find = find.overwrite(distances).add();
        let draws = images.map(|image| {
            let draw = graph.render(label!("outline")).keep(image?);
            Some(draw.sample(distances).add())
        });
        OutlinePlan {
            alone,
            find,
            draws,
            size,
            distances,
        }
    }

    /// Records `plan`'s passes after those that draw what's outlined alone.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &OutlinePlan, outline: Outline<'_>) {
        let width = outline.width.min(MAX_OUTLINE);
        let reach = reach(width);
        let mut pass = frame.compute(plan.find);
        let push = DistancePush {
            size: plan.size,
            depth: pass.sampled(plan.alone.depth),
            ids: (plan.alone.shaded).map_or(0, |(_, ids)| pass.sampled(ids)),
            target: pass.storage(plan.distances, 0),
            reach,
        };
        pass.set_pipeline(&self.distances);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size;
        pass.dispatch([across.div_ceil(GROUP_X), down.div_ceil(GROUP_Y), 1]);
        drop(pass);
        for draw in plan.draws.into_iter().flatten() {
            let mut pass = (frame.render(draw)).expect("the graph's own images are always there");
            pass.set_pipeline(self.pipelines.of(pass.format()));
            let push = OutlinePush {
                color: outline.color.to_array(),
                image: pass.sampled(plan.distances),
                width,
                reach,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.draw(3, 1);
        }
    }
}

/// How far along a row the outline looks for its shape, in pixels, for a band `width` wide.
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
    /// The target's [`OutputLight`].
    space: u32,
    white: f32,
}

const _: () = {
    assert!(size_of::<ViewPush>() <= 128);
    assert!(size_of::<ViewPush>() == 36);
    assert!(offset_of!(ViewPush, origin) == 0);
    assert!(offset_of!(ViewPush, scale) == 8);
    assert!(offset_of!(ViewPush, size) == 16);
    assert!(offset_of!(ViewPush, image) == 24);
    assert!(offset_of!(ViewPush, space) == 28);
    assert!(offset_of!(ViewPush, white) == 32);
};

/// What the outline's first pass pushes: `Push` in `shaders/outline_distances.slang`, field for
/// field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct DistancePush {
    size: [u32; 2],
    /// The indices among the bindless set's textures of the depth and the IDs that what's outlined
    /// left; 0 for no IDs.
    depth: u32,
    ids: u32,
    /// The distances' index among its storage images.
    target: u32,
    reach: u32,
}

const _: () = {
    assert!(size_of::<DistancePush>() <= 128);
    assert!(size_of::<DistancePush>() == 24);
    assert!(offset_of!(DistancePush, size) == 0);
    assert!(offset_of!(DistancePush, depth) == 8);
    assert!(offset_of!(DistancePush, ids) == 12);
    assert!(offset_of!(DistancePush, target) == 16);
    assert!(offset_of!(DistancePush, reach) == 20);
};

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

const _: () = {
    assert!(size_of::<OutlinePush>() <= 128);
    assert!(size_of::<OutlinePush>() == 28);
    assert!(offset_of!(OutlinePush, color) == 0);
    assert!(offset_of!(OutlinePush, image) == 16);
    assert!(offset_of!(OutlinePush, width) == 20);
    assert!(offset_of!(OutlinePush, reach) == 24);
};
