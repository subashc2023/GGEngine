//! Depth of field: a thin lens's blur, or a tilt-shift's band of focus across the view.
//!
//! The blur is gathered at reduced size into near and far fields, then composited by their circles
//! of confusion (`shaders/depth_of_field.slang`).

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::libm::tanf;
use gg_core::math::{Mat4, Vec3};
use gg_core::{Result, label};
use gg_gpu::{
    ComputePipeline, Device, Frame, Graph, ImageId, PassId, StorageFormat, StorageImage, Target,
};

use crate::{Projection, Viewpoint, taa};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/depth_of_field.spv"));

/// Texels across and down per workgroup: `GROUP` in `shaders/depth_of_field.slang`.
const GROUP: u32 = 8;

/// Texels at reduced size per tile, each way: `TILE` in `shaders/depth_of_field.slang`.
const TILE: u32 = 8;

/// The sensor height in meters: full frame's 24 mm. Focal lengths and f-numbers are quoted for
/// full frame.
const SENSOR: f32 = 0.024;

/// The largest circle's radius, as a share of the view's height. Past it the gather's rings can't
/// blend.
const LARGEST: f32 = 0.02;

/// The most texels the largest circle spans.
///
/// Five rings of bilinear taps, prefiltered past their reach, fill a disc this wide evenly.
const MOST_TEXELS: f32 = 12.0;

/// Pixels a texel of the gather spans each way, for a view `height` pixels high.
///
/// Returns 2 up to 1,200 rows, 3 up to 1,800, and 4 up to 2,400, so the largest circle
/// ([`LARGEST`] of the height) spans at most [`MOST_TEXELS`] and the gather costs about what it
/// costs at 1,200 rows at any size.
fn scale(height: u32) -> u32 {
    ((LARGEST * height as f32 / MOST_TEXELS).ceil() as u32).max(2)
}

/// Depth of field, given by [`RenderData::depth_of_field`](crate::RenderData::depth_of_field).
///
/// It's a thin lens of the focal length the field of view takes on a 24 mm sensor. World units are
/// meters. With [`tilt_shift`](Self::tilt_shift), it blurs by height in the view instead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthOfField {
    /// The focus's distance ahead, in world units: 3 by default. It's at least twice the focal
    /// length, a lens's closest.
    pub focus_distance: f32,
    /// Focal length over aperture: 1.4 by default, a fast lens's widest.
    ///
    /// At 50° focused at 3, the far blur's radius is a third of a percent of the view's height.
    /// Each stop (×√2) divides it by √2.
    pub f_number: f32,
    /// A band of focus across the view, in place of the lens: `None` (the default) for the lens.
    pub tilt_shift: Option<TiltShift>,
}

impl Default for DepthOfField {
    fn default() -> Self {
        Self {
            focus_distance: 3.0,
            f_number: 1.4,
            tilt_shift: None,
        }
    }
}

impl DepthOfField {
    fn blurs(&self) -> bool {
        let positive = |value: f32| value.is_finite() && value > 0.0;
        positive(self.focus_distance) && positive(self.f_number)
    }
}

/// A tilt-shift's blur: rows of the view outside a band blur the more the farther from it, as a
/// photograph through a tilted lens makes a town look a miniature.
///
/// It blurs by height in the view alone, whatever the distance, with or without perspective.
/// Shares are of the view's height. Above and below the band blur alike: what's blurrier never
/// spreads over what's sharper, so the band's edges stay clean.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TiltShift {
    /// The band's middle, down from the view's top: 0.5 by default, the middle.
    pub center: f32,
    /// The band's height, all of it in focus: 0.2 by default.
    pub band: f32,
    /// The blur's radius half the view's height past the band's edge: 0.01 by default. It grows
    /// from none at the edge in proportion, up to 0.02, past which the blur's rings can't blend.
    pub blur: f32,
}

impl Default for TiltShift {
    fn default() -> Self {
        Self {
            center: 0.5,
            band: 0.2,
            blur: 0.01,
        }
    }
}

