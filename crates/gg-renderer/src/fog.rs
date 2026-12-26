//! Height fog, and the passes that apply it.
//!
//! The fog thins exponentially with height. It dims the light from what the view shows by its
//! optical depth to the eye, integrated in closed form. It scatters the sky's light and the sun's
//! toward the eye (`shaders/fog.slang`). The pass fogs what's opaque, the sky included, from the
//! view's depth. The pass runs before what blends. What blends fogs itself as it draws.
//!
//! Within [`Fog::volume`] of a perspective's eye, the fog is lit and summed in a volume of froxels
//! first (`shaders/fog_volume.slang`), so it takes the sun's shadows and lamps light it. The light
//! from all around is what bounce light's probes find there. Without them, it's the sky's, which
//! reaches only air that sees the sky past what's opaque, as the [`Cover`] drawn from above says.
//! Past it, the closed form goes on from the volume's far side.
//!
//! Under an atmosphere, the fog is nearer the eye than the air's haze. What's lit is hazed as it
//! shades and fogged after. The sky from the atmosphere's table is treated the same way. The
//! atmosphere's ambient light and its sun, dimmed by the air, light the fog.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec3, libm};
use gg_core::{Result, label};
use gg_gpu::{
    BufferId, ComputePass, ComputePipeline, Device, Frame, Graph, ImageId, PassId, StorageImage,
    Target,
};

use crate::RenderLight;
use crate::exposure::rescale;
use crate::light::LUMINANCE;
use crate::mesh::FrameData;
use crate::reflections::ReflectionPass;
use crate::taa::halton;

mod cover;

pub(crate) use cover::Cover;
use cover::CoverData;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fogging.spv"));
static VOLUME_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fog_volume.spv"));

/// Pixels across and down per workgroup: `GROUP` in `shaders/fogging.slang`.
const GROUP: u32 = 8;

/// Pixels of the drawn view across and down per froxel through 1080p; wider past [`MOST_FROXELS`]
/// along the longer side so 4K stays at the same 240×135×64 grid and froxels stay square.
const FROXEL: u32 = 8;

/// The most froxels across or down, within Vulkan's least `maxImageDimension3D` (256).
const MOST_FROXELS: u32 = 240;

/// The volume's slices from the eye: `FOG_SLICES` in `shaders/fog.slang`.
const SLICES: u32 = 64;

/// The distance from the eye, in world units, within which the volume's slices are about alike in
/// thickness. Past it, they thicken in step with the distance: a slice is 1/15 as thick as it is far
/// at 64 slices to 64 units.
const NEAR: f32 = 1.0;

/// Froxels each way to a cell of the light that bounce light's probes bring: `CELL` in
/// `shaders/fog_volume.slang`. The probes stand farther apart than that.
const CELL: u32 = 2;

/// Frame targets [`Volume`] takes: the froxels' light in two images that take turns, their sums,
/// the light from all around at the far slice in two 2D images that take turns, and the cells of
/// what the probes bring.
pub(crate) const TARGETS: usize = 6;

/// How many places in a froxel the volume's light cycles through, by Halton's bases 2, 3 and 5,
/// and turns of the ways it looks for the sky, by base 7.
///
/// Divides temporal antialiasing's 8-, 16- and 32-offset cycles cleanly, like `PHASES` in `ao.rs`,
/// so each offset draws a settled still view's fogged pixel as it did a cycle before, which the
/// resolve needs to keep it unclipped.
const JITTERS: u64 = 8;

/// The share of a frame's light the volume keeps when it blends into the last frame's: Unreal's
/// (`r.VolumetricFog.HistoryWeight` 0.9). A moving shadow's shaft trails about 10 frames.
const BLEND: f32 = 0.1;

/// The largest Henyey-Greenstein g of the sun's lobe. At 1 the lobe narrows to an infinitely bright
/// point.
const MOST_ANISOTROPIC: f32 = 0.99;

