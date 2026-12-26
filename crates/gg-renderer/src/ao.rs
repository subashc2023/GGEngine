//! Ambient occlusion: how much of the light from all around reaches each point the view shows.
//!
//! It counts the light that gets past what's near the point, and it's found from the view's depth.
//! `shaders/ao.slang` computes XeGTAO's ground-truth ambient occlusion in compute passes, into an
//! image of the size the view is drawn at. The passes run after the opaque depth and before
//! shading. A [`History`] averages the occlusion over frames, so its screen-space noise doesn't
//! stay put as the view moves.
//!
//! Under bounce light it's how much of the probes' light reaches each point: near things take the light
//! that the probes hold from their ways, and give what they showed in the frame before. So each frame
//! keeps its light for the next ([`AoPass::plan_light`]).
//!
//! A view of more than [`HALF_ABOVE`] pixels computes it at half that size across and down: see
//! [`occlusion_size`]. A last pass then upsamples it, weighting each neighbor by how near its depth
//! is.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
use gg_core::{Result, label};
use gg_gpu::{
    BufferId, ComputePass, ComputePipeline, Device, Frame, Graph, ImageId, PassId, StorageFormat,
    StorageImage, Target,
};

use crate::bounce_light::{CASCADES, OCCLUSION_CELLS, PROBES};
use crate::mesh::FrameData;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ao.spv"));

/// Pixels across and down per occlusion or denoise workgroup: `GROUP` in `shaders/ao.slang`. Each
/// prefilter thread takes 2 by 2 pixels.
const GROUP: u32 = 8;

/// The view-space depth's levels: `LEVELS` in `shaders/ao.slang`, XeGTAO's
/// `XE_GTAO_DEPTH_MIP_LEVELS`.
const LEVELS: u32 = 5;

/// The power a strength of 1 raises visibility to: XeGTAO's `XE_GTAO_DEFAULT_FINAL_VALUE_POWER`.
const FINAL_VALUE_POWER: f32 = 2.2;

/// How much a denoise keeps of each pixel's own term against its neighbors'.
///
/// The last denoise uses XeGTAO's `DenoiseBlurBeta`. The denoises before it use a fifth of it, so
/// they blur more.
const BLUR: f32 = 1.2;

/// Denoises per frame: XeGTAO's soft preset, at any antialiasing.
///
/// XeGTAO's sharp preset (one denoise) relies on temporal antialiasing. Here the history averages 8
/// frames instead: see [`History::noise`]. One denoise averaged that way is grainier than three by
/// about a sixth, per the GPU test `ambient_occlusion_averages_its_noise_away`. Fewer denoises also
/// widen the range that bounds the history, so they leave more trail behind what moves.
const DENOISES: usize = 3;

/// Frames of noise a still view cycles through, and its history averages.
///
/// There are as many as temporal antialiasing's offsets. So each offset draws a still pixel the
/// way it did a cycle before, which the resolve asks of what it keeps unclipped. The same count is
/// also the number of such cycles in XeGTAO's 64 frames of noise. A moving view goes on through
/// those cycles.
const PHASES: u64 = 8;
const CYCLES: u64 = 8;

/// The most pixels a view can have and still compute its occlusion at its own size: 1920 by 1080.
///
/// Past that, as on a Retina screen, the cost grows with the pixels while a pixel's detail shows
/// less. At 3024 by 1890 on an M3 Pro, the full size took 6.2 ms and half took 2. Half loses the
/// darkening of creases a few pixels across, but the shaded view there hardly shows that darkening.
const HALF_ABOVE: u64 = 1920 * 1080;

/// Returns the size a `view` drawn at `size` computes its ambient occlusion at.
///
/// The size is half of `size`, rounded up, if `half` says so. If `half` is `None`, it's half when the
/// view has more than [`HALF_ABOVE`] pixels, however small it's drawn. By the drawn size, a Retina
/// view's occlusion took twice the pixels at a render scale of 0.5 that it takes at 0.67. Otherwise
/// it's `size`.
pub(crate) fn occlusion_size(size: [u32; 2], view: [u32; 2], half: Option<bool>) -> [u32; 2] {
    let pixels = u64::from(view[0]) * u64::from(view[1]);
    if half.unwrap_or(pixels > HALF_ABOVE) {
        size.map(|side| side.div_ceil(2))
    } else {
        size
    }
}

/// How the view's ambient occlusion darkens the light from all around.
///
/// See [`RenderData::ambient_occlusion`](crate::RenderData::ambient_occlusion).
///
/// It darkens the sky's diffuse and specular light by how much of it nearby depth hides, never the
/// frame's lights. Under [bounce light](crate::BounceLight) it darkens the light of the probes and the sky
/// only where what's near shows less than they say comes from its way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AmbientOcclusion {
    /// How far away something can hide a point's light, in world units.
    ///
    /// Its effect fades over the farther part. 0.5 by default, like XeGTAO. If it isn't positive
    /// and finite, nothing occludes and none of the passes run.
    pub radius: f32,
    /// How much it darkens: the light let through is raised to this times XeGTAO's 2.2, or under bounce
    /// light to this alone.
    ///
    /// 1 (the default) darkens like XeGTAO, or as the light does; more darkens more. If it isn't
    /// positive and finite, nothing darkens and none of the passes run.
    pub strength: f32,
}

impl Default for AmbientOcclusion {
    fn default() -> Self {
        Self {
            radius: 0.5,
            strength: 1.0,
        }
    }
}

impl AmbientOcclusion {
    /// Whether radius and strength are both positive and finite.
    pub(crate) fn darkens(&self) -> bool {
        let positive = |value: f32| value.is_finite() && value > 0.0;
        positive(self.radius) && positive(self.strength)
    }
}

