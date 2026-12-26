//! Screen-space reflections: what the view shows, seen in the mirror of each opaque point.
//!
//! `shaders/reflections.slang` traces them through the view's depth in compute passes, after the
//! opaque depth and before shading. Where a ray found something, shading takes a reflection in
//! place of the sky's specular light. Under temporal antialiasing, rays spread over each surface's
//! GGX lobe, and `shaders/resolve.slang` averages them over neighbors and frames. Else each mirrors,
//! and the reflection is blurred by roughness over the surrounding surfaces that face the same way. Rays trace against the view's colors as the frame before
//! showed them. A pass of their own keeps those colors each frame, once the view is drawn and
//! resolved.
//!
//! Each ray leaves by its point's shading normal, where an earlier pass found it. That normal comes
//! from the visibility buffer ([`MeshPass::find_normals`]), or is drawn by the model shaders
//! beside their depth ([`Way::Normals`]). Elsewhere the ray mirrors the depth's normal.
//!
//! A ray hits where it passes between what the depth shows and the depth of the back faces behind
//! it ([`Way::BackFaces`]). So it finds closed meshes' hidden sides, in their fronts' colors, and
//! goes on past what it passes behind. Where no back face bounds what shows, like for open or
//! double-sided meshes, the surface is taken to be [`Reflections::thickness`] thick.
//!
//! [`MeshPass::find_normals`]: crate::mesh::MeshPass::find_normals
//! [`Way::Normals`]: crate::mesh::Way::Normals
//! [`Way::BackFaces`]: crate::mesh::Way::BackFaces

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::{NoUninit, Zeroable};
use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
use gg_core::{Result, label};
use gg_gpu::{
    BufferId, ComputePass, ComputePipeline, Device, Frame, Graph, ImageId, PassId, StorageFormat,
    StorageImage, Target, mip_sizes,
};

use crate::RenderLight;
use crate::ao::Unprojection;
use crate::atmosphere::AerialData;
use crate::bounce_light;
use crate::fog::{Fog, FogData};
use crate::mesh::FrameData;
use crate::shadow::{CASCADES, MAPS};
use crate::trace::{TraceData, TracePush, spirv};
use crate::traced::TracedScene;

mod glass;
pub(crate) use glass::GlassRays;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/reflections.spv"));
/// `trace_main` with LIGHTS_AIR.
static IN_AIR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/reflections_in_air.spv"));
static RESOLVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/resolve.spv"));

/// Pixels across and down per workgroup: `GROUP` in `shaders/reflections.slang`.
const GROUP: u32 = 8;

/// The depth pyramid's most levels: `MOST_LEVELS` in `shaders/reflections.slang`.
///
/// That is enough to halve a view 2,048 pixels on its longer side to a texel.
const MOST_LEVELS: usize = 12;

/// The reflections' levels, each half the last: `REFLECTED_LEVELS` in `shaders/shading.slang`.
///
/// The last level's texels are 64 pixels a side. They blur a point by about 45 pixels (a standard
/// deviation), as wide as shading blurs a reflection. A wider lobe takes the sky's light, by
/// [`Reflections::max_roughness`].
const LEVELS: u32 = 7;

/// The reflections' images' size at a view of `size`: its sides rounded up to the last level's
/// texel.
///
/// So each level halves the one before exactly, and its texels cover whole squares of pixels, as
/// shading samples them. A side whose halving drops a texel would shift the levels after it.
fn padded(size: [u32; 2]) -> [u32; 2] {
    size.map(|side| side.next_multiple_of(1 << (LEVELS - 1)))
}

/// How the view reflects what it shows, as
/// [`RenderData::reflections`](crate::RenderData::reflections) gives it.
///
/// Each opaque point's ray is traced through the view's depth. Where it finds something, it
/// replaces the sky's specular light, blurred by the point's roughness. Where it finds nothing, it
/// leaves the sky's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reflections {
    /// How far a ray reaches through the view, in world units, fading over its last quarter. Rays
    /// traced through the scene (`ray_traced`) reach any distance, and none fades.
    ///
    /// 100 by default. If it isn't positive and finite, nothing reflects, and none of it runs.
    pub distance: f32,
    /// How far behind the depth a ray may pass and still hit, in world units, where no back face
    /// bounds it.
    ///
    /// It is how thick open and double-sided meshes are taken to be, fading with distance.
    /// One-sided meshes are taken to be as thick as their back faces show. 0.25 by default. If it
    /// isn't positive and finite, nothing reflects, and none of it runs.
    pub thickness: f32,
    /// The roughness past which a surface takes only the sky's specular light, fading over the
    /// last quarter, or the last tenth under TAA.
    ///
    /// 0.6 by default. Past that, a reflection would blur wider than shading blurs it. Model
    /// materials past it trace no rays, so a lower one costs less. If it isn't positive and finite,
    /// nothing reflects, and none of it runs.
    pub max_roughness: f32,
    /// Whether screen-space reflection misses fall back to ray-traced reflections.
    ///
    /// False by default (screen-space reflections alone). On a renderer that traces nothing
    /// ([`Tracing::Off`](crate::Tracing::Off)), reflections fall back to screen-space tracing.
    /// With it, the view's nearest smooth glass traces what it reflects off the view too: a ray a
    /// pixel of glass, or under TAA one for every other pixel.
    pub ray_traced: bool,
}

impl Default for Reflections {
    fn default() -> Self {
        Self {
            distance: 100.0,
            thickness: 0.25,
            max_roughness: 0.6,
            ray_traced: false,
        }
    }
}

impl Reflections {
    /// Whether distance, thickness and the most roughness are all positive and finite.
    pub(crate) fn reflects(&self) -> bool {
        let positive = |value: f32| value.is_finite() && value > 0.0;
        positive(self.distance) && positive(self.thickness) && positive(self.max_roughness)
    }
}

/// The reflections' part of the frame's data: `Reflected` in `shaders/mesh.slang`, field for field.
/// All 0 for none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct ReflectionData {
    colors: u32,
    surfaces: u32,
    max_roughness: f32,
}

const _: () = {
    assert!(size_of::<ReflectionData>() == 12);
    assert!(offset_of!(ReflectionData, colors) == 0);
    assert!(offset_of!(ReflectionData, surfaces) == 4);
    assert!(offset_of!(ReflectionData, max_roughness) == 8);
};

/// The reflections' plane-distance pyramid part of the frame's data: `ReflectionPlanes` in
/// `shaders/mesh.slang`, field for field. All 0 for none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct ReflectionPlanesData {
    pub(crate) view_mul: Vec2,
    pub(crate) view_add: Vec2,
    pub(crate) planes: u32,
    pub(crate) _pad: u32,
}

const _: () = {
    assert!(size_of::<ReflectionPlanesData>() == 24);
    assert!(offset_of!(ReflectionPlanesData, view_mul) == 0);
    assert!(offset_of!(ReflectionPlanesData, view_add) == 8);
    assert!(offset_of!(ReflectionPlanesData, planes) == 16);
    assert!(offset_of!(ReflectionPlanesData, _pad) == 20);
};

impl ReflectionData {
    /// What the passes that find normals for the trace read: the roughness past which they mark a
    /// surface as showing no reflection.
    ///
    /// That's `settings`'. They mark none if the view shows the rays themselves (`rays_shown`),
    /// which it does at any roughness. And whether the trace's rays will spread over their `lobes`.
    pub(crate) fn marking(settings: &Reflections, rays_shown: bool, lobes: bool) -> Self {
        Self {
            max_roughness: if rays_shown {
                f32::MAX
            } else {
                settings.max_roughness
            },
            surfaces: u32::from(lobes),
            ..Self::default()
        }
    }
}

/// `RtReflectionData` in `shaders/trace.slang`, field for field (128 bytes).
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct RtReflectionData {
    world_from_ahead: Mat4,
    view_mul: [f32; 2],
    view_add: [f32; 2],
    depth_mul: f32,
    depth_add: f32,
    _pad0: f32,
    lobes: u32,
    size: [u32; 2],
    depths: [u32; 2],
    reflected: u32,
    surfaces: u32,
    _pad1: [u32; 2],
}

const _: () = {
    assert!(size_of::<RtReflectionData>() == 128);
    assert!(offset_of!(RtReflectionData, world_from_ahead) == 0);
    assert!(offset_of!(RtReflectionData, view_mul) == 64);
    assert!(offset_of!(RtReflectionData, view_add) == 72);
    assert!(offset_of!(RtReflectionData, depth_mul) == 80);
    assert!(offset_of!(RtReflectionData, depth_add) == 84);
    assert!(offset_of!(RtReflectionData, lobes) == 92);
    assert!(offset_of!(RtReflectionData, size) == 96);
    assert!(offset_of!(RtReflectionData, depths) == 104);
    assert!(offset_of!(RtReflectionData, reflected) == 112);
    assert!(offset_of!(RtReflectionData, surfaces) == 116);
    assert!(offset_of!(RtReflectionData, _pad1) == 120);
};