/// Height fog, as [`RenderData::fog`](crate::RenderData::fog) gives it.
///
/// The fog's density is `density` at `height`. It thins exponentially above by `falloff` and
/// thickens below. It starts at `start` along the way from the eye. It scatters `color` of the
/// light reaching it. That light is the sky's from all around (`luminance` without a sky), and the
/// sun's (the brightest directional light) in a lobe as narrow as `anisotropy` makes it. Within
/// `volume` of the eye, the sun's shadows dim the sun's light, and point and spot lights light the
/// fog too, in lobes alike. There bounce light brings the sky's light and the world's as they
/// reach the air. Without it, the sky's light reaches only air that sees the sky past what's opaque,
/// in the share it sees. Past `volume`, `sun` scales the sun's light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fog {
    /// The extinction at `height`: the share of light taken out per world unit.
    ///
    /// 0.02 by default, which lets a third of the light through from 50 units away. 0 shows no fog.
    pub density: f32,
    /// How fast the fog thins with height, per unit.
    ///
    /// The density at `height + h` is `density × e^(-falloff × h)`, which halves every 0.69 /
    /// `falloff` units up. 0.2 by default. At 0, the density is alike at every height.
    pub falloff: f32,
    /// Along +Y.
    pub height: f32,
    /// Where the fog starts, as a distance from the eye in world units. What's nearer shows
    /// unfogged. 0 by default.
    pub start: f32,
    /// The most of the light from behind the fog that the fog takes out, 0 to 1.
    ///
    /// 1 (the default) hides what's far enough away, the sky included. Less lets the rest show
    /// through at any distance.
    pub opacity: f32,
    /// The share of the light reaching the fog that it scatters toward the eye rather than absorbs,
    /// in linear RGB. White by default, because water droplets scatter every color alike.
    pub color: Vec3,
    /// The luminance of the light from all around in a world without a sky, in cd/m², before
    /// exposure. 10,000 by default, about a bright day's sky.
    pub luminance: f32,
    /// How much of the sun's light reaches the fog past `volume`. 1 (the default) is the open. Less
    /// stands in for shadows the fog doesn't take there, such as a courtyard's walls.
    pub sun: f32,
    /// How much more of the sun's light the fog scatters forward than other ways.
    ///
    /// This is Henyey-Greenstein's g. At 0 the fog scatters alike every way. Toward 1, a glow round
    /// the sun narrows and brightens. Clamped to 0.99. 0.6 by default.
    pub anisotropy: f32,
    /// How far from the eye the fog takes the sun's shadows, and the frame's point and spot
    /// lights with theirs, in world units. 64 by default.
    ///
    /// Within it, the fog is lit in froxels, 8 pixels across through 1080p (capped at 240 along
    /// the longer side) and 64 slices deep, so a shadow narrower than a froxel blurs. With bounce
    /// light, the air under a roof takes what its surroundings send it. Without, the sky's light
    /// reaches only air that sees the sky past what's opaque, in the share it sees: none under a
    /// roof. Past `volume`, and in an orthographic view, every point is lit alike by the sky and the
    /// sun, as if nothing shadowed it. 0 for nowhere, which costs nothing.
    pub volume: f32,
}

impl Default for Fog {
    fn default() -> Self {
        Self {
            density: 0.02,
            falloff: 0.2,
            height: 0.0,
            start: 0.0,
            opacity: 1.0,
            color: Vec3::ONE,
            luminance: 10_000.0,
            sun: 1.0,
            anisotropy: 0.6,
            volume: 64.0,
        }
    }
}

impl Fog {
    /// The name of the first field that's a NaN or an infinity, if any.
    ///
    /// Such fog would turn the view black, so it shows as none.
    pub fn non_finite(&self) -> Option<&'static str> {
        let numbers = [
            ("density", self.density),
            ("falloff", self.falloff),
            ("height", self.height),
            ("start", self.start),
            ("opacity", self.opacity),
            ("color.x", self.color.x),
            ("color.y", self.color.y),
            ("color.z", self.color.z),
            ("luminance", self.luminance),
            ("sun", self.sun),
            ("anisotropy", self.anisotropy),
            ("volume", self.volume),
        ];
        (numbers.into_iter()).find_map(|(name, number)| (!number.is_finite()).then_some(name))
    }

    /// Whether the fog fogs anything. It doesn't with a density of 0 or less, or a non-finite
    /// field.
    pub(crate) fn shows(&self) -> bool {
        self.density > 0.0 && self.non_finite().is_none()
    }
}

/// `Fog` in `shaders/mesh.slang`, field for field. The shader documents the fields. The default
/// fogs nothing.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct FogData {
    ambient: Vec3,
    density: f32,
    sun: Vec3,
    falloff: f32,
    to_sun: Vec3,
    height: f32,
    start: f32,
    least: f32,
    anisotropy: f32,
    sun_share: f32,
    clip_from_world: Mat4,
    /// The sums' texture slot, set only for the passes that sample them ([`FogData::summed`]).
    sums: u32,
    reach: f32,
    near: f32,
    depth_scale: f32,
    scattered: Vec3,
    /// The texture slot of the light from all around at the far slice, set beside `sums` by
    /// [`FogData::summed`].
    far_sky: u32,
}

const _: () = {
    assert!(offset_of!(FogData, ambient) == 0);
    assert!(offset_of!(FogData, sun) == 16);
    assert!(offset_of!(FogData, to_sun) == 32);
    assert!(offset_of!(FogData, start) == 48);
    assert!(offset_of!(FogData, clip_from_world) == 64);
    assert!(offset_of!(FogData, sums) == 128);
    assert!(offset_of!(FogData, scattered) == 144);
    assert!(offset_of!(FogData, far_sky) == 156);
    assert!(size_of::<FogData>() == 160);
};