/// Unprojects the view's pixels, like `Push` in `shaders/ao.slang` and the reflections' trace.
///
/// A point's view-space X and Y, from texture coordinates (top left origin), are
/// `(view_mul * uv + view_add) * depth`. Its view-space depth (distance ahead), from the view's
/// depth `z`, is `depth_mul / (depth_add + z)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Unprojection {
    pub(crate) view_mul: Vec2,
    pub(crate) view_add: Vec2,
    pub(crate) depth_mul: f32,
    pub(crate) depth_add: f32,
}

impl Unprojection {
    /// Makes one from a perspective's `clip_from_view`.
    ///
    /// The perspective is as [`Viewpoint`](crate::Viewpoint)'s projection makes it and
    /// antialiasing moves it. Its fourth row is (0, 0, -1, 0), so clip W is the distance ahead,
    /// `d`, which is the view space's -Z. Normalized X is `(row0.x * x - row0.z * d) / d`, Y
    /// likewise, and depth is `(row2.w - row2.z * d) / d`. This solves those for X, Y and `d`.
    /// Normalized coordinates are `uv * 2 - 1`, with Y down like Vulkan's clip space, so the Y
    /// found points up.
    pub(crate) fn new(clip_from_view: Mat4) -> Self {
        let [row0, row1, row2] = [0, 1, 2].map(|row| clip_from_view.row(row));
        Self {
            view_mul: Vec2::new(2.0 / row0.x, 2.0 / row1.y),
            view_add: Vec2::new((row0.z - 1.0) / row0.x, (row1.z - 1.0) / row1.y),
            depth_mul: row2.w,
            depth_add: row2.z,
        }
    }
}

/// `Push` in `shaders/ao.slang`, field for field, for every pass.
#[repr(C)]
#[derive(Clone, Copy, Default, NoUninit)]
struct Push {
    levels: u64,
    terms: u64,
    denoised: u64,
    view_mul: [f32; 2],
    view_add: [f32; 2],
    depth_mul: f32,
    depth_add: f32,
    size: [u32; 2],
    view: [u32; 2],
    depths: [u32; 2],
    target: u32,
    radius: f32,
    power: f32,
    noise: u32,
    blur: f32,
    starts: [u32; LEVELS as usize - 1],
    step: u32,
    occluded: u32,
    unexposed: f32,
    accumulation: u64,
}

const _: () = {
    assert!(offset_of!(Push, levels) == 0);
    assert!(offset_of!(Push, terms) == 8);
    assert!(offset_of!(Push, denoised) == 16);
    assert!(offset_of!(Push, view_mul) == 24);
    assert!(offset_of!(Push, view_add) == 32);
    assert!(offset_of!(Push, size) == 48);
    assert!(offset_of!(Push, view) == 56);
    assert!(offset_of!(Push, depths) == 64);
    assert!(offset_of!(Push, starts) == 92);
    assert!(offset_of!(Push, accumulation) == 120);
    assert!(size_of::<Push>() == 128);
    assert!(size_of::<Push>() <= 128);
};

/// `Accumulation` in `shaders/ao.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Accumulation {
    previous_clip_from_view: Mat4,
    previous_clip_from_world: Mat4,
    history: u32,
    accumulated: u32,
    taken: u32,
    motions: [u32; 2],
    previous_view: u32,
    offset: [f32; 2],
    world_from_ahead: Mat4,
    cells: [Vec4; CASCADES],
    reaches: [f32; CASCADES],
    frame: u64,
    lights: u64,
    shown: u32,
    kept: u32,
    unused_too: [u32; 2],
}

const _: () = {
    assert!(offset_of!(Accumulation, previous_clip_from_view) == 0);
    assert!(offset_of!(Accumulation, previous_clip_from_world) == 64);
    assert!(offset_of!(Accumulation, history) == 128);
    assert!(offset_of!(Accumulation, accumulated) == 132);
    assert!(offset_of!(Accumulation, taken) == 136);
    assert!(offset_of!(Accumulation, motions) == 140);
    assert!(offset_of!(Accumulation, previous_view) == 148);
    assert!(offset_of!(Accumulation, offset) == 152);
    assert!(offset_of!(Accumulation, world_from_ahead) == 160);
    assert!(offset_of!(Accumulation, cells) == 224);
    assert!(offset_of!(Accumulation, reaches) == 288);
    assert!(offset_of!(Accumulation, frame) == 304);
    assert!(offset_of!(Accumulation, shown) == 320);
    assert!(size_of::<Accumulation>() == 336);
    // `LAST_PROBES` there.
    assert!(PROBES[0] == 24 && PROBES[1] == 12 && PROBES[2] == 24);
};

/// Maps the occlusion's view space to where an earlier frame saw each point.
///
/// It goes from the occlusion's view space (X right, Y up, Z ahead) to `previous_clip_from_world`'s
/// clip space, through `world_from_view` (looking down -Z).
fn reprojection(previous_clip_from_world: Mat4, world_from_view: Mat4) -> Mat4 {
    previous_clip_from_world * world_from_view * Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0))
}

/// A size as [`Accumulation::previous_view`] holds it.
fn packed_size([across, down]: [u32; 2]) -> u32 {
    across | down << 16
}

/// Frame targets a [`History`] takes, from [`AoPass::plan`]'s `first`.
pub(crate) const TARGETS: usize = 3;