/// `Trace` in `shaders/reflections.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit, Zeroable)]
struct Trace {
    previous_clip_from_view: Mat4,
    view_from_world: Mat4,
    view_mul: [f32; 2],
    view_add: [f32; 2],
    depth_mul: f32,
    depth_add: f32,
    size: [u32; 2],
    colors: u32,
    target: u32,
    surfaces: u32,
    levels: u32,
    distance: f32,
    thickness: f32,
    starts: [u32; MOST_LEVELS],
    scale: f32,
    normals: [u32; 2],
    rays: u32,
    planes: u32,
    motions: [u32; 2],
    rt_flags: u32,
    rt_max_roughness: f32,
    noise: u32,
    averaged_clip_from_view: Mat4,
    averaged_surfaces: u32,
    averaged_kept: u32,
    offset: [f32; 2],
    paced: u32,
    unused: u32,
    kept_size: [u32; 2],
    kept_room: [u32; 2],
    unused_too: [u32; 2],
}

const _: () = {
    assert!(size_of::<Trace>() == 384);
    assert!(offset_of!(Trace, previous_clip_from_view) == 0);
    assert!(offset_of!(Trace, view_from_world) == 64);
    assert!(offset_of!(Trace, view_mul) == 128);
    assert!(offset_of!(Trace, size) == 152);
    assert!(offset_of!(Trace, starts) == 184);
    assert!(offset_of!(Trace, scale) == 232);
    assert!(offset_of!(Trace, normals) == 236);
    assert!(offset_of!(Trace, rays) == 244);
    assert!(offset_of!(Trace, planes) == 248);
    assert!(offset_of!(Trace, motions) == 252);
    assert!(offset_of!(Trace, rt_flags) == 260);
    assert!(offset_of!(Trace, rt_max_roughness) == 264);
    assert!(offset_of!(Trace, noise) == 268);
    assert!(offset_of!(Trace, averaged_clip_from_view) == 272);
    assert!(offset_of!(Trace, averaged_surfaces) == 336);
    assert!(offset_of!(Trace, offset) == 344);
    assert!(offset_of!(Trace, paced) == 352);
    assert!(offset_of!(Trace, kept_size) == 360);
    assert!(offset_of!(Trace, kept_room) == 368);
};

/// `MediumTrace` in `shaders/reflections.slang`, field for field (528 bytes).
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct MediumTrace {
    world_from_ahead: Mat4,
    prev_fog: FogData,
    curr_fog: FogData,
    curr_aerial: AerialData,
    prev_aerial_luminance: f32,
    prev_exposure: f32,
    prev_camera: Vec3,
    curr_exposure: f32,
    curr_camera: Vec3,
    irradiance: u32,
    prev_specular_levels: u32,
    curr_specular_levels: u32,
    prev_sky_turn: [f32; 2],
    curr_sky_turn: [f32; 2],
    _pad: [u32; 2],
}

const _: () = {
    assert!(size_of::<MediumTrace>() == 528);
    assert!(offset_of!(MediumTrace, world_from_ahead) == 0);
    assert!(offset_of!(MediumTrace, prev_fog) == 64);
    assert!(offset_of!(MediumTrace, curr_fog) == 224);
    assert!(offset_of!(MediumTrace, curr_aerial) == 384);
    assert!(offset_of!(MediumTrace, prev_aerial_luminance) == 456);
    assert!(offset_of!(MediumTrace, prev_exposure) == 460);
    assert!(offset_of!(MediumTrace, prev_camera) == 464);
    assert!(offset_of!(MediumTrace, curr_exposure) == 476);
    assert!(offset_of!(MediumTrace, curr_camera) == 480);
    assert!(offset_of!(MediumTrace, irradiance) == 492);
    assert!(offset_of!(MediumTrace, prev_specular_levels) == 496);
    assert!(offset_of!(MediumTrace, curr_specular_levels) == 500);
    assert!(offset_of!(MediumTrace, prev_sky_turn) == 504);
    assert!(offset_of!(MediumTrace, curr_sky_turn) == 512);
    assert!(offset_of!(MediumTrace, _pad) == 520);
};

/// `ReflectionPush` in `shaders/reflections.slang`, field for field, for every pass.
#[repr(C)]
#[derive(Clone, Copy, Default, NoUninit)]
struct Push {
    pyramid: u64,
    trace: u64,
    depths: [u32; 2],
    size: [u32; 2],
    source_size: [u32; 2],
    source: u32,
    target: u32,
    surfaces: [u32; 2],
    back: u32,
    depth_mul: f32,
    depth_add: f32,
    thickness: f32,
    planes: [u32; 2],
    missed_pixels: u64,
    dispatch_args: u64,
    medium: u64,
    found: u64,
    due: u64,
    frame: u64,
}

const _: () = {
    assert!(size_of::<Push>() == 128);
    assert!(offset_of!(Push, pyramid) == 0);
    assert!(offset_of!(Push, trace) == 8);
    assert!(offset_of!(Push, depths) == 16);
    assert!(offset_of!(Push, size) == 24);
    assert!(offset_of!(Push, source_size) == 32);
    assert!(offset_of!(Push, surfaces) == 48);
    assert!(offset_of!(Push, thickness) == 68);
    assert!(offset_of!(Push, planes) == 72);
    assert!(offset_of!(Push, missed_pixels) == 80);
    assert!(offset_of!(Push, dispatch_args) == 88);
    assert!(offset_of!(Push, medium) == 96);
    assert!(offset_of!(Push, found) == 104);
    assert!(offset_of!(Push, due) == 112);
    assert!(offset_of!(Push, frame) == 120);
};

/// `Resolve` in `shaders/resolve.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Resolve {
    clip_from_here: Mat4,
    previous_clip_from_here: Mat4,
    ways: [Vec4; 3],
    previous_ways: [Vec4; 3],
    previous_eye: Vec3,
    scale: f32,
    depth_mul: f32,
    depth_add: f32,
    size: [u32; 2],
    light: u32,
    surfaces: u32,
    previous_surfaces: u32,
    previous_light: u32,
    previous_kept: u32,
    target: u32,
    kept: u32,
    noise: u32,
    motions: [u32; 2],
    depths: [u32; 2],
    per_unit: f32,
    unused: u32,
    previous_size: [u32; 2],
}

const _: () = {
    assert!(offset_of!(Resolve, ways) == 128);
    assert!(offset_of!(Resolve, previous_ways) == 176);
    assert!(offset_of!(Resolve, previous_eye) == 224);
    assert!(offset_of!(Resolve, depth_mul) == 240);
    assert!(offset_of!(Resolve, light) == 256);
    assert!(offset_of!(Resolve, noise) == 284);
    assert!(offset_of!(Resolve, motions) == 288);
    assert!(offset_of!(Resolve, per_unit) == 304);
    assert!(offset_of!(Resolve, previous_size) == 312);
    assert!(size_of::<Resolve>() == 320);
};

/// `ResolvePush` in `shaders/resolve.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct ResolvePush {
    resolve: u64,
    pyramid: u64,
    found: u64,
}

/// The ways from the eye through the view's texture coordinates `uv`, a unit ahead, in the world:
/// `across * uv.x + down * uv.y + corner`, in that order.
///
/// `clip_from_world` is a perspective's from `eye`.
fn ways(clip_from_world: Mat4, eye: Vec3) -> [Vec3; 3] {
    let inverse = clip_from_world.inverse();
    // Clip space's W is how far ahead, so what's at (x, y, any, 1) there is a unit ahead, and its
    // depth only adds a share of the eye.
    let (across, down) = (inverse.x_axis, inverse.y_axis);
    let way = |column: Vec4| column.truncate() - column.w * eye;
    let corner = inverse.w_axis - across - down;
    [2.0 * way(across), 2.0 * way(down), way(corner)]
}

/// The size of depth pyramid level `level`: the view's halved that many times, rounded up.
fn level_size(size: [u32; 2], level: usize) -> [u32; 2] {
    size.map(|side| side.div_ceil(1 << level))
}

/// The depth pyramid at `size`: returns its levels' count, where each starts in texels, and their
/// total bytes.
///
/// Each level halves the one before, rounded up, until one is a texel or there are
/// [`MOST_LEVELS`]. A texel is two floats.
fn pyramid(size: [u32; 2]) -> (usize, [u32; MOST_LEVELS], u64) {
    let mut starts = [0; MOST_LEVELS];
    let mut start = 0;
    let mut count = 0;
    for (level, at) in starts.iter_mut().enumerate() {
        let [width, height] = level_size(size, level);
        // Within a texture's largest size squared, plus a third. A u32 holds that.
        *at = start as u32;
        start += u64::from(width) * u64::from(height);
        count = level + 1;
        if width == 1 && height == 1 {
            break;
        }
    }
    (count, starts, start * 8)
}

/// Images of an [`Images`] whose rays mirror, in order: the kept colors, then the reflections,
/// their surfaces and their planes, in levels.
const MIRRORED: usize = 4;

/// Images of an [`Images`] whose rays spread over their lobes, in order: the kept colors; each ray's
/// light; then pairs that frames take by turns, each reading what the last wrote: the surfaces,
/// what `resolve_main` averaged, and what it keeps of it; and last, of one texel, the pace rays are
/// dealt at.
const LOBED: usize = 9;