/// The circle's radius in pixels at reversed depth `z` and `y` pixels down the view: `add + mul ×
/// z + per_row × max(|y - row| - rows, 0)`.
///
/// It's positive past the focus, and within `largest`. A lens's has no rows; a tilt-shift's has no
/// depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Circle {
    add: f32,
    mul: f32,
    largest: f32,
    /// The band's middle row, half its height in rows, and the radius it adds per row past it.
    row: f32,
    rows: f32,
    per_row: f32,
}

impl Circle {
    /// Returns the circles of a view `size` pixels from `viewpoint`.
    ///
    /// None without perspective (no lens) or a focus that doesn't blur.
    ///
    /// A thin lens of focal length `f` and aperture `A = f / N` focused at `S` spreads a point at
    /// distance `d` over a circle `A f (d - S) / (d (S - f))` across on its sensor. Reversed depth
    /// is `near / d`, so the radius is linear in it: `K (1 - S z / near)`. `K` is the radius at
    /// infinity, `A f / (S - f) / 2`, in the view's pixels.
    ///
    /// A tilt-shift's circle needs no perspective. None for a blur of 0 or less, or not finite.
    pub(crate) fn new(focus: DepthOfField, viewpoint: &Viewpoint, size: [u32; 2]) -> Option<Self> {
        let height = size[1] as f32;
        if let Some(tilt) = focus.tilt_shift {
            let finite = [tilt.center, tilt.band, tilt.blur]
                .iter()
                .all(|v| v.is_finite());
            if !finite || tilt.blur <= 0.0 {
                return None;
            }
            return Some(Self {
                add: 0.0,
                mul: 0.0,
                largest: LARGEST * height,
                row: tilt.center * height,
                rows: tilt.band.max(0.0) * 0.5 * height,
                // `blur` of the height, half the height past the edge.
                per_row: tilt.blur * 2.0,
            });
        }
        let Projection::Perspective { fov, near } = viewpoint.projection else {
            return None;
        };
        if !focus.blurs() {
            return None;
        }
        let focal = SENSOR * 0.5 / tanf(fov * 0.5);
        let aperture = focal / focus.f_number;
        let distance = focus.focus_distance.max(2.0 * focal);
        let farthest = aperture * focal / (distance - focal) * 0.5 * height / SENSOR;
        Some(Self {
            add: farthest,
            mul: -farthest * distance / near,
            largest: LARGEST * height,
            row: 0.0,
            rows: 0.0,
            per_row: 0.0,
        })
    }

    /// Whether this circle varies with scene depth (thin lens), rather than screen row alone
    /// (tilt-shift).
    pub(crate) fn uses_depth(&self) -> bool {
        self.add != 0.0 || self.mul != 0.0
    }

    /// Tiles a dilation reaches each way: the largest circle's span in texels of `scale` pixels.
    fn reach(&self, scale: u32) -> u32 {
        (self.largest / scale as f32 / TILE as f32).ceil() as u32
    }
}

/// Frame targets a [`History`] takes, from [`DepthOfFieldPass::plan_coc`]'s `first`.
pub(crate) const COC_TARGETS: usize = 2;

/// Ping-pong `R32f` circle-of-confusion history at the view's size, carried across frames.
///
/// Kept apart from [`DepthOfFieldPass`] because a frame takes its images as targets while
/// recording. Dropped when a frame renders without temporal CoC resolution.
#[derive(Default)]
pub(crate) struct History {
    active: Option<[StorageImage; COC_TARGETS]>,
    staged: Option<[StorageImage; COC_TARGETS]>,
}

impl History {
    /// Ensures ping-pong CoC images match `size`, staging any replacement without touching
    /// `active`.
    ///
    /// Returns whether new images were staged (`fresh = true`), in which case the caller plans
    /// [`DepthOfFieldPass::plan_coc`] with `fresh = true` while keeping `last` intact if skipped.
    pub(crate) fn prepare(&mut self, device: &Arc<Device>, size: [u32; 2]) -> Result<bool> {
        self.staged = None;
        if self
            .active
            .as_ref()
            .is_some_and(|images| images[0].size() == size)
        {
            return Ok(false);
        }
        let image = |name| StorageImage::with_format(device, size, 1, StorageFormat::R32f, name);
        self.staged = Some([image("dof coc 0")?, image("dof coc 1")?]);
        Ok(true)
    }