/// The ambient occlusion's history, kept from frame to frame.
///
/// - It holds two images of the most that the occlusion's size may be ([`occlusion_size`]), and one of the
///   light the view showed. They're remade when that size changes, and dropped by a frame without
///   ambient occlusion. A view drawn smaller takes their first rows and columns, so what they hold
///   outlives a change of its size.
/// - Each frame accumulates into the image the last frame didn't, against the other.
/// - It keeps how the last accumulating frame drew the view, forgotten with the images.
/// - It keeps which frames' noise frames take.
///
/// It's apart from [`AoPass`] because a frame takes its images as targets while recording.
///
/// `N` images, as [`near`](crate::near) keeps six.
pub(crate) struct History<const N: usize = TARGETS> {
    names: [(&'static str, StorageFormat); N],
    active: Option<[StorageImage; N]>,
    staged: Option<[StorageImage; N]>,
    last: Option<Accumulated>,
    /// Frames accumulated. The count picks each frame's noise among [`PHASES`].
    ///
    /// `moving` counts the frames that saw from elsewhere than the frame before, and it moves the
    /// cycle on. So the noise left in a moving view isn't the same few frames' noise over and
    /// over. The history carries that noise with the world, so repeated noise would stay on screen
    /// in a slow move. A view moving every frame takes XeGTAO's 64 frames in their order. Each
    /// pixel's noise steps a lattice by a frame's place. Steps of 9 would cover under a quarter as
    /// far along one of the lattice's two ways.
    accumulated: u64,
    moving: u64,
}

/// The last frame that accumulated: its number, the view's size (not the occlusion's), and its
/// world-to-clip matrix without antialiasing's offset.
#[derive(Clone, Copy)]
struct Accumulated {
    frame: u64,
    size: [u32; 2],
    unjittered: Mat4,
}

impl Default for History {
    fn default() -> Self {
        Self::named([
            ("ambient occlusion history 0", StorageFormat::Rgba16f),
            ("ambient occlusion history 1", StorageFormat::Rgba16f),
            ("ambient occlusion light", StorageFormat::R32f),
        ])
    }
}

impl<const N: usize> History<N> {
    /// An empty one, its images to have these names and formats.
    pub(crate) fn named(names: [(&'static str, StorageFormat); N]) -> Self {
        Self {
            names,
            active: None,
            staged: None,
            last: None,
            accumulated: 0,
            moving: 0,
        }
    }

    /// The frames it has accumulated.
    pub(crate) fn count(&self) -> u64 {
        self.accumulated
    }

    /// Moves what it keeps into the space of a frame whose origin is `by` further along.
    ///
    /// What was at `p` is at `p - by`: see [`RenderData::origin`](crate::RenderData::origin).
    pub(crate) fn moved(&mut self, by: Vec3) {
        if let Some(last) = &mut self.last {
            last.unjittered *= Mat4::from_translation(by);
        }
    }

    /// Stages new images at `size` if none exist or their size differs, keeping `active` and
    /// `last` intact until `Frames::begin` succeeds.
    pub(crate) fn prepare(&mut self, device: &Arc<Device>, size: [u32; 2]) -> Result<()> {
        self.staged = None;
        if (self.active.as_ref()).is_some_and(|images| images[0].size() == size) {
            return Ok(());
        }
        let mut images = Vec::with_capacity(N);
        for (name, format) in self.names {
            images.push(StorageImage::with_format(device, size, 1, format, name)?);
        }
        self.staged = images.try_into().ok();
        Ok(())
    }

    /// Promotes staged images into `active` after `Frames::begin` succeeds.
    pub(crate) fn commit(&mut self) {
        if let Some(staged) = self.staged.take() {
            self.active = Some(staged);
            self.last = None;
        }
    }

    /// Drops staged images without disturbing `active` or `last`.
    pub(crate) fn rollback(&mut self) {
        self.staged = None;
    }

    /// Drops its images and what they accumulated, like a frame without ambient occlusion does.
    /// Images made again hold nothing until a frame accumulates.
    pub(crate) fn forget(&mut self) {
        // They retire once the GPU is done with them.
        self.active = None;
        self.staged = None;
        self.last = None;
    }

    /// Returns the world-to-clip matrix, without antialiasing's offset, that frame `frame`
    /// accumulates against.
    ///
    /// It's the last accumulating frame's matrix, if that frame was the one before, the view isn't
    /// `cut`, and no fresh replacement images are staged.
    pub(crate) fn against(&self, frame: u64, cut: bool) -> Option<Mat4> {
        (self.last)
            .filter(|last| !cut && self.staged.is_none() && last.frame + 1 == frame)
            .map(|last| last.unjittered)
    }

    /// The view's size as the last accumulating frame drew it, or `size` before any.
    pub(crate) fn drawn_before(&self, size: [u32; 2]) -> [u32; 2] {
        self.last.map_or(size, |last| last.size)
    }

    /// Whether `unjittered` (world to clip, without antialiasing's offset) sees from elsewhere than
    /// the last accumulating frame.
    fn sees_elsewhere(&self, unjittered: Mat4) -> bool {
        self.last.is_none_or(|last| last.unjittered != unjittered)
    }

    /// Which of XeGTAO's 64 frames of noise the next accumulating frame takes.
    ///
    /// A still view cycles through [`PHASES`] of them. A moving one moves the cycle on every
    /// [`PHASES`] frames.
    pub(crate) fn noise(&self, unjittered: Mat4) -> u32 {
        let moving = self.moving + u64::from(self.sees_elsewhere(unjittered));
        let cycle = moving / PHASES % CYCLES;
        (self.accumulated % PHASES + PHASES * cycle) as u32
    }

    /// Notes that submitted frame `frame` accumulated at `size`, for the next frame to accumulate
    /// against.
    ///
    /// The frame was drawn by `unjittered`, from the world to clip space, but for antialiasing's
    /// offset.
    pub(crate) fn accumulated(&mut self, frame: u64, size: [u32; 2], unjittered: Mat4) {
        self.moving += u64::from(self.sees_elsewhere(unjittered));
        self.accumulated += 1;
        self.last = Some(Accumulated {
            frame,
            size,
            unjittered,
        });
    }

    /// Its images as targets, at the indices [`AoPass::plan`] gives them.
    ///
    /// # Panics
    ///
    /// - [`prepare`](Self::prepare) hasn't made them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; N] {
        let images = self
            .staged
            .as_mut()
            .or(self.active.as_mut())
            .expect("a frame binds AO's history once it's prepared");
        images.each_mut().map(Target::Storage)
    }
}

/// Lays out the view-space depth's levels at `size` back to back, the way the shader reads them.
///
/// Each level is half the last, rounded down, and at least a texel. Returns where each level after
/// the first starts, in texels, and their total bytes.
fn levels(size: [u32; 2]) -> ([u32; LEVELS as usize - 1], u64) {
    let [width, height] = size.map(u64::from);
    let texels = |level: u32| (width >> level).max(1) * (height >> level).max(1);
    let mut starts = [0; LEVELS as usize - 1];
    let mut start = texels(0);
    for (level, at) in (1..).zip(&mut starts) {
        // A start is within a texture's largest size squared, and a u32 holds that.
        *at = start as u32;
        start += texels(level);
    }
    (starts, start * 4)
}

/// Computes the view's ambient occlusion.
///
/// Its passes are the depth prefilter, the occlusion, the denoises before the last, the last
/// denoise, and at half size the upsample.
pub(crate) struct AoPass {
    /// Without bounce light's probes, then with.
    prefilter: [ComputePipeline; 2],
    occlusion: [ComputePipeline; 2],
    denoise: ComputePipeline,
    denoise_last: ComputePipeline,
    upsample: ComputePipeline,
    light: ComputePipeline,
}

/// A frame's ambient occlusion in its graph.
///
/// It takes the nearer of `depths`. `history` is the image it accumulates against, with the matrix
/// that drew that image.
pub(crate) struct Plan {
    /// The occlusion's size, and the size the view is drawn at.
    size: [u32; 2],
    view: [u32; 2],
    depths: [ImageId; 2],
    motions: [Option<ImageId>; 2],
    levels: BufferId,
    /// The occlusion writes them, and the denoises read and write them by turns.
    terms: [BufferId; 2],
    image: ImageId,
    accumulated: ImageId,
    history: Option<(ImageId, Mat4)>,
    prefilter: PassId,
    occlusion: PassId,
    denoises: [PassId; DENOISES],
    /// Only at half size: upsamples the last denoise's accumulated image into `image`.
    upsample: Option<PassId>,
    lit: Option<LitPlan>,
}

/// What it plans under bounce light.
struct LitPlan {
    /// The levels of the light the view showed, laid out as the depth's from the second on.
    lights: BufferId,
    /// The [`History`]'s image of that light, and [`Lit::kept`], where the history goes on.
    shown: ImageId,
    kept: Option<Showed>,
}

/// A frame's pass that keeps the light its view shows.
pub(crate) struct LightPlan {
    pass: PassId,
    colors: ImageId,
    shown: ImageId,
    size: [u32; 2],
    view: [u32; 2],
}

/// How a frame found its occlusion, for the next frame to take it by.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Found {
    /// Whether under bounce light.
    pub(crate) lit: bool,
    /// The view whose light is kept, if any.
    pub(crate) light: Option<Showed>,
}

/// How a view was drawn whose light is kept.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Showed {
    /// Its matrix, world to clip, without antialiasing's offset.
    pub(crate) unjittered: Mat4,
    /// The size it was drawn at.
    pub(crate) size: [u32; 2],
}

impl Found {
    /// Moves what it keeps as [`History::moved`] does.
    pub(crate) fn moved(&mut self, by: Vec3) {
        if let Some(light) = &mut self.light {
            light.unjittered *= Mat4::from_translation(by);
        }
    }
}

/// What a frame's occlusion reads under bounce light: the images of the probes and the sky, and the
/// [`Found::light`] of the frame before.
pub(crate) struct Lit<I> {
    pub(crate) images: I,
    pub(crate) kept: Option<Showed>,
}

impl Plan {
    /// View pixels across and down per pixel of the occlusion: 1 or 2.
    fn step(&self) -> u32 {
        if self.size == self.view { 1 } else { 2 }
    }