/// About how many rays a frame's reflections trace through the scene at most, through ray queries, and
/// through walked hierarchies or a Mac's hardware. The showcase's views trace up to 0.6 million at
/// 2268x1418, and 0.3 of nothing but its wet street or glossy hall's floor. One of a smoother floor
/// alone would trace a ray a pixel. By an M5 Max's hardware a million take 5 to 6 ms off a floor, and
/// 13 in Bistro.
const QUERIED_RAYS: u32 = 6_000_000;
const WALKED_RAYS: u32 = 1_500_000;

/// The rays a frame's reflections may trace through the scene, unless
/// [`Settings::reflection_rays`](crate::Settings::reflection_rays) says.
pub(crate) fn ray_budget(queried: bool) -> u32 {
    if queried { QUERIED_RAYS } else { WALKED_RAYS }
}

/// The reflections' images, kept from frame to frame.
///
/// - The view's colors, as the last reflecting frame kept them, and how far ahead what they show
///   was, in alpha.
/// - The view's reflections, their surfaces and their plane-distance pyramid, in levels,
///   [`padded`].
///
/// Under temporal antialiasing, rays spread over their lobes, and [`LOBED`] images take the place of
/// the levels.
///
/// They are remade when the most pixels the view may be drawn at changes or its antialiasing does, and
/// dropped by a frame without reflections. Either forgets how the last frame drew the kept colors. A
/// view drawn smaller takes their first rows and columns, so what they hold outlives a change of its
/// size. They are apart from [`ReflectionPass`] because a frame takes them as targets while recording.
#[derive(Default)]
pub(crate) struct Images {
    active: Option<Vec<StorageImage>>,
    staged: Option<Vec<StorageImage>>,
    last: Option<Kept>,
    resolved: Option<Resolved>,
    /// Frames that averaged their rays, which turns their noise.
    resolves: u64,
    /// Whether the last frame that averaged its rays wrote the pace that they're dealt at.
    paced: bool,
    /// About how many rays a frame may trace through the scene, by that pace.
    budget: u32,
}

/// The last frame that averaged its rays over its lobes: the next averages on from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Resolved {
    frame: u64,
    /// The size the view was drawn at.
    size: [u32; 2],
    /// World to clip, without antialiasing's offset.
    unjittered: Mat4,
    /// [`ways`] as the frame drew, with the offset.
    ways: [Vec3; 3],
    eye: Vec3,
    exposure: f32,
}

/// How a frame spreads its rays over their lobes and averages them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lobes {
    /// The frame's number, whose parity picks the images it writes.
    frame: u64,
    /// `Trace::noise` in `shaders/reflections.slang`.
    noise: u32,
    /// What it averages on from.
    last: Option<Resolved>,
    /// Whether the frame before left the pace that rays are dealt at.
    paced: bool,
    /// About how many rays it may trace through the scene.
    budget: u32,
}

/// Medium state of a frame that kept the view's colors, passed to [`Images::kept`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct KeptMedium {
    pub(crate) camera: Vec3,
    pub(crate) fog: Option<Fog>,
    pub(crate) fog_sky: Option<f32>,
    pub(crate) fog_sun: Option<RenderLight>,
    pub(crate) fog_volumed: bool,
    pub(crate) aerial_luminance: f32,
    pub(crate) irradiance: bool,
    pub(crate) sky_rotation: f32,
}

/// The last frame that kept the view's colors.
///
/// It holds the frame's number, the view's size, that of the image with its colors, its world-to-clip
/// matrix without antialiasing's offset (as resolved), its exposure scale, and the medium state needed
/// to invert frame `N-1`'s fog and aerial haze before re-applying frame `N`'s along each reflection ray.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Kept {
    frame: u64,
    size: [u32; 2],
    room: [u32; 2],
    pub(crate) clip_from_world: Mat4,
    pub(crate) camera: Vec3,
    pub(crate) exposure: f32,
    pub(crate) fog: Option<Fog>,
    pub(crate) fog_sky: Option<f32>,
    pub(crate) fog_sun: Option<RenderLight>,
    pub(crate) fog_volumed: bool,
    pub(crate) aerial_luminance: f32,
    pub(crate) irradiance: bool,
    pub(crate) sky_rotation: f32,
}

impl Images {
    /// Moves what it keeps into the space of a frame whose origin is `by` further along.
    ///
    /// What was at `p` is at `p - by`, as [`RenderData::origin`](crate::RenderData::origin) says.
    pub(crate) fn moved(&mut self, by: Vec3) {
        if let Some(last) = &mut self.last {
            let along = Mat4::from_translation(by);
            last.clip_from_world *= along;
            last.camera -= by;
            if let Some(fog) = &mut last.fog {
                fog.height -= by.y;
            }
        }
        if let Some(resolved) = &mut self.resolved {
            resolved.unjittered *= Mat4::from_translation(by);
            resolved.eye -= by;
        }
    }

    /// Stages new images at `size`, the most the view is drawn at, if none exist, their size differs or
    /// their rays spread otherwise than `lobes` says, keeping `active` and `last` intact until
    /// `Frames::begin` succeeds. Those spread over their lobes trace about `budget` rays a frame through
    /// the scene.
    pub(crate) fn prepare(
        &mut self,
        device: &Arc<Device>,
        size: [u32; 2],
        lobes: bool,
        budget: u32,
    ) -> Result<()> {
        // The shader takes 0 for no budget.
        self.budget = budget.max(1);
        self.staged = None;
        let count = if lobes { LOBED } else { MIRRORED };
        if (self.active.as_ref())
            .is_some_and(|images| images[0].size() == size && images.len() == count)
        {
            return Ok(());
        }
        let kept = StorageImage::new(device, size, 1, false, "reflections kept")?;
        if lobes {
            let named = |name| StorageImage::new(device, size, 1, false, name);
            self.staged = Some(vec![
                kept,
                named("reflections rays' light")?,
                named("reflections surfaces, even frames")?,
                named("reflections surfaces, odd frames")?,
                named("reflections, even frames")?,
                named("reflections, odd frames")?,
                named("reflections history, even frames")?,
                named("reflections history, odd frames")?,
                StorageImage::new(device, [1, 1], 1, false, "reflections pace")?,
            ]);
            return Ok(());
        }
        let in_levels = |name| StorageImage::new(device, padded(size), LEVELS, false, name);
        let reflected = in_levels("reflections")?;
        let surfaces = in_levels("reflections surfaces")?;
        let planes = StorageImage::with_format(
            device,
            padded(size),
            LEVELS,
            StorageFormat::Rg32f,
            "reflection planes",
        )?;
        self.staged = Some(vec![kept, reflected, surfaces, planes]);
        Ok(())
    }

    /// Promotes staged images into `active` after `Frames::begin` succeeds.
    pub(crate) fn commit(&mut self) {
        if let Some(staged) = self.staged.take() {
            self.active = Some(staged);
            self.last = None;
            self.resolved = None;
            self.paced = false;
        }
    }

    /// Drops staged images without disturbing `active` or `last`.
    pub(crate) fn rollback(&mut self) {
        self.staged = None;
    }

    /// Drops its images and the kept colors, like a frame without reflections does.
    ///
    /// Images made again hold no colors until a frame keeps some.
    pub(crate) fn forget(&mut self) {
        // They retire once the GPU is done with them.
        self.active = None;
        self.staged = None;
        self.last = None;
        self.resolved = None;
        self.paced = false;
    }

    /// Forgets the kept colors, keeping the images allocated.
    ///
    /// A cut calls this so the view never reprojects into colors from before the cut, even if the
    /// cut frame doesn't render.
    pub(crate) fn cut(&mut self) {
        self.last = None;
        self.resolved = None;
    }

    /// Has the next frame's rays average on from none, as when the light of this one's was wrong.
    pub(crate) fn forget_average(&mut self) {
        self.resolved = None;
    }

    /// Whether its images are for rays spread over their lobes, if it has any.
    pub(crate) fn spreads(&self) -> Option<bool> {
        self.active.as_ref().map(|images| images.len() == LOBED)
    }

    /// How frame `frame` spreads its rays, if its images are for that.
    pub(crate) fn lobes(&self, frame: u64) -> Option<Lobes> {
        let images = self.staged.as_ref().or(self.active.as_ref())?;
        (images.len() == LOBED).then(|| Lobes {
            frame,
            noise: 1 + (self.resolves % 64) as u32,
            last: (self.resolved).filter(|last| self.staged.is_none() && last.frame + 1 == frame),
            paced: self.paced && self.staged.is_none(),
            budget: self.budget,
        })
    }