impl FogData {
    /// Returns `fog`'s data at `exposure`, or the default if the fog doesn't show.
    ///
    /// The fog is lit from all around by the sky's luminance `sky`, or by its own without a sky.
    /// It's also lit by [`sun`]. With `volume`, the frame's world-to-clip matrix without
    /// antialiasing's offset, it reaches [`Fog::volume`] in a volume: see [`FogPass`].
    pub(crate) fn new(
        fog: Option<Fog>,
        sky: Option<f32>,
        fog_sun: Option<RenderLight>,
        exposure: f32,
        volume: Option<Mat4>,
    ) -> Self {
        let Some(fog) = fog.filter(Fog::shows) else {
            return Self::default();
        };
        let scattered = fog.color.max(Vec3::ZERO) * exposure;
        let around = sky.unwrap_or(fog.luminance).max(0.0);
        let sun = sun(fog_sun);
        let reach = if volume.is_some() { fog.volume } else { 0.0 };
        Self {
            ambient: scattered * around,
            density: fog.density,
            sun: sun.map_or(Vec3::ZERO, |(_, light)| scattered * light),
            falloff: fog.falloff.max(0.0),
            to_sun: sun.map_or(Vec3::Y, |(to_sun, _)| to_sun),
            height: fog.height,
            start: fog.start.max(0.0),
            least: 1.0 - fog.opacity.clamp(0.0, 1.0),
            anisotropy: fog.anisotropy.clamp(0.0, MOST_ANISOTROPIC),
            sun_share: fog.sun.max(0.0),
            clip_from_world: volume.unwrap_or(Mat4::ZERO),
            sums: 0,
            reach,
            near: NEAR,
            depth_scale: if reach > 0.0 {
                1.0 / libm::log2f(1.0 + reach / NEAR)
            } else {
                0.0
            },
            scattered,
            far_sky: 0,
        }
    }

    /// The data with the volume's `sums` and `far_sky` texture slots, for a pass that samples
    /// them.
    pub(crate) fn summed(self, sums: u32, far_sky: u32) -> Self {
        Self {
            sums,
            far_sky,
            ..self
        }
    }
}

/// Whether a frame fogs within [`Fog::volume`] through a volume: in fog that shows, with a
/// volume, through a perspective.
pub(crate) fn volumed(fog: Option<Fog>, perspective: bool) -> bool {
    perspective && fog.is_some_and(|fog| fog.shows() && fog.volume > 0.0)
}

/// Returns the brightest shining directional light among `lights`.
///
/// Among equals it picks the first, matching shadows.
#[cfg(test)]
pub(crate) fn sun_light(lights: &[RenderLight]) -> Option<RenderLight> {
    crate::light::LightSummary::scan(lights)
        .fog_sun
        .map(|(_, light)| light)
}

/// Returns the way toward the sun, a unit vector, and the sun's light in lux.
fn sun(light: Option<RenderLight>) -> Option<(Vec3, Vec3)> {
    let light = light?;
    let to_sun = -light.direction.try_normalize()?;
    (light.color.dot(LUMINANCE) > 0.0).then_some((to_sun, light.color))
}

/// `FogPush` in `shaders/fogging.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct FogPush {
    world_from_clip: Mat4,
    frame: u64,
    size: [u32; 2],
    depth: u32,
    target: u32,
}

const _: () = {
    assert!(offset_of!(FogPush, world_from_clip) == 0);
    assert!(offset_of!(FogPush, frame) == 64);
    assert!(offset_of!(FogPush, size) == 72);
    assert!(offset_of!(FogPush, depth) == 80);
    assert!(offset_of!(FogPush, target) == 84);
    assert!(size_of::<FogPush>() == 88);
    assert!(size_of::<FogPush>() <= 128);
};

/// `VolumePush` in `shaders/fog_volume.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct VolumePush {
    frame: u64,
    volume: u64,
    size: [u32; 2],
    light: u32,
    sums: u32,
    history: u32,
    far_sky: u32,
    far_sky_history: u32,
    air: u32,
    depth: u32,
    unused: u32,
    view: [u32; 2],
}

const _: () = {
    assert!(offset_of!(VolumePush, frame) == 0);
    assert!(offset_of!(VolumePush, volume) == 8);
    assert!(offset_of!(VolumePush, size) == 16);
    assert!(offset_of!(VolumePush, light) == 24);
    assert!(offset_of!(VolumePush, sums) == 28);
    assert!(offset_of!(VolumePush, history) == 32);
    assert!(offset_of!(VolumePush, far_sky) == 36);
    assert!(offset_of!(VolumePush, far_sky_history) == 40);
    assert!(offset_of!(VolumePush, air) == 44);
    assert!(offset_of!(VolumePush, depth) == 48);
    assert!(offset_of!(VolumePush, view) == 56);
    assert!(size_of::<VolumePush>() == 64);
    assert!(size_of::<VolumePush>() <= 128);
};

/// `VolumeFrame` in `shaders/fog_volume.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Default, NoUninit)]
struct VolumeFrame {
    world_from_clip: Mat4,
    last_clip_from_world: Mat4,
    last_eye: Vec3,
    blend: f32,
    jitter: Vec3,
    turn: f32,
    cover: CoverData,
    rescale: f32,
    unused: [u32; 3],
}