    /// How it's found. `showed`: the matrix of the frame's view, if the frame keeps the light it shows. A
    /// frame that doesn't, as it shows a channel, leaves the light it read for the next.
    pub(crate) fn found(&self, showed: Option<Mat4>) -> Found {
        let showed = showed.map(|unjittered| Showed {
            unjittered,
            size: self.view,
        });
        Found {
            lit: self.lit.is_some(),
            light: showed.or(self.lit.as_ref().and_then(|lit| lit.kept)),
        }
    }

    /// The view's ambient occlusion: per pixel, the fraction of the light from all around that
    /// reaches it.
    pub(crate) fn image(&self) -> ImageId {
        self.image
    }
}

/// Makes the frame's data for a pass that finds its images' slots by the function given.
pub(crate) type FrameOf<'a> = dyn Fn(&dyn Fn(ImageId) -> u32) -> FrameData + 'a;

/// How a frame draws the view, for its ambient occlusion.
///
/// `clip_from_view` is a perspective, with antialiasing's `offset`, which is in normalized
/// coordinates. `noise` comes from [`History::noise`].
pub(crate) struct Seen<'a> {
    pub(crate) clip_from_view: Mat4,
    pub(crate) offset: Vec2,
    pub(crate) world_from_view: Mat4,
    pub(crate) settings: AmbientOcclusion,
    /// Where the first probe of each of bounce light's cascades is, and how far apart they are: 0 for
    /// none. Occluders reach [`OCCLUSION_CELLS`] of them at most.
    pub(crate) cells: [Vec4; CASCADES],
    pub(crate) noise: u32,
    /// [`History::drawn_before`].
    pub(crate) before: [u32; 2],
    /// The frame's data, given the slots of what [`Lit`] reads, if its probes light the view.
    pub(crate) probed: Option<&'a FrameOf<'a>>,
}