    /// Notes that submitted frame `frame` averaged its rays, for the next to average on from.
    ///
    /// It was drawn at `size` from `eye` at `exposure` by `clip_from_world` (with antialiasing's offset)
    /// and `unjittered` (without). `paced`: whether rays went through the scene too, so it wrote the pace.
    /// A pace that nothing goes on counting for would slow the view's own rays for good.
    #[expect(
        clippy::too_many_arguments,
        reason = "how the frame was drawn, each apart"
    )]
    pub(crate) fn resolved(
        &mut self,
        frame: u64,
        size: [u32; 2],
        clip_from_world: Mat4,
        unjittered: Mat4,
        eye: Vec3,
        exposure: f32,
        paced: bool,
    ) {
        self.resolves += 1;
        self.paced = paced;
        self.resolved = Some(Resolved {
            frame,
            size,
            unjittered,
            ways: ways(clip_from_world, eye),
            eye,
            exposure,
        });
    }

    /// How many targets [`targets`](Self::targets) gives.
    pub(crate) fn target_count(&self) -> usize {
        self.staged
            .as_ref()
            .or(self.active.as_ref())
            .map_or(0, Vec::len)
    }

    /// What frame `frame` traces against, if the frame before kept colors, the view isn't `cut`, and
    /// no fresh replacement images are staged.
    pub(crate) fn traced_against(&self, frame: u64, cut: bool) -> Option<Kept> {
        (self.last).filter(|last| !cut && self.staged.is_none() && last.frame + 1 == frame)
    }

    /// Notes that submitted frame `frame` kept the view's colors at `size`, for the next frame's
    /// reflections.
    ///
    /// The colors were drawn by `clip_from_world` (without antialiasing's offset) at `exposure`
    /// under `medium`.
    pub(crate) fn kept(
        &mut self,
        frame: u64,
        size: [u32; 2],
        clip_from_world: Mat4,
        exposure: f32,
        medium: KeptMedium,
    ) {
        self.last = Some(Kept {
            frame,
            size,
            room: (self.active.as_ref()).map_or(size, |images| images[0].size()),
            clip_from_world,
            camera: medium.camera,
            exposure,
            fog: medium.fog,
            fog_sky: medium.fog_sky,
            fog_sun: medium.fog_sun,
            fog_volumed: medium.fog_volumed,
            aerial_luminance: medium.aerial_luminance,
            irradiance: medium.irradiance,
            sky_rotation: medium.sky_rotation,
        });
    }

    /// Notes that submitted frame `frame` reflected the kept colors but kept none.
    ///
    /// A frame that shows something in place of the view's light keeps none. The next frame then
    /// takes the same colors, which nothing has overwritten. Because the volumetric fog sums may
    /// no longer match those earlier colors, un-fogging falls back to analytic height fog.
    pub(crate) fn carry(&mut self, frame: u64) {
        if let Some(last) = &mut self.last {
            last.frame = frame;
            last.fog_volumed = false;
        }
    }

    /// Its images as targets, at the indices [`ReflectionPass::plan`] and
    /// [`ReflectionPass::plan_keep`] give them.
    ///
    /// # Panics
    ///
    /// - [`prepare`](Self::prepare) hasn't made them.
    pub(crate) fn targets(&mut self) -> impl Iterator<Item = Target<'_>> {
        let images = self
            .staged
            .as_mut()
            .or(self.active.as_mut())
            .expect("a frame binds the reflections once prepared");
        images.iter_mut().map(Target::Storage)
    }
}

/// Traces the view's reflections and keeps its colors.
///
/// Its pipelines are the depth pyramid (first level and the rest), deal, trace, indirect dispatch
/// preparation, optional ray-traced fallback (built lazily on first active frame), blur, and keep.
pub(crate) struct ReflectionPass {
    depth: ComputePipeline,
    reduce: ComputePipeline,
    deal: ComputePipeline,
    trace: ComputePipeline,
    prepare_dispatch: ComputePipeline,
    rt: Option<RtPipelines>,
    blur: ComputePipeline,
    keep: ComputePipeline,
    resolve: ComputePipeline,
}

pub(crate) struct RtPipelines {
    shade: ComputePipeline,
    /// Lists the pixels of the nearest glass that trace ([`GlassRays`]).
    glass: ComputePipeline,
}

/// Optional medium textures sampled by `trace_main` for SSR un-fogging/un-hazing and re-fogging.
#[derive(Clone, Copy, Default)]
pub(crate) struct MediumPlanInputs {
    pub(crate) prev_fog: Option<(ImageId, ImageId)>,
    pub(crate) sky_irradiance: Option<ImageId>,
    pub(crate) aerial: Option<ImageId>,
    /// What lights the air that rays cross, where the fog has a volume and no rays are traced.
    pub(crate) air: Option<RtPlanInputs>,
}

/// Graph resources read by `rt_reflections_main` when ray-traced reflection fallback is planned.
#[derive(Clone, Copy)]
pub(crate) struct RtPlanInputs {
    pub(crate) skin: Option<BufferId>,
    pub(crate) clusters: Option<BufferId>,
    pub(crate) shadows: [Option<ImageId>; MAPS],
    pub(crate) lamps: [Option<ImageId>; 2],
    pub(crate) passing: Option<[ImageId; CASCADES]>,
    pub(crate) bounce: Option<[ImageId; bounce_light::TARGETS]>,
    pub(crate) sky: Option<[ImageId; 4]>,
    pub(crate) aerial: Option<ImageId>,
}

impl RtPlanInputs {
    /// Has `pass` read what rays read of the scene and its light, but for the view's depths.
    pub(crate) fn read<'g>(&self, mut pass: ComputePass<'g>) -> ComputePass<'g> {
        for buffer in [self.skin, self.clusters].into_iter().flatten() {
            pass = pass.read_buffer(buffer);
        }
        (self.shadows.into_iter().flatten())
            .chain(self.lamps.into_iter().flatten())
            .chain(self.passing.into_iter().flatten())
            .chain(self.bounce.into_iter().flatten())
            .chain(self.sky.into_iter().flatten())
            .chain(self.aerial)
            .fold(pass, ComputePass::sample)
    }
}

/// Callback building [`FrameData`] for ray-traced reflection shading from a bindless lookup.
pub(crate) type RtFrameDataFn<'a> = dyn Fn(&dyn Fn(ImageId) -> u32) -> FrameData + 'a;

/// Runtime inputs for recording the screen's reflections in fog that has a volume.
pub(crate) struct AirRecordInputs<'a> {
    /// `ReflectionPass::make_in_air`'s.
    pub(crate) trace: &'a ComputePipeline,
    pub(crate) frame_data: &'a RtFrameDataFn<'a>,
}

/// Runtime inputs for recording the ray-traced reflection fallback pass.
pub(crate) struct RtRecordInputs<'a> {
    pub(crate) traced: &'a TracedScene,
    pub(crate) coat: u64,
    pub(crate) frame_data: &'a RtFrameDataFn<'a>,
}

/// The passes that deal out a frame's rays over their lobes, inside [`Plan`].
struct Deal {
    pass: PassId,
    /// Sizes the trace's dispatch.
    dispatch: PassId,
    /// The rays due, as `Push::due` in `shaders/reflections.slang` says.
    due: BufferId,
    /// The image of the pace they're dealt at.
    pace: ImageId,
}

/// Ray-traced reflection fallback buffers and passes inside [`Plan`].
struct RtPlan {
    missed_pixels: BufferId,
    dispatch_args: BufferId,
    prepare_dispatch: PassId,
    rt_pass: PassId,
}

/// A frame's reflections in its graph.
pub(crate) struct Plan {
    size: [u32; 2],
    depths: [ImageId; 2],
    back: ImageId,
    normals: [Option<ImageId>; 2],
    motions: [Option<ImageId>; 2],
    prev_fog: Option<(ImageId, ImageId)>,
    sky_irradiance: Option<ImageId>,
    aerial: Option<ImageId>,
    /// Whether the rays cross fog that has a volume, whose light they read from the frame.
    in_air: bool,
    pyramid: BufferId,
    levels: [Option<PassId>; MOST_LEVELS],
    kept: ImageId,
    reflected: ImageId,
    surfaces: ImageId,
    deal: Option<Deal>,
    trace: PassId,
    rt: Option<RtPlan>,
    after: After,
}

/// What takes a frame's rays to what shading reads.
enum After {
    /// Blurs of mirrors' rays, into levels, beside the planes they're of.
    Blurs {
        planes: ImageId,
        passes: [PassId; LEVELS as usize - 1],
    },
    /// The mean over each lobe, of rays spread over them.
    Resolve {
        lobes: Lobes,
        found: BufferId,
        /// The last frame's surfaces, light and what it kept of it.
        previous: [ImageId; 3],
        light: ImageId,
        kept: ImageId,
        pass: PassId,
    },
}

impl Plan {
    /// Whether this plan includes the ray-traced reflection fallback passes.
    pub(crate) fn has_rt(&self) -> bool {
        self.rt.is_some()
    }

    /// What shading samples: the reflections, their surfaces and their planes; or the lobes' means,
    /// each ray's light, for the channels that show rays, and each pixel's lobe.
    pub(crate) fn sampled(&self) -> [Option<ImageId>; 3] {
        match &self.after {
            After::Blurs { planes, .. } => {
                [Some(self.reflected), Some(self.surfaces), Some(*planes)]
            }
            After::Resolve { light, .. } => {
                [Some(*light), Some(self.reflected), Some(self.surfaces)]
            }
        }
    }

    /// The reflections' part of the frame's data, for `settings`.
    ///
    /// It uses the indices `sampled` gives (a sampling pass's). Under lobes, its surfaces are each
    /// pixel's lobe, or each ray's light where the view shows rays (`rays_shown`).
    pub(crate) fn data(
        &self,
        sampled: impl Fn(ImageId) -> u32,
        settings: &Reflections,
        rays_shown: bool,
    ) -> ReflectionData {
        let [colors, first, last] = self.sampled().map(|image| image.map_or(0, &sampled));
        let resolved = matches!(self.after, After::Resolve { .. });
        let surfaces = if resolved && !rays_shown { last } else { first };
        ReflectionData {
            colors,
            surfaces,
            max_roughness: settings.max_roughness,
        }
    }