const _: () = {
    assert!(offset_of!(VolumeFrame, world_from_clip) == 0);
    assert!(offset_of!(VolumeFrame, last_clip_from_world) == 64);
    assert!(offset_of!(VolumeFrame, last_eye) == 128);
    assert!(offset_of!(VolumeFrame, jitter) == 144);
    assert!(offset_of!(VolumeFrame, cover) == 160);
    assert!(offset_of!(VolumeFrame, rescale) == 192);
    assert!(size_of::<VolumeFrame>() == 208);
};

/// The fog's volume, kept from frame to frame in storage images, made at the froxels' size, as
/// [`TARGETS`] lists them.
///
/// Each frame lights one light image, blending into the other, which the frame before lit, where
/// each froxel's middle was then. It's apart from [`FogPass`] because a frame takes its images as
/// targets while recording.
#[derive(Default)]
pub(crate) struct Volume {
    active: Option<[StorageImage; TARGETS]>,
    staged: Option<[StorageImage; TARGETS]>,
    last: Option<Lit>,
    /// Frames lit. The count picks each frame's place in its froxels and its light image.
    lit: u64,
}

/// The last frame that lit the volume: its number, the froxels across and down, the volume's
/// reach, its world-to-clip matrix without antialiasing's offset, its eye, and the exposure of the
/// light in it.
#[derive(Clone, Copy)]
struct Lit {
    frame: u64,
    size: [u32; 2],
    reach: f32,
    clip_from_world: Mat4,
    eye: Vec3,
    exposure: f32,
}

/// What says how much light from all around reaches the volume's air.
#[derive(Clone, Copy, Default)]
pub(crate) struct Air {
    /// Whether the view has bounce light, whose probes say it wherever light reaches them.
    pub(crate) probed: bool,
    /// What covers the fog, if something may and the probes may not say.
    pub(crate) cover: Option<Cover>,
}

/// What a frame fogging through the volume takes of it ([`Volume::volumed`]).
#[derive(Clone, Copy)]
pub(crate) struct Volumed {
    /// Its first target.
    first: usize,
    /// Across, down and deep.
    froxels: [u32; 3],
    /// Which of its two light images the frame lights.
    turn: usize,
    /// The last frame's world-to-clip matrix without antialiasing's offset, its eye and its
    /// exposure, if the frame blends into its light.
    history: Option<(Mat4, Vec3, f32)>,
    /// Where in its froxel the frame samples, 0 to 1 each way, before each froxel's own turn. A
    /// frame without history samples the middles.
    jitter: Vec3,
    /// How far round the frame turns the ways each point looks for the sky, 0 to 1, before each
    /// froxel's own turn. A frame without history looks fixed ways.
    around: f32,
    air: Air,
}

impl Volumed {
    /// What covers the fog, which the frame draws before the volume's light, if something may.
    pub(crate) fn cover(&self) -> Option<Cover> {
        self.air.cover
    }

    /// Frame target indices `(sums, prev_far_sky)` written by the previous volumed frame, still
    /// intact during early passes before this frame's [`FogPass`] runs.
    pub(crate) fn prev_targets(&self) -> (usize, usize) {
        (self.first + 2, self.first + 3 + 1 - self.turn)
    }
}

impl Volume {
    /// Stages new images for a view drawn at `size` at most if none exist or their size differs, keeping
    /// `active` and `last` intact until `Frames::begin` succeeds.
    pub(crate) fn prepare(&mut self, device: &Arc<Device>, size: [u32; 2]) -> Result<()> {
        self.staged = None;
        let froxels = froxels(size);
        let made = |image: &StorageImage| image.size() == [froxels[0], froxels[1]];
        if (self.active.as_ref()).is_some_and(|images| made(&images[0])) {
            return Ok(());
        }
        let volume = |name| StorageImage::volume(device, froxels, name);
        let far = |name| StorageImage::new(device, [froxels[0], froxels[1]], 1, false, name);
        let cells = froxels.map(|side| side.div_ceil(CELL));
        self.staged = Some([
            volume("fog volume light 0")?,
            volume("fog volume light 1")?,
            volume("fog volume sums")?,
            far("fog volume far light 0")?,
            far("fog volume far light 1")?,
            StorageImage::volume(device, cells, "fog volume air")?,
        ]);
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

    /// Drops its images and what they hold, like a frame fogging without a volume does.
    pub(crate) fn forget(&mut self) {
        self.active = None;
        self.staged = None;
        self.last = None;
    }

    /// Moves what it keeps into the space of a frame whose origin is `by` further along.
    ///
    /// What was at `p` is at `p - by`: see [`RenderData::origin`](crate::RenderData::origin).
    pub(crate) fn moved(&mut self, by: Vec3) {
        if let Some(last) = &mut self.last {
            last.clip_from_world *= Mat4::from_translation(by);
            last.eye -= by;
        }
    }

    /// What frame `frame`, drawn at `size` at most and reaching `reach`, takes of the volume, whose
    /// first target is `first`, lit from all around as `air` says.
    ///
    /// It blends into the light of the frame before, if that lit the volume at this size and
    /// reach, and the view isn't `cut`.
    pub(crate) fn volumed(
        &self,
        first: usize,
        frame: u64,
        size: [u32; 2],
        reach: f32,
        cut: bool,
        air: Air,
    ) -> Volumed {
        let froxels = froxels(size);
        let [across, down, _] = froxels;
        let history = (self.last)
            .filter(|last| {
                !cut && self.staged.is_none()
                    && last.frame + 1 == frame
                    && last.size == [across, down]
                    && last.reach == reach
            })
            .map(|last| (last.clip_from_world, last.eye, last.exposure));
        let index = self.lit % JITTERS + 1;
        let jitter = Vec3::new(halton(index, 2), halton(index, 3), halton(index, 5));
        Volumed {
            first,
            froxels,
            turn: (self.lit % 2) as usize,
            history,
            jitter,
            around: halton(index, 7),
            air,
        }
    }

    /// Notes that submitted frame `frame` lit the volume, drawn at `size` at most and reaching `reach`, by
    /// `clip_from_world` without antialiasing's offset, from `eye`, at `exposure`.
    pub(crate) fn lit(
        &mut self,
        frame: u64,
        size: [u32; 2],
        reach: f32,
        clip_from_world: Mat4,
        eye: Vec3,
        exposure: f32,
    ) {
        let [across, down, _] = froxels(size);
        self.lit += 1;
        self.last = Some(Lit {
            frame,
            size: [across, down],
            reach,
            clip_from_world,
            eye,
            exposure,
        });
    }

    /// The images, as a frame that fogs through the volume takes them as targets.
    ///
    /// # Panics
    ///
    /// - [`Volume::prepare`] hasn't made them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; TARGETS] {
        let images = self
            .staged
            .as_mut()
            .or(self.active.as_mut())
            .expect("a frame binds the volume it prepared");
        images.each_mut().map(Target::Storage)
    }
}