    /// Promotes any staged CoC images into `active` after `Frames::begin` succeeds.
    pub(crate) fn commit(&mut self) -> bool {
        if let Some(staged) = self.staged.take() {
            self.active = Some(staged);
            true
        } else {
            false
        }
    }

    /// Drops staged CoC images without disturbing `active`.
    pub(crate) fn rollback(&mut self) {
        self.staged = None;
    }

    /// Drops the CoC history images so a view without temporal CoC resolution releases GPU memory.
    pub(crate) fn release(&mut self) {
        self.active = None;
        self.staged = None;
    }

    /// Its images as a frame's targets, in [`DepthOfFieldPass::plan_coc`]'s order.
    ///
    /// # Panics
    ///
    /// - [`prepare`](Self::prepare) hasn't made them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; COC_TARGETS] {
        self.staged
            .as_mut()
            .or(self.active.as_mut())
            .expect("a frame binds DoF CoC history once it's prepared")
            .each_mut()
            .map(Target::Storage)
    }
}

/// `CocResolve` in `shaders/depth_of_field.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct CocResolve {
    world_from_clip: Mat4,
    previous_clip_from_world: Mat4,
    size: [u32; 2],
    drawn_size: [u32; 2],
    jitter: [f32; 2],
    prev_jitter: [f32; 2],
    depth: u32,
    motion: u32,
    prev_depth: u32,
    history: u32,
    target: u32,
    held: u32,
    offsets: u32,
    add: f32,
    mul: f32,
    largest: f32,
    previous_drawn_size: [u32; 2],
}

const _: () = {
    assert!(offset_of!(CocResolve, world_from_clip) == 0);
    assert!(offset_of!(CocResolve, previous_clip_from_world) == 64);
    assert!(offset_of!(CocResolve, size) == 128);
    assert!(offset_of!(CocResolve, drawn_size) == 136);
    assert!(offset_of!(CocResolve, jitter) == 144);
    assert!(offset_of!(CocResolve, prev_jitter) == 152);
    assert!(offset_of!(CocResolve, depth) == 160);
    assert!(offset_of!(CocResolve, motion) == 164);
    assert!(offset_of!(CocResolve, prev_depth) == 168);
    assert!(offset_of!(CocResolve, history) == 172);
    assert!(offset_of!(CocResolve, target) == 176);
    assert!(offset_of!(CocResolve, held) == 180);
    assert!(offset_of!(CocResolve, offsets) == 184);
    assert!(offset_of!(CocResolve, add) == 188);
    assert!(offset_of!(CocResolve, mul) == 192);
    assert!(offset_of!(CocResolve, largest) == 196);
    assert!(offset_of!(CocResolve, previous_drawn_size) == 200);
    assert!(size_of::<CocResolve>() == 208);
};

/// `Push` in `shaders/depth_of_field.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct DepthOfFieldPush {
    size: [u32; 2],
    depth_size: [u32; 2],
    reduced_size: [u32; 2],
    tiles: [u32; 2],
    colors: u32,
    depth: u32,
    reduced: u32,
    prefiltered: u32,
    tiled: u32,
    far: u32,
    near: u32,
    target: u32,
    add: f32,
    mul: f32,
    largest: f32,
    reach: u32,
    scale: u32,
    row: f32,
    rows: f32,
    per_row: f32,
    coc: u32,
    unused_coc: u32,
    resolve: u64,
}

const _: () = {
    assert!(offset_of!(DepthOfFieldPush, size) == 0);
    assert!(offset_of!(DepthOfFieldPush, depth_size) == 8);
    assert!(offset_of!(DepthOfFieldPush, reduced_size) == 16);
    assert!(offset_of!(DepthOfFieldPush, tiles) == 24);
    assert!(offset_of!(DepthOfFieldPush, colors) == 32);
    assert!(offset_of!(DepthOfFieldPush, prefiltered) == 44);
    assert!(offset_of!(DepthOfFieldPush, add) == 64);
    assert!(offset_of!(DepthOfFieldPush, scale) == 80);
    assert!(offset_of!(DepthOfFieldPush, per_row) == 92);
    assert!(offset_of!(DepthOfFieldPush, coc) == 96);
    assert!(offset_of!(DepthOfFieldPush, unused_coc) == 100);
    assert!(offset_of!(DepthOfFieldPush, resolve) == 104);
    assert!(size_of::<DepthOfFieldPush>() == 112);
    assert!(size_of::<DepthOfFieldPush>() <= 128);
};