    /// The reflections' plane-distance pyramid part of the frame's data, for `unprojection`.
    ///
    /// Scales `view_mul` per pixel so shading reconstructs view-space positions directly from pixel
    /// and mip-texel coordinates.
    pub(crate) fn planes_data(
        &self,
        sampled: impl Fn(ImageId) -> u32,
        unprojection: Unprojection,
    ) -> ReflectionPlanesData {
        let size = Vec2::new(self.size[0] as f32, self.size[1] as f32);
        ReflectionPlanesData {
            view_mul: unprojection.view_mul / size,
            view_add: unprojection.view_add,
            planes: match &self.after {
                After::Blurs { planes, .. } => sampled(*planes),
                After::Resolve { .. } => 0,
            },
            _pad: 0,
        }
    }
}

/// A frame's keeping of the view's colors in its graph.
pub(crate) struct Keep {
    pass: PassId,
    depth: ImageId,
    shown: ImageId,
    shown_size: [u32; 2],
    kept: ImageId,
    size: [u32; 2],
}

/// How a frame draws the view, for its reflections.
///
/// - `clip_from_view` is a perspective, with antialiasing's offset.
/// - `unjittered` is this frame's world-to-clip matrix without antialiasing's `offset`, which is in
///   normalized coordinates.
/// - `kept` holds the kept colors' clip space, exposure and medium state from
///   [`Images::traced_against`]. Without them, no ray looks for its hit in the view.
/// - `kept_scale` rescales the kept colors to this frame's exposure (its exposure over theirs).
/// - `curr_fog` is this frame's height fog as rays off the view take it (`sums == 0`).
/// - `rays` says whether the trace writes each ray's outcome in place of what it found, for
///   [`crate::Channel::ReflectionRays`].
pub(crate) struct Seen {
    pub(crate) clip_from_view: Mat4,
    pub(crate) world_from_view: Mat4,
    pub(crate) unjittered: Mat4,
    pub(crate) offset: Vec2,
    pub(crate) camera: Vec3,
    pub(crate) exposure: f32,
    pub(crate) kept: Option<Kept>,
    pub(crate) kept_scale: f32,
    pub(crate) curr_fog: FogData,
    pub(crate) curr_aerial_luminance: f32,
    /// Held sky irradiance bindless slot when the sky wasn't prefiltered this frame (0 if none).
    pub(crate) held_irradiance: u32,
    pub(crate) curr_has_sky: bool,
    pub(crate) curr_sky_rotation: f32,
    pub(crate) settings: Reflections,
    pub(crate) rays: bool,
    /// Whether each pixel traces its ray, for the channels that show rays: else rough lobes' take
    /// turns over frames.
    pub(crate) whole: bool,
}