/// The volume's froxels across, down and deep for a view drawn at `size` at most: as many while its
/// frames keep to their time, so the volume keeps its light.
fn froxels(size: [u32; 2]) -> [u32; 3] {
    let step = FROXEL.max(size[0].max(size[1]).div_ceil(MOST_FROXELS));
    let [across, down] = size.map(|side| side.div_ceil(step).clamp(1, MOST_FROXELS));
    [across, down, SLICES]
}

/// Volumetric fog's compute pipelines, built lazily together on first volumetric fog frame.
pub(crate) struct FogVolume {
    /// [`ReflectionPass::make_in_air`]'s.
    reflections: ComputePipeline,
    volume_air: ComputePipeline,
    volume_light: ComputePipeline,
    volume_sums: ComputePipeline,
}

/// Fogs the view's colors from its depth, through the volume within its reach.
pub(crate) struct FogPass {
    fog: Option<ComputePipeline>,
    volume: Option<FogVolume>,
}

pub(crate) struct Plan {
    pass: PassId,
    size: [u32; 2],
    depth: ImageId,
    colors: ImageId,
    volume: Option<VolumePlan>,
}

/// The fog's volume in a frame's graph.
struct VolumePlan {
    /// Finds what the probes bring to the air, in cells, if the frame has probes.
    air: Option<(PassId, ImageId)>,
    light_pass: PassId,
    sum_pass: PassId,
    light: ImageId,
    /// The light the frame before lit, if the frame blends into it.
    last: Option<ImageId>,
    sums: ImageId,
    /// The light from all around at the far slice, written this frame.
    far_sky: ImageId,
    /// The same from the frame before, if blending history.
    far_sky_last: Option<ImageId>,
    /// What covers the fog, as [`Volumed::cover`] fits it, if something may.
    cover: Option<ImageId>,
    volumed: Volumed,
}

impl Plan {
    /// The volume's `(sums, far_sky)` images sampled by passes that draw what blends, if the frame
    /// has a volume.
    pub(crate) fn volume_images(&self) -> Option<(ImageId, ImageId)> {
        self.volume
            .as_ref()
            .map(|volume| (volume.sums, volume.far_sky))
    }
}

impl FogPass {
    pub(crate) fn new() -> Self {
        Self {
            fog: None,
            volume: None,
        }
    }

    pub(crate) fn has_fog(&self) -> bool {
        self.fog.is_some()
    }

    pub(crate) fn has_volume(&self) -> bool {
        self.volume.is_some()
    }

    /// The screen's reflections' trace for fog that has a volume, once a frame has shown such fog.
    pub(crate) fn reflections(&self) -> Option<&ComputePipeline> {
        self.volume.as_ref().map(|volume| &volume.reflections)
    }