impl AoPass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(Self {
            prefilter: [
                pipeline("ambient occlusion prefilter", c"prefilter_main")?,
                pipeline("ambient occlusion prefilter lit", c"prefilter_lit_main")?,
            ],
            occlusion: [
                pipeline("ambient occlusion", c"occlusion_main")?,
                pipeline("ambient occlusion lit", c"occlusion_lit_main")?,
            ],
            denoise: pipeline("ambient occlusion denoise", c"denoise_main")?,
            denoise_last: pipeline("ambient occlusion denoise last", c"denoise_last_main")?,
            upsample: pipeline("ambient occlusion upsample", c"upsample_main")?,
            light: pipeline("ambient occlusion light", c"light_main")?,
        })
    }

    /// Declares frame `frame`'s ambient occlusion in `graph`.
    ///
    /// - It computes at `size`, from [`occlusion_size`]. The view is drawn at `view`.
    /// - It reads `depths`, where the nearest is what's opaque, and `motions`, the world-space
    ///   motion pairing with `depths`, for per-pixel history reprojection in the last denoise.
    /// - It writes an image of size `view`, which shading then samples.
    /// - It's denoised [`DENOISES`] times. The last denoise accumulates into whichever of a
    ///   [`History`]'s two images (targets `first` and `first + 1`) the frame before didn't. It
    ///   accumulates against the other, if `against` gives that frame's matrix
    ///   ([`History::against`]).
    /// - At half size, a last pass upsamples what it accumulated.
    /// - With `lit`, it weighs near things by the light they showed: the third of the [`History`]'s
    ///   images, which [`plan_light`](Self::plan_light) keeps.
    #[expect(
        clippy::too_many_arguments,
        reason = "each graph input of the occlusion passes is distinct"
    )]
    pub(crate) fn plan(
        graph: &mut Graph,
        depths: [ImageId; 2],
        motions: [Option<ImageId>; 2],
        view: [u32; 2],
        size: [u32; 2],
        first: usize,
        frame: u64,
        against: Option<Mat4>,
        lit: Option<Lit<impl Iterator<Item = ImageId>>>,
    ) -> Plan {
        let distinct_depths = &depths[..if depths[0] == depths[1] { 1 } else { 2 }];
        let distinct_motions = match motions {
            [Some(a), Some(b)] if a == b => [Some(a), None],
            other => other,
        };
        let (_, bytes) = levels(size);
        let levels = graph.buffer("ambient occlusion view depths", bytes);
        let pixels = u64::from(size[0]) * u64::from(size[1]) * 4;
        let terms = [
            graph.buffer("ambient occlusion terms", pixels),
            graph.buffer("ambient occlusion terms denoised", pixels),
        ];
        let image = graph.scalar("ambient occlusion", view);
        let half = size != view;
        let images = [graph.target(first), graph.target(first + 1)];
        let (into, from) = ((frame % 2) as usize, ((frame + 1) % 2) as usize);
        let accumulated = images[into];
        let history = against.map(|matrix| (images[from], matrix));
        let (images, lit) = match lit {
            Some(Lit { images, kept }) => {
                let lit = LitPlan {
                    lights: graph.buffer("ambient occlusion view lights", bytes - pixels),
                    shown: graph.target(first + 2),
                    kept: kept.filter(|_| history.is_some()),
                };
                (Some(images), Some(lit))
            }
            None => (None, None),
        };
        let prefilter = distinct_depths.iter().fold(
            graph.compute(label!("ambient occlusion prefilter")),
            |pass, &depth| pass.sample(depth),
        );
        let prefilter = prefilter.write_buffer(levels);
        let prefilter = match &lit {
            Some(lit) => {
                let before =
                    (Some(&lit.shown).into_iter()).chain(distinct_motions.iter().flatten());
                (before.filter(|_| lit.kept.is_some()))
                    .fold(prefilter, |pass, &image| pass.sample(image))
                    .write_buffer(lit.lights)
            }
            None => prefilter,
        };
        let prefilter = prefilter.add();
        let occlusion = (images.into_iter().flatten())
            .fold(
                graph.compute(label!("ambient occlusion")),
                ComputePass::sample,
            )
            .read_buffer(levels);
        let occlusion = match &lit {
            Some(lit) => occlusion.read_buffer(lit.lights),
            None => occlusion,
        };
        let occlusion = occlusion.write_buffer(terms[0]).add();
        let denoises = std::array::from_fn(|i| {
            let pass = graph
                .compute(label!("ambient occlusion denoise"))
                .read_buffer(terms[i % 2]);
            let pass = if i + 1 == DENOISES {
                let pass = pass.read_buffer(levels);
                let pass = match history {
                    Some((history, _)) => pass.sample(history),
                    None => pass,
                };
                let pass = distinct_depths
                    .iter()
                    .chain(distinct_motions.iter().flatten())
                    .fold(pass, |pass, &image| pass.sample(image));
                let pass = if half { pass } else { pass.overwrite(image) };
                pass.overwrite(accumulated)
            } else {
                pass.write_buffer(terms[(i + 1) % 2])
            };
            pass.add()
        });
        let upsample = half.then(|| {
            let pass = distinct_depths.iter().fold(
                graph.compute(label!("ambient occlusion upsample")),
                |pass, &depth| pass.sample(depth),
            );
            pass.sample(accumulated).overwrite(image).add()
        });
        Plan {
            size,
            view,
            depths,
            motions,
            levels,
            terms,
            image,
            accumulated,
            history,
            prefilter,
            occlusion,
            denoises,
            upsample,
            lit,
        }
    }

    /// Declares in `graph` the keeping of the light that `colors`, the view's once what's opaque is drawn,
    /// show, for the next frame's occlusion. `None` where `plan` isn't under bounce light.
    pub(crate) fn plan_light(graph: &mut Graph, plan: &Plan, colors: ImageId) -> Option<LightPlan> {
        let shown = plan.lit.as_ref()?.shown;
        let pass = (graph.compute(label!("ambient occlusion light")))
            .sample(colors)
            .overwrite(shown)
            .add();
        Some(LightPlan {
            pass,
            colors,
            shown,
            size: plan.size,
            view: plan.view,
        })
    }

    /// Records `plan`'s pass as the frame's next. The view's colors are exposed by `exposure`.
    pub(crate) fn record_light(&self, frame: &mut Frame<'_>, plan: &LightPlan, exposure: f32) {
        let mut pass = frame.compute(plan.pass);
        let push = Push {
            size: plan.size,
            view: plan.view,
            step: if plan.size == plan.view { 1 } else { 2 },
            target: pass.storage(plan.shown, 0),
            occluded: pass.sampled(plan.colors),
            unexposed: exposure.max(f32::MIN_POSITIVE).recip(),
            ..Push::default()
        };
        pass.set_pipeline(&self.light);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
    }

    /// Records `plan`'s passes as the frame's next. `seen` says how the frame draws the view.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan, seen: &Seen<'_>) -> Result<()> {
        let Unprojection {
            view_mul,
            view_add,
            depth_mul,
            depth_add,
        } = Unprojection::new(seen.clip_from_view);
        // Probes that no light reaches yet light nothing.
        let lit = plan.lit.as_ref().zip(seen.probed);
        let base = Push {
            levels: 0,
            terms: 0,
            denoised: 0,
            view_mul: view_mul.to_array(),
            view_add: view_add.to_array(),
            depth_mul,
            depth_add,
            size: plan.size,
            view: plan.view,
            depths: [0; 2],
            target: 0,
            radius: seen.settings.radius,
            // What reaches a point past what's near, with its light, needs no more darkening.
            power: match lit {
                Some(_) => seen.settings.strength,
                None => FINAL_VALUE_POWER * seen.settings.strength,
            },
            noise: seen.noise,
            blur: BLUR,
            starts: levels(plan.size).0,
            step: plan.step(),
            occluded: 0,
            unexposed: 0.0,
            accumulation: 0,
        };
        let ahead = Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        let previous = plan.history.map(|(_, previous)| previous);
        let reaching = Accumulation {
            previous_clip_from_view: previous.map_or(Mat4::IDENTITY, |previous| {
                reprojection(previous, seen.world_from_view)
            }),
            previous_clip_from_world: previous.unwrap_or(Mat4::IDENTITY),
            history: 0,
            accumulated: 0,
            taken: u32::from(previous.is_some()),
            motions: [0; 2],
            previous_view: packed_size(seen.before),
            offset: (seen.offset * Vec2::from(plan.view.map(|side| side as f32 / 2.0))).to_array(),
            world_from_ahead: seen.world_from_view * ahead,
            cells: seen.cells,
            reaches: (seen.cells).map(|cell| seen.settings.radius.min(OCCLUSION_CELLS * cell.w)),
            frame: 0,
            lights: 0,
            shown: 0,
            kept: 0,
            unused_too: [0; 2],
        };
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        let mut pass = frame.compute(plan.prefilter);
        let accumulation = match lit {
            // While frames show a channel, the light is of a view before the history's.
            Some((lit, _)) => Accumulation {
                previous_clip_from_view: (lit.kept).map_or(Mat4::IDENTITY, |showed| {
                    reprojection(showed.unjittered, seen.world_from_view)
                }),
                previous_clip_from_world: (lit.kept)
                    .map_or(Mat4::IDENTITY, |showed| showed.unjittered),
                previous_view: packed_size(lit.kept.map_or(seen.before, |showed| showed.size)),
                lights: pass.address(lit.lights),
                shown: lit.kept.map_or(0, |_| pass.sampled(lit.shown)),
                kept: u32::from(lit.kept.is_some()),
                motions: plan.motions.map(|motion| {
                    let motion = motion.filter(|_| lit.kept.is_some());
                    motion.map_or(0, |motion| pass.sampled(motion))
                }),
                ..reaching
            },
            None => reaching,
        };
        let push = Push {
            levels: pass.address(plan.levels),
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            accumulation: pass.upload(bytemuck::bytes_of(&accumulation))?.address(),
            ..base
        };
        pass.set_pipeline(&self.prefilter[usize::from(lit.is_some())]);
        pass.push_constants(bytemuck::bytes_of(&push));
        // Each thread takes 2 by 2 pixels.
        let [prefilter_across, prefilter_down] = plan.size.map(|side| side.div_ceil(2 * GROUP));
        pass.dispatch([prefilter_across, prefilter_down, 1]);
        drop(pass);
        let term = |i: usize| plan.terms[i % 2];
        let mut pass = frame.compute(plan.occlusion);
        let accumulation = match lit {
            Some((lit, probed)) => {
                let data = probed(&|image| pass.sampled(image));
                Accumulation {
                    frame: pass.upload(bytemuck::bytes_of(&data))?.address(),
                    lights: pass.address(lit.lights),
                    ..reaching
                }
            }
            None => reaching,
        };
        let push = Push {
            levels: pass.address(plan.levels),
            terms: pass.address(term(0)),
            accumulation: pass.upload(bytemuck::bytes_of(&accumulation))?.address(),
            ..base
        };
        pass.set_pipeline(&self.occlusion[usize::from(lit.is_some())]);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([across, down, 1]);
        drop(pass);
        for (i, &denoise) in plan.denoises.iter().enumerate() {
            let last = i + 1 == DENOISES;
            let mut pass = frame.compute(denoise);
            let push = if last {
                let history = (plan.history).map_or(0, |(history, _)| pass.sampled(history));
                let motions =
                    (plan.motions).map(|motion| motion.map_or(0, |motion| pass.sampled(motion)));
                let accumulation = Accumulation {
                    history,
                    accumulated: pass.storage(plan.accumulated, 0),
                    motions,
                    ..reaching
                };
                Push {
                    levels: pass.address(plan.levels),
                    terms: pass.address(term(i)),
                    depths: plan.depths.map(|depth| pass.sampled(depth)),
                    target: match plan.upsample {
                        Some(_) => 0,
                        None => pass.storage(plan.image, 0),
                    },
                    accumulation: pass.upload(bytemuck::bytes_of(&accumulation))?.address(),
                    ..base
                }
            } else {
                Push {
                    terms: pass.address(term(i)),
                    denoised: pass.address(term(i + 1)),
                    blur: BLUR / 5.0,
                    ..base
                }
            };
            pass.set_pipeline(if last {
                &self.denoise_last
            } else {
                &self.denoise
            });
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch([across, down, 1]);
        }
        if let Some(upsample) = plan.upsample {
            let mut pass = frame.compute(upsample);
            let push = Push {
                depths: plan.depths.map(|depth| pass.sampled(depth)),
                target: pass.storage(plan.image, 0),
                occluded: pass.sampled(plan.accumulated),
                ..base
            };
            pass.set_pipeline(&self.upsample);
            pass.push_constants(bytemuck::bytes_of(&push));
            let [across, down] = plan.view.map(|side| side.div_ceil(GROUP));
            pass.dispatch([across, down, 1]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Quat, Vec3};

    use super::*;
    use crate::taa::jitter;
    use crate::{Projection, Viewpoint};

    #[test]
    fn the_history_moves_with_the_origin() {
        let viewpoint = Viewpoint {
            position: DVec3::new(2.0, -1.0, 5.0),
            rotation: Quat::from_rotation_y(0.3),
            projection: Projection::Perspective {
                fov: 0.8,
                near: 0.1,
            },
        };
        let unjittered = viewpoint.view_projection(1.5);
        let mut history = History::default();
        history.accumulated(7, [64, 32], unjittered);
        let by = Vec3::new(1024.0, 0.0, -2048.0);
        history.moved(by);
        let moved = history.against(8, false).expect("accumulated");
        let p = Vec3::new(0.3, 1.2, -3.0);
        let (was, is) = (unjittered.project_point3(p), moved.project_point3(p - by));
        assert!(is.abs_diff_eq(was, 1e-4), "{is}, not {was}");
    }

    /// View-space X is right, Y up, and depth the distance ahead (-Z). The perspective is moved
    /// part of a pixel by antialiasing.
    #[test]
    fn pixels_unproject_to_where_their_points_are() {
        let viewpoint = Viewpoint {
            position: DVec3::new(3.0, 1.0, -2.0),
            rotation: Quat::from_rotation_y(0.4),
            projection: Projection::Perspective {
                fov: 1.1,
                near: 0.05,
            },
        };
        let aspect = 16.0 / 9.0;
        let offset = Vec2::new(0.0013, -0.0021);
        let clip_from_view = jitter(offset) * viewpoint.projection_matrix(aspect);
        let unprojected = Unprojection::new(clip_from_view);
        for point in [
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(1.5, -0.7, -4.0),
            Vec3::new(-20.0, 9.0, -60.0),
        ] {
            let clip = clip_from_view * point.extend(1.0);
            let ndc = clip / clip.w;
            let uv = (Vec2::new(ndc.x, ndc.y) + 1.0) / 2.0;
            let depth = unprojected.depth_mul / (unprojected.depth_add + ndc.z);
            let ahead = -point.z;
            assert!(
                (depth - ahead).abs() < ahead * 1.0e-5,
                "{depth} for {ahead}"
            );
            let xy = (unprojected.view_mul * uv + unprojected.view_add) * depth;
            let found = Vec3::new(xy.x, xy.y, depth);
            let expected = Vec3::new(point.x, point.y, ahead);
            assert!(
                (found - expected).abs().max_element() < 1.0e-4 * ahead,
                "{found} {expected}"
            );
        }
        // The view's top row (V of 0) is up its space; a depth of 0 is infinitely far.
        assert!(unprojected.view_add.y > 0.0, "{}", unprojected.view_add.y);
        assert_eq!(
            unprojected.depth_mul / (unprojected.depth_add + 0.0),
            f32::INFINITY
        );
    }

    #[test]
    fn the_depths_levels_halve_the_view() {
        let sizes = [1920 * 1080, 960 * 540, 480 * 270, 240 * 135, 120 * 67];
        let starts = [
            sizes[0],
            sizes[0] + sizes[1],
            sizes[0] + sizes[1] + sizes[2],
        ];
        let starts = [starts[0], starts[1], starts[2], starts[2] + sizes[3]];
        let texels: u32 = sizes.iter().sum();
        assert_eq!(levels([1920, 1080]), (starts, u64::from(texels) * 4));
        assert_eq!(levels([3, 1]), ([3, 4, 5, 6], (3 + 1 + 1 + 1 + 1) * 4));
    }

    #[test]
    fn views_past_1080p_occlude_at_half_size_rounded_up() {
        let whole = |view, half| occlusion_size(view, view, half);
        assert_eq!(whole([1920, 1080], None), [1920, 1080]);
        assert_eq!(whole([1920, 1081], None), [960, 541]);
        assert_eq!(whole([3024, 1890], None), [1512, 945]);
        assert_eq!(whole([3024, 1890], Some(false)), [3024, 1890]);
        assert_eq!(whole([193, 1], Some(true)), [97, 1]);
        // Drawn below its size, by the size it shows at.
        let retina = |size| occlusion_size(size, [3024, 1890], None);
        assert_eq!(retina([1512, 945]), [756, 473]);
        assert_eq!(occlusion_size([960, 540], [1920, 1080], None), [960, 540]);
    }

    #[test]
    fn only_a_positive_finite_radius_and_strength_darken() {
        assert!(AmbientOcclusion::default().darkens());
        for (radius, strength) in [
            (0.0, 1.0),
            (-1.0, 1.0),
            (f32::NAN, 1.0),
            (f32::INFINITY, 1.0),
            (0.5, 0.0),
            (0.5, f32::NAN),
        ] {
            assert!(!AmbientOcclusion { radius, strength }.darkens());
        }
    }

    /// Points reproject from a projection's pixels to a view that has moved and turned since. Clip W is
    /// the distance ahead of that view. Of a view that hasn't, antialiasing's offset takes them back
    /// to the pixels that show them.
    #[test]
    fn points_reproject_to_where_the_frame_before_saw_them() {
        let view_from_world = |viewpoint: &Viewpoint| {
            Mat4::from_rotation_translation(viewpoint.rotation, viewpoint.position.as_vec3())
                .inverse()
        };
        let now = Viewpoint {
            position: DVec3::new(3.0, 1.0, -2.0),
            rotation: Quat::from_rotation_y(0.4),
            projection: Projection::Perspective {
                fov: 1.1,
                near: 0.05,
            },
        };
        let before = Viewpoint {
            position: DVec3::new(2.6, 1.2, -1.5),
            rotation: Quat::from_rotation_y(0.32) * Quat::from_rotation_x(-0.05),
            ..now
        };
        let world_from_view = Mat4::from_rotation_translation(now.rotation, now.position.as_vec3());
        let previous = before.view_projection(16.0 / 9.0);
        let offset = Vec2::new(-0.0008, 0.0011);
        let still = now.view_projection(16.0 / 9.0);
        let reprojected = reprojection(previous, world_from_view);
        for world in [
            Vec3::new(3.0, 1.0, -6.0),
            Vec3::new(0.5, -0.3, -9.0),
            Vec3::new(-14.0, 6.0, -60.0),
        ] {
            // X right, Y up and Z ahead, like the occlusion's view space.
            let seen = view_from_world(&now).transform_point3(world);
            let point = Vec3::new(seen.x, seen.y, -seen.z);
            let clip = reprojected * point.extend(1.0);
            let expected = previous * world.extend(1.0);
            assert!(
                (clip - expected).abs().max_element() < 1.0e-3 * expected.w,
                "{clip} {expected}"
            );
            let ahead = -view_from_world(&before).transform_point3(world).z;
            assert!(
                (clip.w - ahead).abs() < 1.0e-4 * ahead,
                "{} {ahead}",
                clip.w
            );
            let shown = (jitter(offset) * still).project_point3(world);
            let held = (reprojection(still, world_from_view) * point.extend(1.0)).project();
            assert!(
                (held.truncate() + offset).abs_diff_eq(shown.truncate(), 1.0e-4),
                "{held} {shown}"
            );
        }
    }

    /// A view that stops again cycles through the 8 frames of noise it stopped among.
    #[test]
    fn a_still_view_cycles_through_8_frames_noise_and_a_moving_one_through_64() {
        let mut history = History::default();
        let size = [64, 32];
        let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        let mut taken = Vec::new();
        let mut take = |history: &mut History, frame: u64, seen: Mat4| {
            taken.push(history.noise(seen));
            history.accumulated(frame, size, seen);
        };
        for frame in 1..=24 {
            take(&mut history, frame, at(0.0));
        }
        for frame in 25..=88 {
            take(&mut history, frame, at(frame as f32));
        }
        for frame in 89..=112 {
            take(&mut history, frame, at(88.0));
        }
        let still = &taken[..24];
        assert!((0..16).all(|i| still[i] == still[i + 8]), "{still:?}");
        let mut cycle = still[..8].to_vec();
        cycle.sort_unstable();
        cycle.dedup();
        assert_eq!(cycle.len(), 8, "{still:?}");
        let mut moving = taken[24..88].to_vec();
        moving.sort_unstable();
        assert_eq!(
            moving,
            (0..64).collect::<Vec<u32>>(),
            "{:?}",
            &taken[24..88]
        );
        let stopped = &taken[88..];
        assert!((0..16).all(|i| stopped[i] == stopped[i + 8]), "{stopped:?}");
        assert!(taken.iter().all(|&noise| noise < 64));
    }

    /// A history isn't taken after a skipped frame or a cut. It says the size it was drawn at.
    #[test]
    fn a_history_is_taken_only_from_the_frame_before() {
        let mut history = History::default();
        let drawn = Mat4::from_translation(Vec3::X);
        assert_eq!(history.against(1, false), None);
        assert_eq!(history.drawn_before([80, 40]), [80, 40]);
        history.accumulated(7, [64, 32], drawn);
        assert_eq!(history.against(8, false), Some(drawn));
        assert_eq!(history.drawn_before([80, 40]), [64, 32]);
        assert_eq!(history.against(9, false), None);
        assert_eq!(history.against(8, true), None);
    }
}