impl ReflectionPass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(Self {
            depth: pipeline("reflections depth", c"depth_main")?,
            reduce: pipeline("reflections depth levels", c"reduce_main")?,
            deal: pipeline("reflections deal", c"deal_main")?,
            trace: pipeline("reflections", c"trace_main")?,
            prepare_dispatch: pipeline("reflections dispatch", c"prepare_dispatch_main")?,
            rt: None,
            blur: pipeline("reflections blur", c"blur_main")?,
            keep: pipeline("reflections keep", c"keep_main")?,
            resolve: ComputePipeline::new(device, "reflections resolve", RESOLVE, c"resolve_main")?,
        })
    }

    pub(crate) fn has_rt(&self) -> bool {
        self.rt.is_some()
    }

    /// Builds the ray-traced reflection fallback pipeline on a worker thread.
    pub(crate) fn make_rt(device: &Arc<Device>) -> Result<RtPipelines> {
        let entry = c"rt_reflections_main";
        Ok(RtPipelines {
            shade: ComputePipeline::new(device, "reflections rt", spirv(device), entry)?,
            glass: ComputePipeline::new(device, "glass rays", glass::SPIRV, c"glass_rays_main")?,
        })
    }

    /// The screen's trace for fog that has a volume, which lights the air that rays cross.
    pub(crate) fn make_in_air(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "reflections in air", IN_AIR, c"trace_main")
    }

    pub(crate) fn install_rt(&mut self, rt: RtPipelines) {
        self.rt = Some(rt);
    }

    /// Upper-bounds the frame-arena bytes uploaded to deal out rays over their lobes and average them.
    pub(crate) fn resolve_upload_bytes() -> u64 {
        ((size_of::<Resolve>() + size_of::<Trace>()) as u64).next_multiple_of(16)
    }

    /// Upper-bounds extra frame-arena bytes uploaded by [`record`](Self::record) when ray-traced
    /// reflections run.
    pub(crate) fn rt_upload_bytes() -> u64 {
        let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
        aligned(size_of::<RtReflectionData>())
            + aligned(size_of::<TraceData>())
            + aligned(size_of::<FrameData>())
    }

    /// Declares the reflections at `size` in `graph`.
    ///
    /// They come from:
    ///
    /// - `depths`: the nearest is what's opaque, and the first is the visibility buffer's where
    ///   there is one;
    /// - `back`: the depth of what's opaque's nearest back faces
    ///   ([`Way::BackFaces`](crate::mesh::Way::BackFaces));
    /// - the shading `normals` an earlier pass found;
    /// - the world-space `motions` pairing with `depths`, for reprojecting moving hits;
    /// - `medium`: optional fog sums, sky irradiance, and aerial perspective inputs for stripping
    ///   camera-to-hit medium attenuation and re-applying reflector-to-hit attenuation;
    /// - optional `rt` graph dependencies for the ray-traced reflection fallback passes.
    ///
    /// They trace against the colors the frame before kept in the [`Images`]' first, at target
    /// `first`, if it did (`kept_any`), into those after it, in the order [`MIRRORED`] or, with
    /// `lobes`, [`LOBED`] says. The passes:
    ///
    /// - the depth pyramid's levels, in a buffer of the graph's;
    /// - with `lobes`, each pixel's surface and the rays due, for the trace;
    /// - the trace, into each ray's light, its surface and its plane;
    /// - optional dispatch preparation and ray-traced fallback over SSR misses;
    /// - the blurs of the levels after, or with `lobes`, the mean over each lobe.
    #[expect(
        clippy::too_many_arguments,
        reason = "each graph planning input is passed separately"
    )]
    pub(crate) fn plan(
        graph: &mut Graph,
        first: usize,
        kept_any: bool,
        depths: [ImageId; 2],
        back: ImageId,
        normals: [Option<ImageId>; 2],
        motions: [Option<ImageId>; 2],
        medium: MediumPlanInputs,
        size: [u32; 2],
        lobes: Option<Lobes>,
        rt: Option<RtPlanInputs>,
    ) -> Plan {
        // Each depth and motion once; a pair may name one image twice.
        let distinct = &depths[..if depths[0] == depths[1] { 1 } else { 2 }];
        let distinct_motions = match motions {
            [Some(a), Some(b)] if a == b => [Some(a), None],
            other => other,
        };
        let (count, _, bytes) = pyramid(size);
        let pyramid = graph.buffer("reflections depth pyramid", bytes);
        let rt_buffers = rt.map(|inputs| {
            let pixels = u64::from(size[0]) * u64::from(size[1]);
            let missed_pixels = graph.buffer("reflections missed", pixels * 4);
            let dispatch_args = graph.buffer("reflections dispatch", 16);
            (inputs, missed_pixels, dispatch_args)
        });
        let due = lobes.map(|_| {
            let pixels = u64::from(size[0]) * u64::from(size[1]);
            graph.buffer("reflections due", 16 + pixels * 4)
        });
        let mut levels = [None; MOST_LEVELS];
        for (i, level) in levels.iter_mut().take(count).enumerate() {
            let pass = graph.compute(label!("reflections depth"));
            let pass = match i {
                0 => {
                    let pass = (distinct.iter().chain([&back]))
                        .fold(pass, |pass, &depth| pass.sample(depth));
                    let counted = rt_buffers.map(|(_, _, dispatch_args)| dispatch_args);
                    (counted.into_iter().chain(due)).fold(pass, ComputePass::write_buffer)
                }
                _ => pass,
            };
            *level = Some(pass.write_buffer(pyramid).add());
        }
        let kept = graph.target(first);
        let reflected = graph.target(first + 1);
        // The images a frame writes of each pair, and those the last wrote.
        let turn = lobes.map_or(0, |lobes| (lobes.frame % 2) as usize);
        let [surfaces, planes] = match lobes {
            Some(_) => [
                graph.target(first + 2 + turn),
                graph.target(first + 3 - turn),
            ],
            None => [graph.target(first + 2), graph.target(first + 3)],
        };
        let found = lobes.map(|_| {
            let pixels = u64::from(size[0]) * u64::from(size[1]);
            graph.buffer("reflections rays", pixels * 8)
        });
        let averaged =
            (lobes.and_then(|lobes| lobes.last)).map(|_| [planes, graph.target(first + 7 - turn)]);
        let pace = lobes.map(|_| graph.target(first + 8));
        let deal = found.zip(due).zip(pace).map(|((found, due), pace)| {
            let pass = (graph.compute(label!("reflections deal")))
                .read_buffer(pyramid)
                .write_buffer(found)
                .write_buffer(due);
            let sampled = (distinct.iter().copied())
                .chain(normals.into_iter().flatten())
                .chain(distinct_motions.into_iter().flatten())
                .chain(averaged.into_iter().flatten())
                .chain(lobes.and_then(|lobes| lobes.paced.then_some(pace)));
            let pass = sampled
                .fold(pass, ComputePass::sample)
                .overwrite(reflected)
                .overwrite(surfaces)
                .add();
            let dispatch = (graph.compute(label!("reflections due")))
                .write_buffer(due)
                .add();
            Deal {
                pass,
                dispatch,
                due,
                pace,
            }
        });
        let trace = (graph.compute(label!("reflections")))
            .read_buffer(pyramid)
            .sample(back);
        let trace = match due {
            Some(due) => trace.indirect(due),
            None => trace,
        };
        let sampled = distinct
            .iter()
            .copied()
            .chain(kept_any.then_some(kept))
            .chain(normals.into_iter().flatten())
            .chain(distinct_motions.into_iter().flatten())
            .chain(medium.prev_fog.into_iter().flat_map(|(s, f)| [s, f]));
        // What lights the air holds the sky's irradiance and the aerial perspective too.
        let sampled = sampled.chain(
            (medium.sky_irradiance.into_iter().chain(medium.aerial))
                .filter(|_| medium.air.is_none()),
        );
        let trace = sampled.fold(trace, ComputePass::sample);
        let trace = match &medium.air {
            Some(air) => air.read(trace),
            None => trace,
        };
        let trace = match rt_buffers {
            Some((_, missed_pixels, dispatch_args)) => trace
                .write_buffer(missed_pixels)
                .write_buffer(dispatch_args),
            None => trace,
        };
        let trace = match found {
            Some(found) => (trace.write(reflected).write(surfaces)).write_buffer(found),
            None => (trace.overwrite(reflected).overwrite(surfaces)).overwrite(planes),
        };
        let trace = trace.add();
        let rt = rt_buffers.map(|(inputs, missed_pixels, dispatch_args)| {
            let pass = (graph.compute(label!("reflections dispatch"))).write_buffer(dispatch_args);
            let prepare_dispatch = match pace {
                Some(pace) => pass.write(pace),
                None => pass,
            }
            .add();
            let mut rt_pass = graph
                .compute(label!("reflections rt"))
                .indirect(dispatch_args)
                .read_buffer(missed_pixels);
            if let Some(skin) = inputs.skin {
                rt_pass = rt_pass.read_buffer(skin);
            }
            if let Some(clusters) = inputs.clusters {
                rt_pass = rt_pass.read_buffer(clusters);
            }
            let sampled = distinct
                .iter()
                .copied()
                .chain(inputs.shadows.into_iter().flatten())
                .chain(inputs.lamps.into_iter().flatten())
                .chain(inputs.passing.into_iter().flatten())
                .chain(inputs.bounce.into_iter().flatten())
                .chain(inputs.sky.into_iter().flatten())
                .chain(inputs.aerial);
            if let Some(found) = found {
                rt_pass = rt_pass.write_buffer(found);
            }
            let rt_pass = sampled
                .fold(rt_pass, ComputePass::sample)
                .write(reflected)
                .write(surfaces)
                .add();
            RtPlan {
                missed_pixels,
                dispatch_args,
                prepare_dispatch,
                rt_pass,
            }
        });
        let after = match lobes.zip(found) {
            Some((lobes, found)) => {
                let previous = [
                    planes,
                    graph.target(first + 5 - turn),
                    graph.target(first + 7 - turn),
                ];
                let [light, kept] = [
                    graph.target(first + 4 + turn),
                    graph.target(first + 6 + turn),
                ];
                let pass = (graph.compute(label!("reflections resolve")))
                    .read_buffer(pyramid)
                    .read_buffer(found)
                    .sample(reflected)
                    .sample(surfaces);
                let last = previous.into_iter().filter(|_| lobes.last.is_some());
                let sampled = (last.chain(distinct.iter().copied()))
                    .chain(distinct_motions.into_iter().flatten());
                let pass = sampled
                    .fold(pass, ComputePass::sample)
                    .overwrite(light)
                    .overwrite(kept)
                    .add();
                After::Resolve {
                    lobes,
                    found,
                    previous,
                    light,
                    kept,
                    pass,
                }
            }
            None => After::Blurs {
                planes,
                passes: std::array::from_fn(|_| {
                    (graph.compute(label!("reflections blur")))
                        .write(reflected)
                        .write(surfaces)
                        .write(planes)
                        .add()
                }),
            },
        };
        Plan {
            size,
            depths,
            back,
            normals,
            motions,
            prev_fog: medium.prev_fog,
            sky_irradiance: medium.sky_irradiance,
            aerial: medium.aerial,
            in_air: medium.air.is_some(),
            pyramid,
            levels,
            kept,
            reflected,
            surfaces,
            deal,
            trace,
            rt,
            after,
        }
    }

    /// Declares in `graph` the keeping of `shown` for the next frame's reflections.
    ///
    /// `shown` is the view's drawn and resolved colors at `shown_size`, which TAA may have resolved
    /// above the drawn `size`. They are kept at `size` in the [`Images`]' first, at target `first`,
    /// with how far ahead what they show is, from the view's drawn `depth`.
    pub(crate) fn plan_keep(
        graph: &mut Graph,
        first: usize,
        depth: ImageId,
        shown: ImageId,
        shown_size: [u32; 2],
        size: [u32; 2],
    ) -> Keep {
        let kept = graph.target(first);
        let pass = (graph.compute(label!("reflections keep")))
            .sample(shown)
            .sample(depth)
            .overwrite(kept)
            .add();
        Keep {
            pass,
            depth,
            shown,
            shown_size,
            kept,
            size,
        }
    }

    /// Records `plan`'s passes as the frame's next, for the view as `seen` says the frame draws it.
    pub(crate) fn record(
        &self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        seen: &Seen,
        air: Option<&AirRecordInputs<'_>>,
        rt: Option<&RtRecordInputs<'_>>,
    ) -> Result<()> {
        let (count, starts, _) = pyramid(plan.size);
        let dispatch = |size: [u32; 2]| [size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1];
        let Unprojection {
            view_mul,
            view_add,
            depth_mul,
            depth_add,
        } = Unprojection::new(seen.clip_from_view);
        for (level, &pass) in plan.levels.iter().flatten().enumerate() {
            let mut pass = frame.compute(pass);
            let size = level_size(plan.size, level);
            let push = match level {
                0 => Push {
                    pyramid: pass.address(plan.pyramid),
                    depths: plan.depths.map(|depth| pass.sampled(depth)),
                    size,
                    source: u32::from(plan.rt.is_some()) | u32::from(plan.deal.is_some()) << 1,
                    due: (plan.deal.as_ref()).map_or(0, |deal| pass.address(deal.due)),
                    back: pass.sampled(plan.back),
                    depth_mul,
                    depth_add,
                    thickness: seen.settings.thickness,
                    dispatch_args: plan
                        .rt
                        .as_ref()
                        .map_or(0, |rt| pass.address(rt.dispatch_args)),
                    ..Push::default()
                },
                _ => Push {
                    pyramid: pass.address(plan.pyramid),
                    size,
                    source_size: level_size(plan.size, level - 1),
                    source: starts[level - 1],
                    target: starts[level],
                    ..Push::default()
                },
            };
            pass.set_pipeline(if level == 0 {
                &self.depth
            } else {
                &self.reduce
            });
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(dispatch(size));
        }
        // The shader's view space has Z ahead. The world's views look down -Z.
        let ahead = Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        let world_from_ahead = seen.world_from_view * ahead;
        if let Some(deal) = &plan.deal {
            self.deal(frame, plan, deal, seen)?;
        }
        let mut pass = frame.compute(plan.trace);
        let normals =
            (plan.normals).map(|normals| normals.map_or(0, |normals| pass.sampled(normals)));
        let motions = (plan.motions).map(|motion| motion.map_or(0, |motion| pass.sampled(motion)));
        let prev = seen.kept.unwrap_or_default();
        let prev_fog_pair = plan
            .prev_fog
            .map(|(sums, far_sky)| (pass.sampled(sums), pass.sampled(far_sky)));
        let prev_fog_base = FogData::new(
            prev.fog,
            prev.fog_sky,
            prev.fog_sun,
            prev.exposure,
            prev_fog_pair.map(|_| prev.clip_from_world),
        );
        let prev_fog = match prev_fog_pair {
            Some((sums, far_sky)) => prev_fog_base.summed(sums, far_sky),
            None => prev_fog_base,
        };
        let aerial_slot = plan.aerial.map_or(0, |aerial| pass.sampled(aerial));
        let curr_aerial = if aerial_slot != 0 {
            AerialData::new(seen.unjittered, aerial_slot, seen.curr_aerial_luminance)
        } else {
            AerialData::default()
        };
        let prev_aerial_luminance = if aerial_slot != 0 {
            prev.aerial_luminance
        } else {
            0.0
        };
        let irradiance = match plan.sky_irradiance {
            Some(irradiance) => pass.sampled(irradiance),
            None => seen.held_irradiance,
        };
        let prev_specular_levels = u32::from(prev.irradiance && irradiance != 0);
        let curr_specular_levels = u32::from(seen.curr_has_sky && irradiance != 0);
        let has_medium = prev_fog != FogData::default()
            || seen.curr_fog != FogData::default()
            || prev_aerial_luminance > 0.0
            || seen.curr_aerial_luminance > 0.0;
        let (tracing, lit) = match air.filter(|_| plan.in_air) {
            Some(air) => {
                let data = (air.frame_data)(&|image| pass.sampled(image));
                (air.trace, pass.upload(bytemuck::bytes_of(&data))?.address())
            }
            None => (&self.trace, 0),
        };
        let medium_addr = if has_medium {
            let medium = MediumTrace {
                world_from_ahead,
                prev_fog,
                curr_fog: seen.curr_fog,
                curr_aerial,
                prev_aerial_luminance,
                prev_exposure: prev.exposure,
                prev_camera: prev.camera,
                curr_exposure: seen.exposure,
                curr_camera: seen.camera,
                irradiance,
                prev_specular_levels,
                curr_specular_levels,
                prev_sky_turn: crate::sky::turn_vec(prev.sky_rotation),
                curr_sky_turn: crate::sky::turn_vec(seen.curr_sky_rotation),
                _pad: [0; 2],
            };
            pass.upload(bytemuck::bytes_of(&medium))?.address()
        } else {
            0
        };
        let (rt_flags, rt_max_roughness) = if plan.rt.is_some() {
            (
                1 | (u32::from(has_medium) << 1),
                seen.settings.max_roughness,
            )
        } else {
            (u32::from(has_medium) << 1, 0.0)
        };
        let rt_flags = rt_flags | (u32::from(seen.whole) << 2);
        let trace = Trace {
            previous_clip_from_view: prev.clip_from_world * world_from_ahead,
            view_from_world: ahead * seen.world_from_view.inverse(),
            view_mul: view_mul.to_array(),
            view_add: view_add.to_array(),
            depth_mul,
            depth_add,
            size: plan.size,
            colors: seen.kept.map_or(0, |_| pass.sampled(plan.kept)),
            target: pass.storage(plan.reflected, 0),
            surfaces: pass.storage(plan.surfaces, 0),
            levels: count as u32,
            distance: seen.settings.distance,
            thickness: seen.settings.thickness,
            starts,
            scale: seen.kept_scale,
            normals,
            rays: seen.rays.into(),
            planes: match &plan.after {
                After::Blurs { planes, .. } => pass.storage(*planes, 0),
                After::Resolve { .. } => 0,
            },
            motions,
            rt_flags,
            rt_max_roughness,
            noise: match &plan.after {
                After::Blurs { .. } => 0,
                After::Resolve { lobes, .. } => lobes.noise,
            },
            kept_size: prev.size,
            kept_room: prev.room,
            // The rest is `deal_main`'s.
            ..Trace::zeroed()
        };
        let push = Push {
            pyramid: pass.address(plan.pyramid),
            trace: pass.upload(bytemuck::bytes_of(&trace))?.address(),
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            size: plan.size,
            back: pass.sampled(plan.back),
            missed_pixels: plan
                .rt
                .as_ref()
                .map_or(0, |rt| pass.address(rt.missed_pixels)),
            dispatch_args: plan
                .rt
                .as_ref()
                .map_or(0, |rt| pass.address(rt.dispatch_args)),
            medium: medium_addr,
            found: match &plan.after {
                After::Blurs { .. } => 0,
                After::Resolve { found, .. } => pass.address(*found),
            },
            due: (plan.deal.as_ref()).map_or(0, |deal| pass.address(deal.due)),
            frame: lit,
            ..Push::default()
        };
        pass.set_pipeline(tracing);
        pass.push_constants(bytemuck::bytes_of(&push));
        // Over the levels' padding too, because the trace clears it.
        let [width, height] = padded(plan.size);
        match &plan.deal {
            Some(deal) => pass.dispatch_indirect(deal.due, 0),
            None => pass.dispatch(dispatch([width, height])),
        }
        drop(pass);
        if let Some(rt_plan) = &plan.rt {
            let rt_inputs =
                rt.expect("ray-traced reflection record inputs match a planned RT fallback");
            {
                let mut pass = frame.compute(rt_plan.prepare_dispatch);
                let push = Push {
                    size: plan.size,
                    dispatch_args: pass.address(rt_plan.dispatch_args),
                    source_size: match &plan.after {
                        After::Resolve { lobes, .. } => [lobes.budget, u32::from(lobes.paced)],
                        After::Blurs { .. } => [0; 2],
                    },
                    target: (plan.deal.as_ref()).map_or(0, |deal| pass.storage(deal.pace, 0)),
                    ..Push::default()
                };
                pass.set_pipeline(&self.prepare_dispatch);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([1, 1, 1]);
            }
            {
                let mut pass = frame.compute(rt_plan.rt_pass);
                let traced = rt_inputs.traced;
                if traced.traced_address() != 0
                    && (!traced.uses_queries() || traced.tree_address() != 0)
                {
                    let rt_frame = (rt_inputs.frame_data)(&|image| pass.sampled(image));
                    let trace_data = TraceData::scene(traced.data(&pass));
                    let rt_data = RtReflectionData {
                        world_from_ahead: seen.world_from_view * ahead,
                        view_mul: view_mul.to_array(),
                        view_add: view_add.to_array(),
                        depth_mul,
                        depth_add,
                        _pad0: 0.0,
                        lobes: match &plan.after {
                            After::Blurs { .. } => 0,
                            After::Resolve { lobes, .. } => lobes.noise,
                        },
                        size: plan.size,
                        depths: plan.depths.map(|depth| pass.sampled(depth)),
                        reflected: pass.storage(plan.reflected, 0),
                        surfaces: pass.storage(plan.surfaces, 0),
                        _pad1: [0; 2],
                    };
                    let push = TracePush {
                        trace: pass.upload(bytemuck::bytes_of(&trace_data))?.address(),
                        frame: pass.upload(bytemuck::bytes_of(&rt_frame))?.address(),
                        traced: traced.traced_address(),
                        sums: pass.address(rt_plan.missed_pixels),
                        emitters: 0,
                        tree: match &plan.after {
                            After::Blurs { .. } => 0,
                            After::Resolve { found, .. } => pass.address(*found),
                        },
                        sky: pass.address(rt_plan.dispatch_args),
                        coat: rt_inputs.coat,
                        emitter_count: 0,
                        pass_param: 0,
                        probes: pass.upload(bytemuck::bytes_of(&rt_data))?.address(),
                    };
                    let pipeline = self
                        .rt
                        .as_ref()
                        .expect("ray-traced reflection pipeline built by ensure_rt");
                    pass.set_pipeline(&pipeline.shade);
                    pass.push_constants(bytemuck::bytes_of(&push));
                    pass.dispatch_indirect(rt_plan.dispatch_args, 0);
                }
            }
        }
        let (planes, blurs) = match &plan.after {
            After::Blurs { planes, passes } => (*planes, passes),
            After::Resolve { .. } => return self.resolve(frame, plan, seen),
        };
        let mut finer = [width, height];
        for (level, (&blur, size)) in (1..).zip(blurs.iter().zip(mip_sizes(width, height).skip(1)))
        {
            let mut pass = frame.compute(blur);
            let push = Push {
                size,
                source_size: finer,
                source: pass.storage(plan.reflected, level - 1),
                target: pass.storage(plan.reflected, level),
                surfaces: [level - 1, level].map(|level| pass.storage(plan.surfaces, level)),
                planes: [level - 1, level].map(|level| pass.storage(planes, level)),
                ..Push::default()
            };
            pass.set_pipeline(&self.blur);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(dispatch(size));
            finer = size;
        }
        Ok(())
    }

    /// Records the pass that finds each pixel's surface and deals out the rays over their lobes, and
    /// the one that sizes their dispatch.
    fn deal(&self, frame: &mut Frame<'_>, plan: &Plan, deal: &Deal, seen: &Seen) -> Result<()> {
        let After::Resolve {
            lobes,
            found,
            previous: [surfaces, _, kept],
            ..
        } = &plan.after
        else {
            return Ok(());
        };
        let Unprojection {
            view_mul,
            view_add,
            depth_mul,
            depth_add,
        } = Unprojection::new(seen.clip_from_view);
        let (levels, starts, _) = pyramid(plan.size);
        let ahead = Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        let mut pass = frame.compute(deal.pass);
        let sampled = |image: Option<ImageId>| image.map_or(0, |image| pass.sampled(image));
        let last = |image: ImageId| sampled(lobes.last.map(|_| image));
        let trace = Trace {
            view_from_world: ahead * seen.world_from_view.inverse(),
            view_mul: view_mul.to_array(),
            view_add: view_add.to_array(),
            depth_mul,
            depth_add,
            size: plan.size,
            target: pass.storage(plan.reflected, 0),
            surfaces: pass.storage(plan.surfaces, 0),
            levels: levels as u32,
            starts,
            normals: plan.normals.map(sampled),
            motions: plan.motions.map(sampled),
            rt_flags: u32::from(seen.whole) << 2,
            noise: lobes.noise,
            averaged_clip_from_view: lobes.last.map_or(Mat4::IDENTITY, |last| {
                last.unjittered * seen.world_from_view * ahead
            }),
            averaged_surfaces: last(*surfaces),
            averaged_kept: last(*kept),
            offset: (0.5 * seen.offset * Vec2::from(plan.size.map(|side| side as f32))).to_array(),
            paced: sampled(lobes.paced.then_some(deal.pace)),
            kept_size: lobes.last.map_or(plan.size, |last| last.size),
            ..Trace::zeroed()
        };
        let push = Push {
            pyramid: pass.address(plan.pyramid),
            trace: pass.upload(bytemuck::bytes_of(&trace))?.address(),
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            size: plan.size,
            found: pass.address(*found),
            due: pass.address(deal.due),
            ..Push::default()
        };
        pass.set_pipeline(&self.deal);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
        drop(pass);
        let mut pass = frame.compute(deal.dispatch);
        let push = Push {
            size: plan.size,
            dispatch_args: pass.address(deal.due),
            ..Push::default()
        };
        pass.set_pipeline(&self.prepare_dispatch);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([1, 1, 1]);
        Ok(())
    }

    /// Records the mean over each lobe of `plan`'s rays, if they spread over them.
    ///
    /// Once submitted, the frame notes it with [`Images::resolved`].
    fn resolve(&self, frame: &mut Frame<'_>, plan: &Plan, seen: &Seen) -> Result<()> {
        let After::Resolve {
            lobes,
            found,
            previous,
            light,
            kept,
            pass,
        } = &plan.after
        else {
            return Ok(());
        };
        let mut pass = frame.compute(*pass);
        let Unprojection {
            view_mul,
            depth_mul,
            depth_add,
            ..
        } = Unprojection::new(seen.clip_from_view);
        let drawn = seen.clip_from_view * seen.world_from_view.inverse();
        let here = Mat4::from_translation(seen.camera);
        let last = lobes.last.unwrap_or(Resolved {
            frame: 0,
            size: plan.size,
            unjittered: seen.unjittered,
            ways: [Vec3::ZERO; 3],
            eye: seen.camera,
            exposure: seen.exposure,
        });
        let [previous_surfaces, previous_light, previous_kept] = previous.map(|image| {
            if lobes.last.is_some() {
                pass.sampled(image)
            } else {
                0
            }
        });
        let [across, down, corner] = last.ways;
        let resolve = Resolve {
            clip_from_here: seen.unjittered * here,
            previous_clip_from_here: last.unjittered * here,
            ways: ways(drawn, seen.camera).map(|way| way.extend(0.0)),
            previous_ways: [
                across.extend(0.0),
                down.extend(0.0),
                corner.extend(if lobes.last.is_some() { 1.0 } else { 0.0 }),
            ],
            previous_eye: last.eye - seen.camera,
            scale: crate::exposure::rescale(seen.exposure, last.exposure),
            depth_mul,
            depth_add,
            size: plan.size,
            light: pass.sampled(plan.reflected),
            surfaces: pass.sampled(plan.surfaces),
            previous_surfaces,
            previous_light,
            previous_kept,
            target: pass.storage(*light, 0),
            kept: pass.storage(*kept, 0),
            noise: lobes.noise,
            motions: (plan.motions).map(|motion| motion.map_or(0, |motion| pass.sampled(motion))),
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            per_unit: plan.size[1] as f32 / view_mul.y.abs(),
            unused: 0,
            previous_size: last.size,
        };
        let push = ResolvePush {
            resolve: pass.upload(bytemuck::bytes_of(&resolve))?.address(),
            pyramid: pass.address(plan.pyramid),
            found: pass.address(*found),
        };
        pass.set_pipeline(&self.resolve);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
        Ok(())
    }

    /// Records `keep`'s pass as the frame's next, for the view the perspective `clip_from_view`
    /// drew.
    ///
    /// Once submitted, the frame notes it with [`Images::kept`].
    pub(crate) fn keep(&self, frame: &mut Frame<'_>, keep: &Keep, clip_from_view: Mat4) {
        let Unprojection {
            depth_mul,
            depth_add,
            ..
        } = Unprojection::new(clip_from_view);
        let mut pass = frame.compute(keep.pass);
        let depth = pass.sampled(keep.depth);
        let push = Push {
            depths: [depth; 2],
            depth_mul,
            depth_add,
            size: keep.size,
            source_size: keep.shown_size,
            source: pass.sampled(keep.shown),
            target: pass.storage(keep.kept, 0),
            ..Push::default()
        };
        pass.set_pipeline(&self.keep);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = keep.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kept_view_moves_with_the_origin() {
        let viewpoint = crate::Viewpoint {
            position: gg_core::math::DVec3::new(2.0, -1.0, 5.0),
            rotation: gg_core::math::Quat::from_rotation_y(0.3),
            projection: crate::Projection::Perspective {
                fov: 0.8,
                near: 0.1,
            },
        };
        let clip_from_world = viewpoint.view_projection(1.5);
        let mut images = Images::default();
        let medium = KeptMedium {
            camera: viewpoint.position.as_vec3(),
            fog: Some(Fog {
                height: 12.5,
                ..Fog::default()
            }),
            fog_volumed: true,
            ..KeptMedium::default()
        };
        images.kept(7, [64, 32], clip_from_world, 0.5, medium);
        let by = Vec3::new(1024.0, 50.0, -2048.0);
        images.moved(by);
        let moved = images.traced_against(8, false).expect("kept");
        assert_eq!(moved.exposure, 0.5);
        assert_eq!(moved.camera, viewpoint.position.as_vec3() - by);
        assert_eq!(moved.fog.expect("fog").height, 12.5 - by.y);
        let p = Vec3::new(0.3, 1.2, -3.0);
        let (was, is) = (
            clip_from_world.project_point3(p),
            moved.clip_from_world.project_point3(p - by),
        );
        assert!(is.abs_diff_eq(was, 1e-4), "{is}, not {was}");
    }

    /// Levels lie back to back, as the shader reads them, and are no more than its most.
    #[test]
    fn the_pyramid_halves_the_view_to_a_texel() {
        let (count, starts, bytes) = pyramid([5, 3]);
        // 5 by 3, 3 by 2, 2 by 1, 1 by 1.
        assert_eq!(count, 4);
        assert_eq!(starts[..4], [0, 15, 21, 23]);
        assert_eq!(bytes, 24 * 8);
        assert_eq!(pyramid([1, 1]).0, 1);
        let (count, starts, _) = pyramid([1280, 720]);
        assert_eq!(count, 12);
        assert_eq!(starts[1], 1280 * 720);
        assert_eq!(level_size([1280, 720], 11), [1, 1]);
        assert_eq!(pyramid([4096, 4096]).0, MOST_LEVELS);
        assert_eq!(level_size([1280, 720], 4), [80, 45]);
        assert_eq!(level_size([1281, 721], 4), [81, 46]);
    }

    /// The padding reaches whole texels of the last level. A view a few pixels across still has
    /// one.
    #[test]
    fn the_reflections_pad_the_view_to_their_last_levels_texels() {
        assert_eq!(padded([1280, 720]), [1280, 768]);
        assert_eq!(padded([1281, 64]), [1344, 64]);
        assert_eq!(padded([4, 16]), [64, 64]);
    }

    /// Kept colors are traced against with the exposure they were kept at, and never across a cut.
    ///
    /// They aren't once a cut forgets them or the images go, like for a frame without reflections
    /// or a resize, even if the next frame number comes. Images made again hold nothing.
    #[test]
    fn colors_are_traced_against_by_the_next_frame_alone_until_their_images_go() {
        let mut images = Images::default();
        let drawn = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        let medium = KeptMedium {
            fog_volumed: true,
            ..KeptMedium::default()
        };
        assert_eq!(images.traced_against(1, false), None);
        images.kept(5, [8, 4], drawn, 0.25, medium);
        let kept = images.traced_against(6, false).expect("kept");
        assert_eq!((kept.clip_from_world, kept.exposure), (drawn, 0.25));
        assert!(kept.fog_volumed);
        assert_eq!(images.traced_against(6, true), None);
        assert_eq!(images.traced_against(7, false), None);
        assert_eq!(images.traced_against(5, false), None);
        images.carry(6);
        let carried = images.traced_against(7, false).expect("carried");
        assert!(!carried.fog_volumed);
        images.cut();
        assert_eq!(images.traced_against(7, false), None);
        images.kept(5, [8, 4], drawn, 0.25, medium);
        images.forget();
        assert_eq!(images.traced_against(6, false), None);
    }

    #[test]
    fn only_a_positive_finite_distance_thickness_and_max_roughness_reflect() {
        assert!(Reflections::default().reflects());
        let base = Reflections::default();
        for broken in [
            Reflections {
                distance: 0.0,
                ..base
            },
            Reflections {
                distance: f32::INFINITY,
                ..base
            },
            Reflections {
                thickness: -1.0,
                ..base
            },
            Reflections {
                thickness: f32::NAN,
                ..base
            },
            Reflections {
                max_roughness: 0.0,
                ..base
            },
        ] {
            assert!(!broken.reflects(), "{broken:?}");
        }
    }
}