/// The last frame that temporally resolved circles of confusion.
#[derive(Clone, Copy)]
struct CocLast {
    frame: u64,
    sizes: [[u32; 2]; 2],
    /// Thin-lens circle parameters `(add, mul, largest)` as bit patterns: changing focus distance,
    /// aperture, or focal length invalidates stale still-view CoC history immediately.
    circle_bits: [u32; 3],
    clip_from_world: Mat4,
    jitter: [f32; 2],
    held: u32,
}

/// The six depth-of-field blur pipelines, built lazily on the first frame that blurs.
pub(crate) struct DofPipelines {
    downsample: ComputePipeline,
    prefilter: ComputePipeline,
    tiles: ComputePipeline,
    dilate: ComputePipeline,
    gather: ComputePipeline,
    composite: ComputePipeline,
}

pub(crate) struct DepthOfFieldPass {
    coc: Option<ComputePipeline>,
    blur: Option<DofPipelines>,
    last: Option<CocLast>,
}

/// A frame's temporal circle-of-confusion resolve in its graph.
///
/// `history` and `prev_depth` are the frame before's, present when the previous frame resolved at the
/// view's size.
pub(crate) struct CocPlan {
    pass: PassId,
    frame: u64,
    circle: Circle,
    drawn_size: [u32; 2],
    size: [u32; 2],
    /// How many offsets the frames cycle through ([`taa::offsets_for`]).
    offsets: usize,
    depth: ImageId,
    motion: ImageId,
    prev_depth: Option<ImageId>,
    history: Option<ImageId>,
    target: ImageId,
}

impl CocPlan {
    /// The resolved full-resolution signed circle-of-confusion image (`R32f`).
    pub(crate) fn image(&self) -> ImageId {
        self.target
    }
}

/// A frame's depth of field in its graph. It reads `coc` (or `depth`), reads then writes `colors`,
/// and owns the other images (`shaders/depth_of_field.slang`). The passes are in order.
pub(crate) struct Plan {
    circle: Circle,
    scale: u32,
    size: [u32; 2],
    /// The depth's size: the drawn size, which may be below `size`.
    depth_size: [u32; 2],
    reduced_size: [u32; 2],
    tiles: [u32; 2],
    colors: ImageId,
    depth: ImageId,
    coc: Option<ImageId>,
    reduced: ImageId,
    prefiltered: ImageId,
    tiled: ImageId,
    dilated: ImageId,
    far: ImageId,
    near: ImageId,
    passes: [PassId; 6],
}

impl DepthOfFieldPass {
    pub(crate) fn new() -> Self {
        Self {
            coc: None,
            blur: None,
            last: None,
        }
    }

    pub(crate) fn has_coc(&self) -> bool {
        self.coc.is_some()
    }

    pub(crate) fn has_blur(&self) -> bool {
        self.blur.is_some()
    }

    pub(crate) fn make_coc(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(
            device,
            "depth of field coc resolve",
            SPIRV,
            c"coc_resolve_main",
        )
    }