    pub(crate) fn make_fog(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "fog", SPIRV, c"fog_main")
    }

    pub(crate) fn make_volume(device: &Arc<Device>) -> Result<FogVolume> {
        Ok(FogVolume {
            reflections: ReflectionPass::make_in_air(device)?,
            volume_air: ComputePipeline::new(device, "fog volume air", VOLUME_SPIRV, c"air_main")?,
            volume_light: ComputePipeline::new(
                device,
                "fog volume light",
                VOLUME_SPIRV,
                c"light_main",
            )?,
            volume_sums: ComputePipeline::new(
                device,
                "fog volume sums",
                VOLUME_SPIRV,
                c"sum_main",
            )?,
        })
    }

    pub(crate) fn install_fog(&mut self, fog: ComputePipeline) {
        self.fog = Some(fog);
    }

    pub(crate) fn install_volume(&mut self, volume: FogVolume) {
        self.volume = Some(volume);
    }

    /// Declares the pass that fogs `colors` from `depth` in `graph`. It also samples `lit`, the
    /// sky's light images, in the frame that prefilters them.
    ///
    /// With `volume`, what the frame takes of the volume, what its light samples (the sky's
    /// light, the atmosphere's tables, the shadow maps and bounce light's probes), the lights'
    /// clusters and the cover's image, if [`Volumed::cover`] has a cover, the volume's passes come
    /// first.
    pub(crate) fn plan(
        graph: &mut Graph,
        size: [u32; 2],
        depth: ImageId,
        colors: ImageId,
        lit: impl Iterator<Item = ImageId>,
        volume: Option<(
            Volumed,
            impl Iterator<Item = ImageId> + Clone,
            Option<BufferId>,
            Option<ImageId>,
        )>,
    ) -> Plan {
        let volume = volume.map(|(volumed, sampled, clusters, cover)| {
            let Volumed { first, turn, .. } = volumed;
            let light = graph.target(first + turn);
            let last = volumed.history.map(|_| graph.target(first + 1 - turn));
            let sums = graph.target(first + 2);
            let far_sky = graph.target(first + 3 + turn);
            let far_sky_last = volumed.history.map(|_| graph.target(first + 3 + 1 - turn));
            let air = volumed.air.probed.then(|| {
                let air = graph.target(first + 5);
                let pass = sampled.clone().fold(
                    graph.compute(label!("fog volume air")).sample(depth),
                    ComputePass::sample,
                );
                (pass.overwrite(air).add(), air)
            });
            let light_pass = (sampled.chain(last).chain(far_sky_last).chain(cover))
                .chain(air.map(|(_, air)| air))
                .fold(
                    graph.compute(label!("fog volume light")),
                    ComputePass::sample,
                );
            let light_pass = match clusters {
                Some(clusters) => light_pass.read_buffer(clusters),
                None => light_pass,
            };
            VolumePlan {
                air,
                light_pass: light_pass.overwrite(light).overwrite(far_sky).add(),
                sum_pass: (graph.compute(label!("fog volume sums")))
                    .sample(light)
                    .overwrite(sums)
                    .add(),
                light,
                last,
                sums,
                far_sky,
                far_sky_last,
                cover,
                volumed,
            }
        });
        let pass = lit.fold(
            graph.compute(label!("fog")).sample(depth),
            ComputePass::sample,
        );
        let pass = match &volume {
            Some(volume) => pass.sample(volume.sums).sample(volume.far_sky),
            None => pass,
        };
        Plan {
            pass: pass.write(colors).add(),
            size,
            depth,
            colors,
            volume,
        }
    }

    /// Records `plan`'s passes as the frame's next. `clip_from_world` includes antialiasing's
    /// offset; `unjittered` doesn't. `data` is the frame's data, uploaded at `data_at`, which the
    /// fog and sky shaders read.
    ///
    /// Returns the address of the frame's data for what blends after: with the volume's sums, if
    /// it has a volume.
    pub(crate) fn record(
        &self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        clip_from_world: Mat4,
        unjittered: Mat4,
        data: &FrameData,
        data_at: u64,
    ) -> Result<u64> {
        if let Some(volume) = &plan.volume {
            let pipelines = self
                .volume
                .as_ref()
                .expect("fog volume pipelines prepared before frame");
            let [across, down, deep] = volume.volumed.froxels;
            let Volumed {
                history,
                jitter,
                around,
                air: Air { cover, .. },
                ..
            } = volume.volumed;
            let (last_clip_from_world, last_eye, last_exposure) =
                history.unwrap_or((Mat4::ZERO, Vec3::ZERO, data.exposure));
            // A frame may plan for probes that no light reaches yet.
            let air = (volume.air).filter(|_| data.probes.irradiance != 0);
            let unlit = VolumePush {
                frame: data_at,
                volume: 0,
                size: [across, down],
                light: 0,
                sums: 0,
                history: 0,
                far_sky: 0,
                far_sky_history: 0,
                air: 0,
                depth: 0,
                unused: 0,
                view: plan.size,
            };
            let world_from_clip = unjittered.inverse();
            if let Some((air_pass, air)) = air {
                let mut pass = frame.compute(air_pass);
                let lit = VolumeFrame {
                    world_from_clip,
                    ..VolumeFrame::default()
                };
                let push = VolumePush {
                    volume: pass.upload(bytemuck::bytes_of(&lit))?.address(),
                    air: pass.storage(air, 0),
                    depth: pass.sampled(plan.depth),
                    ..unlit
                };
                pass.set_pipeline(&pipelines.volume_air);
                pass.push_constants(bytemuck::bytes_of(&push));
                // A group takes a column of cells.
                pass.dispatch([across.div_ceil(CELL), down.div_ceil(CELL), 1]);
            }
            let mut pass = frame.compute(volume.light_pass);
            let lit = VolumeFrame {
                world_from_clip,
                last_clip_from_world,
                last_eye,
                blend: BLEND,
                jitter,
                turn: around,
                cover: match (cover, volume.cover) {
                    (Some(cover), Some(image)) => cover.data(pass.sampled(image)),
                    _ => CoverData::default(),
                },
                rescale: rescale(data.exposure, last_exposure),
                unused: [0; 3],
            };
            let push = VolumePush {
                volume: pass.upload(bytemuck::bytes_of(&lit))?.address(),
                light: pass.storage(volume.light, 0),
                history: volume.last.map_or(0, |last| pass.sampled(last)),
                far_sky: pass.storage(volume.far_sky, 0),
                far_sky_history: volume.far_sky_last.map_or(0, |last| pass.sampled(last)),
                air: air.map_or(0, |(_, air)| pass.sampled(air)),
                ..unlit
            };
            pass.set_pipeline(&pipelines.volume_light);
            pass.push_constants(bytemuck::bytes_of(&push));
            // `light_main`'s workgroups are 4 froxels each way.
            pass.dispatch([across.div_ceil(4), down.div_ceil(4), deep.div_ceil(4)]);
            drop(pass);
            let mut pass = frame.compute(volume.sum_pass);
            let push = VolumePush {
                light: pass.sampled(volume.light),
                sums: pass.storage(volume.sums, 0),
                ..unlit
            };
            pass.set_pipeline(&pipelines.volume_sums);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch([across.div_ceil(GROUP), down.div_ceil(GROUP), 1]);
        }
        let mut pass = frame.compute(plan.pass);
        let fogged = match &plan.volume {
            Some(volume) => {
                let summed = FrameData {
                    fog: data
                        .fog
                        .summed(pass.sampled(volume.sums), pass.sampled(volume.far_sky)),
                    ..*data
                };
                pass.upload(bytemuck::bytes_of(&summed))?.address()
            }
            None => data_at,
        };
        let push = FogPush {
            world_from_clip: clip_from_world.inverse(),
            frame: fogged,
            size: plan.size,
            depth: pass.sampled(plan.depth),
            target: pass.storage(plan.colors, 0),
        };
        let fog = self
            .fog
            .as_ref()
            .expect("fog pipeline prepared before frame");
        pass.set_pipeline(fog);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
        Ok(fogged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RenderLightKind;

    fn directional(direction: Vec3, color: Vec3) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction,
            color,
            range: None,
            shadow_distance: None,
            size: 0.0,
        }
    }

    /// Fog that doesn't show fogs nothing. Each light is multiplied by the exposure. At least what
    /// the opacity leaves comes through. The sun's share scales the sun only outside a volume.
    #[test]
    fn fog_takes_its_light_from_the_sky_or_its_own_and_the_brightest_sun() {
        let lights = [
            directional(Vec3::NEG_Y, Vec3::splat(2.0)),
            RenderLight {
                kind: RenderLightKind::Point,
                ..directional(Vec3::NEG_Y, Vec3::splat(100.0))
            },
            directional(Vec3::new(0.0, 0.0, -3.0), Vec3::new(1.0, 4.0, 1.0)),
            directional(Vec3::ZERO, Vec3::splat(100.0)),
            directional(Vec3::X, Vec3::new(1.0, 4.0, 1.0)),
        ];
        let fog = Fog {
            color: Vec3::new(1.0, 0.5, 0.25),
            luminance: 100.0,
            sun: 0.5,
            opacity: 0.75,
            ..Fog::default()
        };
        assert_eq!(
            FogData::new(None, None, sun_light(&lights), 1.0, None),
            FogData::default()
        );
        let thin = Fog {
            density: 0.0,
            ..fog
        };
        assert_eq!(
            FogData::new(Some(thin), None, sun_light(&lights), 1.0, None),
            FogData::default()
        );
        let unlit = FogData::new(Some(fog), None, sun_light(&lights), 0.5, None);
        assert_eq!(unlit.ambient, Vec3::new(50.0, 25.0, 12.5));
        // The first of the two equally bright. The point light and the one of no way are skipped.
        assert_eq!(unlit.to_sun, Vec3::Z);
        assert_eq!(unlit.sun, Vec3::new(0.5, 1.0, 0.125));
        assert_eq!(unlit.sun_share, 0.5);
        assert_eq!(unlit.least, 0.25);
        let lit = FogData::new(Some(fog), Some(8.0), None, 0.5, None);
        assert_eq!(lit.ambient, Vec3::new(4.0, 2.0, 1.0));
        assert_eq!(lit.sun, Vec3::ZERO);
        let sharp = Fog {
            anisotropy: 2.0,
            ..fog
        };
        assert_eq!(
            FogData::new(Some(sharp), None, None, 1.0, None).anisotropy,
            MOST_ANISOTROPIC
        );
    }

    /// Fog that shows, with a volume, fogs through one under a perspective. Its slices reach the
    /// volume, and the volume's slot comes only with the pass that samples it.
    #[test]
    fn fog_with_a_volume_reaches_it_in_slices() {
        let fog = Fog::default();
        assert!(volumed(Some(fog), true));
        assert!(!volumed(Some(fog), false), "orthographic");
        assert!(!volumed(None, true));
        let none = Fog { volume: 0.0, ..fog };
        assert!(!volumed(Some(none), true));
        let thin = Fog {
            density: 0.0,
            ..fog
        };
        assert!(!volumed(Some(thin), true));
        let at = Mat4::from_translation(Vec3::X);
        let data = FogData::new(Some(fog), None, None, 1.0, Some(at));
        assert_eq!((data.clip_from_world, data.reach, data.sums), (at, 64.0, 0));
        // The last slice's far side is the reach: `volume_distance` of 1 in `shaders/fog.slang`.
        let far = data.near * libm::exp2f(1.0 / data.depth_scale) - data.near;
        assert!((far - 64.0).abs() < 1e-3, "{far}");
        let summed = data.summed(7, 11);
        assert_eq!((summed.sums, summed.far_sky), (7, 11));
        let closed = FogData::new(Some(fog), None, None, 1.0, None);
        assert_eq!((closed.reach, closed.depth_scale), (0.0, 0.0));
    }

    /// Its light would turn the view black.
    #[test]
    fn fog_with_a_number_that_isnt_finite_names_it_and_fogs_nothing() {
        let finite = Fog::default();
        assert_eq!(finite.non_finite(), None);
        let broken = [
            (
                Fog {
                    density: f32::INFINITY,
                    ..finite
                },
                "density",
            ),
            (
                Fog {
                    falloff: f32::NAN,
                    ..finite
                },
                "falloff",
            ),
            (
                Fog {
                    height: f32::NEG_INFINITY,
                    ..finite
                },
                "height",
            ),
            (
                Fog {
                    start: f32::NAN,
                    ..finite
                },
                "start",
            ),
            (
                Fog {
                    opacity: f32::NAN,
                    ..finite
                },
                "opacity",
            ),
            (
                Fog {
                    color: Vec3::new(1.0, f32::NAN, 1.0),
                    ..finite
                },
                "color.y",
            ),
            (
                Fog {
                    luminance: f32::INFINITY,
                    ..finite
                },
                "luminance",
            ),
            (
                Fog {
                    sun: f32::NAN,
                    ..finite
                },
                "sun",
            ),
            (
                Fog {
                    anisotropy: f32::NAN,
                    ..finite
                },
                "anisotropy",
            ),
            (
                Fog {
                    volume: f32::INFINITY,
                    ..finite
                },
                "volume",
            ),
        ];
        for (fog, name) in broken {
            assert_eq!(fog.non_finite(), Some(name), "{fog:?}");
            assert!(!fog.shows(), "{fog:?} shows");
            assert_eq!(
                FogData::new(Some(fog), None, None, 1.0, None),
                FogData::default(),
                "{fog:?}"
            );
        }
    }

    /// A volume's places and sky turns repeat every 8 lit frames, matching antialiasing's offsets.
    ///
    /// Within those 8 frames, every frame takes a distinct place and sky turn.
    #[test]
    fn a_volumes_places_repeat_with_antialiasings_offsets() {
        const CYCLE: usize = 8;
        let size = [96, 64];
        let mut volume = Volume::default();
        let places: Vec<(Vec3, f32)> = (0..2 * CYCLE)
            .map(|frame| {
                let volumed = volume.volumed(0, frame as u64, size, 64.0, false, Air::default());
                volume.lit(frame as u64, size, 64.0, Mat4::IDENTITY, Vec3::ZERO, 1.0);
                (volumed.jitter, volumed.around)
            })
            .collect();
        for i in 0..CYCLE {
            assert_eq!(
                places[i],
                places[i + CYCLE],
                "frame {i} and frame {} don't match",
                i + CYCLE
            );
            for j in i + 1..CYCLE {
                assert_ne!(
                    places[i].0, places[j].0,
                    "frames {i} and {j} share a jitter"
                );
                assert_ne!(
                    places[i].1, places[j].1,
                    "frames {i} and {j} share a sky turn"
                );
            }
        }
    }

    #[test]
    fn prev_targets_tracks_previous_frames_sums_and_far_sky_parity() {
        let mut volume = Volume::default();
        let size = [96, 64];
        let first = 10;
        let f0 = volume.volumed(first, 1, size, 64.0, false, Air::default());
        let written_f0 = first + 3 + f0.turn;
        volume.lit(1, size, 64.0, Mat4::IDENTITY, Vec3::ZERO, 1.0);
        let f1 = volume.volumed(first, 2, size, 64.0, false, Air::default());
        assert_eq!(f1.prev_targets(), (first + 2, written_f0));
        let written_f1 = first + 3 + f1.turn;
        assert_ne!(written_f0, written_f1);
        volume.lit(2, size, 64.0, Mat4::IDENTITY, Vec3::ZERO, 1.0);
        let f2 = volume.volumed(first, 3, size, 64.0, false, Air::default());
        assert_eq!(f2.prev_targets(), (first + 2, written_f1));
    }
}