    pub(crate) fn make_blur(device: &Arc<Device>) -> Result<DofPipelines> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(DofPipelines {
            downsample: pipeline("depth of field downsample", c"downsample_main")?,
            prefilter: pipeline("depth of field prefilter", c"prefilter_main")?,
            tiles: pipeline("depth of field tiles", c"tiles_main")?,
            dilate: pipeline("depth of field dilate", c"dilate_main")?,
            gather: pipeline("depth of field gather", c"gather_main")?,
            composite: pipeline("depth of field composite", c"composite_main")?,
        })
    }

    pub(crate) fn install_coc(&mut self, coc: ComputePipeline) {
        self.coc = Some(coc);
    }

    pub(crate) fn install_blur(&mut self, blur: DofPipelines) {
        self.blur = Some(blur);
    }

    /// Moves what it keeps of the frame before into the space of a frame whose origin is `by`
    /// further on.
    ///
    /// What was at `p` is at `p - by`, as
    /// [`RenderData::origin`](crate::RenderData::origin) says.
    pub(crate) fn moved(&mut self, by: Vec3) {
        if let Some(last) = &mut self.last {
            let along = Mat4::from_translation(by);
            last.clip_from_world *= along;
        }
    }

    /// Forgets the frame before's resolved CoC history, so the next resolving frame uses only its
    /// own depth.
    pub(crate) fn forget(&mut self) {
        self.last = None;
    }

    /// Upper-bounds frame-arena bytes uploaded by [`record_coc`](Self::record_coc).
    pub(crate) fn coc_upload_bytes() -> usize {
        size_of::<CocResolve>().next_multiple_of(16)
    }

    /// Declares in `graph` the temporal circle-of-confusion resolve for frame `frame`, reading
    /// `depth` and `motion` (`drawn_size` pixels) and optionally `prev_depth`, and writing one of
    /// [`History`]'s ping-pong targets starting at `first` (`size` pixels).
    #[expect(
        clippy::too_many_arguments,
        reason = "the frame's images, sizes and lens circle, each apart"
    )]
    pub(crate) fn plan_coc(
        &self,
        graph: &mut Graph,
        first: usize,
        frame: u64,
        circle: Circle,
        drawn_size: [u32; 2],
        size: [u32; 2],
        offsets: usize,
        depth: ImageId,
        motion: ImageId,
        prev_depth: Option<ImageId>,
        fresh: bool,
    ) -> CocPlan {
        debug_assert!(
            circle.uses_depth(),
            "temporal CoC resolve requires a lens circle"
        );
        let images = [graph.target(first), graph.target(first + 1)];
        let (into, against) = ((frame % 2) as usize, ((frame + 1) % 2) as usize);
        let target = images[into];
        let circle_bits = [
            circle.add.to_bits(),
            circle.mul.to_bits(),
            circle.largest.to_bits(),
        ];
        let taken = (!fresh).then_some(self.last).flatten().filter(|last| {
            last.frame + 1 == frame && last.sizes[1] == size && last.circle_bits == circle_bits
        });
        let history = taken.map(|_| images[against]);
        let prev_depth = taken.and(prev_depth);
        let pass = graph.compute(label!("depth of field coc resolve"));
        let pass = [depth, motion]
            .into_iter()
            .chain(history)
            .chain(prev_depth)
            .fold(pass, |pass, image| pass.sample(image))
            .overwrite(target)
            .add();
        CocPlan {
            pass,
            frame,
            circle,
            drawn_size,
            size,
            offsets,
            depth,
            motion,
            prev_depth,
            history,
            target,
        }
    }

    /// Records `plan`'s temporal circle-of-confusion resolve and keeps this frame's view for the
    /// next.
    pub(crate) fn record_coc(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &CocPlan,
        drawn: taa::Drawn,
    ) -> Result<()> {
        let mut pass = frame.compute(plan.pass);
        let last = self.last.filter(|_| plan.history.is_some());
        let previous = last.map_or(drawn.unjittered, |last| last.clip_from_world);
        let held = last.map_or(0, |last| last.held);
        let resolve = CocResolve {
            world_from_clip: drawn.clip_from_world.inverse(),
            previous_clip_from_world: previous,
            size: plan.size,
            drawn_size: plan.drawn_size,
            jitter: drawn.jitter.to_array(),
            prev_jitter: last.map_or([0.0; 2], |last| last.jitter),
            depth: pass.sampled(plan.depth),
            motion: pass.sampled(plan.motion),
            prev_depth: plan.prev_depth.map_or(0, |prev| pass.sampled(prev)),
            history: plan.history.map_or(0, |history| pass.sampled(history)),
            target: pass.storage(plan.target, 0),
            held,
            offsets: plan.offsets as u32,
            add: plan.circle.add,
            mul: plan.circle.mul,
            largest: plan.circle.largest,
            previous_drawn_size: last.map_or(plan.drawn_size, |last| last.sizes[0]),
        };
        let push = DepthOfFieldPush {
            size: [0; 2],
            depth_size: [0; 2],
            reduced_size: [0; 2],
            tiles: [0; 2],
            colors: 0,
            depth: 0,
            reduced: 0,
            prefiltered: 0,
            tiled: 0,
            far: 0,
            near: 0,
            target: 0,
            add: 0.0,
            mul: 0.0,
            largest: 0.0,
            reach: 0,
            scale: 0,
            row: 0.0,
            rows: 0.0,
            per_row: 0.0,
            coc: 0,
            unused_coc: 0,
            resolve: pass.upload(bytemuck::bytes_of(&resolve))?.address(),
        };
        let coc_resolve = self
            .coc
            .as_ref()
            .expect("depth of field CoC pipeline prepared before frame");
        pass.set_pipeline(coc_resolve);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([
            plan.size[0].div_ceil(GROUP),
            plan.size[1].div_ceil(GROUP),
            1,
        ]);
        drop(pass);
        self.last = Some(CocLast {
            frame: plan.frame,
            sizes: [plan.drawn_size, plan.size],
            circle_bits: [
                plan.circle.add.to_bits(),
                plan.circle.mul.to_bits(),
                plan.circle.largest.to_bits(),
            ],
            clip_from_world: drawn.unjittered,
            jitter: drawn.jitter.to_array(),
            held: held.saturating_add(1),
        });
        Ok(())
    }

    /// Declares in `graph` the depth of field of the view's HDR `colors`, `size` pixels, from its
    /// `depth`, `depth_size` pixels (or pre-resolved `coc`, `size` pixels), in place. `circle` is
    /// in `size`'s pixels.
    pub(crate) fn plan(
        graph: &mut Graph,
        circle: Circle,
        colors: ImageId,
        depth: ImageId,
        coc: Option<ImageId>,
        size: [u32; 2],
        depth_size: [u32; 2],
    ) -> Plan {
        let scale = scale(size[1]);
        let reduced_size = size.map(|side| side.div_ceil(scale));
        let tiles = reduced_size.map(|side| side.div_ceil(TILE));
        let reduced = graph.hdr("depth of field reduced", reduced_size);
        let source = coc.unwrap_or(depth);
        let downsample = graph.compute(label!("depth of field downsample"));
        let downsample = (downsample.sample(colors).sample(source).overwrite(reduced)).add();
        let prefiltered = graph.hdr("depth of field prefiltered", reduced_size);
        let prefilter = graph.compute(label!("depth of field prefilter"));
        let prefilter = prefilter.sample(reduced).overwrite(prefiltered).add();
        let tiled = graph.hdr("depth of field tiles", tiles);
        let tile = graph.compute(label!("depth of field tiles"));
        let tile = tile.sample(reduced).overwrite(tiled).add();
        let dilated = graph.hdr("depth of field dilated", tiles);
        let dilate = graph.compute(label!("depth of field dilate"));
        let dilate = dilate.sample(tiled).overwrite(dilated).add();
        let far = graph.hdr("depth of field far", reduced_size);
        let near = graph.hdr("depth of field near", reduced_size);
        let gather = graph.compute(label!("depth of field gather"));
        let gather = gather.sample(prefiltered).sample(dilated);
        let gather = gather.overwrite(far).overwrite(near).add();
        let composite = graph.compute(label!("depth of field"));
        let composite = composite.sample(source).sample(far).sample(near);
        let composite = composite.write(colors).add();
        Plan {
            circle,
            scale,
            size,
            depth_size,
            reduced_size,
            tiles,
            colors,
            depth,
            coc,
            reduced,
            prefiltered,
            tiled,
            dilated,
            far,
            near,
            passes: [downsample, prefilter, tile, dilate, gather, composite],
        }
    }

    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan) {
        let Circle {
            add,
            mul,
            largest,
            row,
            rows,
            per_row,
        } = plan.circle;
        let base = DepthOfFieldPush {
            size: plan.size,
            depth_size: plan.depth_size,
            reduced_size: plan.reduced_size,
            tiles: plan.tiles,
            colors: 0,
            depth: 0,
            reduced: 0,
            prefiltered: 0,
            tiled: 0,
            far: 0,
            near: 0,
            target: 0,
            add,
            mul,
            largest,
            reach: plan.circle.reach(plan.scale),
            scale: plan.scale,
            row,
            rows,
            per_row,
            coc: 0,
            unused_coc: 0,
            resolve: 0,
        };
        let blur = self
            .blur
            .as_ref()
            .expect("depth of field blur pipelines prepared before frame");
        let [downsample, prefilter, tiles, dilate, gather, composite] = plan.passes;
        let groups =
            |size: [u32; 2], group: u32| [size[0].div_ceil(group), size[1].div_ceil(group), 1];
        let mut pass = frame.compute(downsample);
        let (depth, coc) = match plan.coc {
            Some(coc) => (0, pass.sampled(coc)),
            None => (pass.sampled(plan.depth), 0),
        };
        let push = DepthOfFieldPush {
            colors: pass.sampled(plan.colors),
            depth,
            coc,
            target: pass.storage(plan.reduced, 0),
            ..base
        };
        pass.set_pipeline(&blur.downsample);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.reduced_size, GROUP));
        drop(pass);
        let mut pass = frame.compute(prefilter);
        let push = DepthOfFieldPush {
            reduced: pass.sampled(plan.reduced),
            target: pass.storage(plan.prefiltered, 0),
            ..base
        };
        pass.set_pipeline(&blur.prefilter);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.reduced_size, GROUP));
        drop(pass);
        let mut pass = frame.compute(tiles);
        let push = DepthOfFieldPush {
            reduced: pass.sampled(plan.reduced),
            target: pass.storage(plan.tiled, 0),
            ..base
        };
        pass.set_pipeline(&blur.tiles);
        pass.push_constants(bytemuck::bytes_of(&push));
        // A workgroup per tile.
        pass.dispatch([plan.tiles[0], plan.tiles[1], 1]);
        drop(pass);
        let mut pass = frame.compute(dilate);
        let push = DepthOfFieldPush {
            tiled: pass.sampled(plan.tiled),
            target: pass.storage(plan.dilated, 0),
            ..base
        };
        pass.set_pipeline(&blur.dilate);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.tiles, GROUP));
        drop(pass);
        let mut pass = frame.compute(gather);
        let push = DepthOfFieldPush {
            prefiltered: pass.sampled(plan.prefiltered),
            tiled: pass.sampled(plan.dilated),
            far: pass.storage(plan.far, 0),
            near: pass.storage(plan.near, 0),
            ..base
        };
        pass.set_pipeline(&blur.gather);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.reduced_size, GROUP));
        drop(pass);
        let mut pass = frame.compute(composite);
        let (depth, coc) = match plan.coc {
            Some(coc) => (0, pass.sampled(coc)),
            None => (pass.sampled(plan.depth), 0),
        };
        let push = DepthOfFieldPush {
            colors: pass.storage(plan.colors, 0),
            depth,
            coc,
            far: pass.sampled(plan.far),
            near: pass.sampled(plan.near),
            ..base
        };
        pass.set_pipeline(&blur.composite);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.size, GROUP));
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Quat};

    use super::*;

    fn seen(fov: f32, near: f32) -> Viewpoint {
        Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective { fov, near },
        }
    }

    /// A thin lens's circle is none at the focus, and half the farthest's at twice the focus's
    /// distance. Nearer, it's unbounded except for the largest. The farthest's is `A f / (S - f)`
    /// on a 24 mm sensor, and doubles at half the f-number. There's none without perspective or a
    /// blurring focus.
    #[test]
    fn circles_are_a_thin_lenss() {
        let focus = DepthOfField {
            focus_distance: 4.0,
            f_number: 2.0,
            tilt_shift: None,
        };
        // A field of view whose focal length is 50 mm, because tan(fov / 2) = 12 / 50.
        let fov = 2.0 * gg_core::math::libm::atanf(12.0 / 50.0);
        let size = [1280, 720];
        let circle = Circle::new(focus, &seen(fov, 0.1), size).expect("blurs");
        assert!(circle.uses_depth());
        // At distance d, reversed depth is near / d.
        let at =
            |d: f32| (circle.add + circle.mul * 0.1 / d).clamp(-circle.largest, circle.largest);
        let farthest = 0.025 * 0.05 / (4.0 - 0.05) * 0.5 * 720.0 / 0.024;
        assert!(
            (at(f32::INFINITY) - farthest).abs() < 1e-4,
            "{}",
            at(f32::INFINITY)
        );
        assert!(at(4.0).abs() < 1e-4, "{}", at(4.0));
        assert!((at(8.0) - farthest * 0.5).abs() < 1e-4, "{}", at(8.0));
        assert!((at(2.0) + farthest).abs() < 1e-4, "{}", at(2.0));
        assert_eq!(at(0.1), -0.02 * 720.0);
        let wider = DepthOfField {
            f_number: 1.0,
            ..focus
        };
        let wide = Circle::new(wider, &seen(fov, 0.1), size).expect("blurs");
        assert!((wide.add - 2.0 * circle.add).abs() < 1e-4);
        let flat = Viewpoint::default();
        assert_eq!(Circle::new(focus, &flat, size), None);
        let still = DepthOfField {
            f_number: 0.0,
            ..focus
        };
        assert_eq!(Circle::new(still, &seen(fov, 0.1), size), None);
        // A focus nearer than twice the focal length is treated as twice the focal length. That
        // stops short of infinite circles.
        let close = DepthOfField {
            focus_distance: 0.0001,
            ..focus
        };
        let closest = Circle::new(close, &seen(fov, 0.1), size).expect("blurs");
        assert!(closest.add.is_finite() && closest.mul.is_finite());
    }

    /// A tilt-shift's circle is none within its band, and grows by its blur past each edge, alike
    /// above and below, at any depth, with or without perspective. It's capped at the largest, and
    /// there's none for no blur.
    #[test]
    fn a_tilt_shifts_circle_grows_with_the_rows_past_its_band() {
        let tilt = TiltShift {
            center: 0.4,
            band: 0.2,
            blur: 0.01,
        };
        let focus = DepthOfField {
            tilt_shift: Some(tilt),
            ..DepthOfField::default()
        };
        let size = [1000, 1000];
        for viewpoint in [seen(1.0, 0.1), Viewpoint::default()] {
            let circle = Circle::new(focus, &viewpoint, size).expect("blurs");
            assert!(!circle.uses_depth());
            assert_eq!((circle.add, circle.mul), (0.0, 0.0));
            let at = |y: f32| {
                let past = ((y - circle.row).abs() - circle.rows).max(0.0);
                (circle.per_row * past).min(circle.largest)
            };
            // The band runs from row 300 to 500.
            for y in [300.0, 400.0, 500.0] {
                assert_eq!(at(y), 0.0, "{y}");
            }
            // Half the view past an edge, the blur's 1% of 1,000 rows.
            assert!((at(1000.0) - 10.0).abs() < 1e-4, "{}", at(1000.0));
            assert!((at(250.0) - at(550.0)).abs() < 1e-4);
            let strong = TiltShift { blur: 1.0, ..tilt };
            let strong = DepthOfField {
                tilt_shift: Some(strong),
                ..focus
            };
            let capped = Circle::new(strong, &viewpoint, size).expect("blurs");
            assert_eq!(capped.largest, 20.0);
        }
        let none = DepthOfField {
            tilt_shift: Some(TiltShift { blur: 0.0, ..tilt }),
            ..focus
        };
        assert_eq!(Circle::new(none, &Viewpoint::default(), size), None);
    }

    /// Tall views scale each gather texel up so the largest circle stays within 12 texels and
    /// tile dilation stays bounded in reduced texels.
    #[test]
    fn a_texel_spans_more_pixels_in_taller_views() {
        for (height, expected) in [
            (900, 2),
            (1200, 2),
            (1201, 3),
            (1440, 3),
            (2160, 4),
            (4320, 8),
        ] {
            assert_eq!(scale(height), expected, "height {height}");
        }
        let viewpoint = seen(1.0, 0.1);
        let focus = DepthOfField::default();
        for (height, expected_reach) in [(360, 1), (900, 2), (1200, 2), (2160, 2), (4320, 2)] {
            let circle = Circle::new(focus, &viewpoint, [height, height]).expect("blurs");
            let texel = scale(height);
            assert!(
                circle.largest / texel as f32 <= MOST_TEXELS,
                "height {height} spans {} texels",
                circle.largest / texel as f32
            );
            assert_eq!(
                circle.reach(texel),
                expected_reach,
                "height {height} at scale {texel}"
            );
        }
    }
}
