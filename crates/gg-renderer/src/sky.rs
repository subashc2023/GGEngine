//! The sky: an equirectangular image of the world around, shown behind it and lighting it.
//!
//! Compute passes prefilter it in the first frame that shows an image:
//!
//! - into an unturned cube, each level averaging the one before, which the view's taps of its
//!   specular light sample under TAA (`shaders/shading.slang`'s `sky_lobe`);
//! - from that, Lambert's diffuse light, and GGX's specular at each step of roughness;
//! - once, the split sum's table.
//!
//! Rotating an image sky reuses those cubes and turns world lookup vectors at shade time. Its sun
//! lights once, as [`SkyImage`] says. The [`atmosphere`]'s sky is prefiltered the same way, from a
//! cube its sky table makes without the sun's disk.

use std::mem::offset_of;
use std::sync::Arc;
use std::thread;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Quat, Vec2, Vec3, libm, to_degrees};
use gg_core::{Result, label};
use gg_gpu::{
    Blend, BufferId, ComputePipeline, Device, Format, Frame, Graph, GraphicsDesc, ImageId, Pass,
    PassId, Pipeline, StorageImage, Target,
};
use tracing::{info, warn};

use crate::atmosphere::{self, Lit};
use crate::{RenderLight, RenderLightKind, Texture, Viewpoint, codes, parallel, taa};

pub(crate) static PREFILTER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/prefilter.spv"));
static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sky.spv"));

/// The cube's most and fewest texels a side.
///
/// The cube takes a quarter of the sky's width, rounded up to a power of two: about the image's
/// texels across, round its middle. The view draws the sky from its image, so the cube is for
/// prefiltering and for the view's taps of the sky's specular light under TAA. It's capped at 512
/// (about 17 MB).
const MOST_CUBE: u32 = 512;
const LEAST_CUBE: u32 = 8;

/// The cube's most levels: its full chain at [`MOST_CUBE`].
const CUBE_LEVELS: u32 = MOST_CUBE.ilog2() + 1;

// A plan holds a pass per level of a cube up to `MOST_CUBE`'s, so the atmosphere's cube must fit.
const _: () = assert!(atmosphere::CUBE <= MOST_CUBE);

/// The specular light's texels a side at its first level, roughness 0: the cube's side, clamped
/// between [`MIN_SPECULAR`] and [`MOST_SPECULAR`]. Its last level, roughness 1, has
/// [`LEAST_SPECULAR`], so even low-resolution skies get at least 5 roughness levels.
const MOST_SPECULAR: u32 = 256;
const MIN_SPECULAR: u32 = 128;
const LEAST_SPECULAR: u32 = 8;

/// Texels a side of the diffuse light's cube and of the split sum's table.
const IRRADIANCE: u32 = 32;
const TABLE: u32 = 128;

/// Samples per texel of an image sky's specular light and table. The atmosphere's specular light
/// takes [`atmosphere::SAMPLES`]. The diffuse light sums texels instead (`prefilter.slang`'s
/// `irradiance_main`).
const SPECULAR_SAMPLES: u32 = 512;
const TABLE_SAMPLES: u32 = 512;

/// Threads across and down per workgroup: `prefilter.slang`'s `numthreads`.
const GROUP: u32 = 8;

/// Threads per workgroup of the sun's search, the most scan workgroups dispatched, and bytes per
/// workgroup partial (`[most_bits, most_at, whole_bits, 0]`): `SUN_GROUP` in
/// `shaders/prefilter.slang`.
const SUN_GROUP: u64 = 256;
const SUN_SCAN_GROUPS: u64 = 256;
const SUN_PARTIAL_BYTES: u64 = 16;

/// Cosine and sine of `rotation` about +Y, for turning world directions into the unturned sky cube.
pub(crate) fn turn_vec(rotation: f32) -> [f32; 2] {
    if rotation == 0.0 {
        [1.0, 0.0]
    } else {
        [libm::cosf(rotation), libm::sinf(rotation)]
    }
}

/// The buffer an image sky's prefiltering finds its sun into, and its size: 12 32-bit words in
/// `shaders/prefilter.slang`.
const SUN: &str = "sky sun";
const SUN_BYTES: u64 = 48;

/// An image sky's sun as its prefiltering found it: what it adds over the sky round it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Found {
    /// A unit vector toward it.
    pub(crate) way: Vec3,
    /// Its illuminance facing it, in the sky's units: lux over the sky's luminance.
    pub(crate) color: Vec3,
}

impl Found {
    /// The directional light it lights by under a sky whose texel of 1 stands for `luminance`. The
    /// light casts shadows `shadow_distance` ahead, if given.
    pub(crate) fn light(&self, luminance: f32, shadow_distance: Option<f32>) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: -self.way,
            color: self.color * luminance,
            range: None,
            shadow_distance,
        }
    }

    /// The sun as `source` shows it: turned by an image sky's rotation.
    fn turned(self, source: &Source) -> Found {
        let Source::Image { sky, .. } = source else {
            return self;
        };
        let way = Quat::from_rotation_y(sky.rotation) * self.way;
        Found { way, ..self }
    }
}

/// A readback of an image sky's sun, `Sun` in `shaders/prefilter.slang`.
///
/// `Some(None)` for a sky without a sun, or a sun of no light or not finite. `None` for no
/// readback.
fn found(read: &[u8]) -> Option<Option<Found>> {
    let (words, _) = read.as_chunks::<4>();
    let words: &[[u8; 4]; 12] = words.first_chunk()?;
    let float = |i: usize| f32::from_ne_bytes(words[i]);
    let vector = |i: usize| Vec3::new(float(i), float(i + 1), float(i + 2));
    let found = u32::from_ne_bytes(words[3]) != 0;
    let (way, color) = (vector(4).try_normalize(), vector(8));
    let lights = color.is_finite() && color.cmpgt(Vec3::ZERO).any();
    Some(
        way.filter(|_| found && lights)
            .map(|way| Found { way, color }),
    )
}

/// Logs an image sky's sun as read back, under a sky whose texel of 1 stands for `luminance`.
///
/// It logs the sun's illuminance and how high it is, or that the sky has none. It warns of the
/// directional lights among `lights` the sun lights in place of, by the brightest's angle from the
/// sun and its illuminance.
pub(crate) fn report(sun: Option<Found>, luminance: f32, lights: &[RenderLight]) {
    let lux = |color: Vec3| color.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let Some(sun) = sun else {
        info!(
            code = codes::RENDERER_SKY_SUN.as_str(),
            found = false,
            "the image sky has no sun, so it lights by all of itself"
        );
        return;
    };
    let sky_lux = lux(sun.color) * luminance;
    let elevation = to_degrees(libm::asinf(sun.way.y.clamp(-1.0, 1.0)));
    info!(
        code = codes::RENDERER_SKY_SUN.as_str(),
        found = true,
        lux = sky_lux,
        elevation,
        "the image sky's sun lights as a light"
    );
    let shines = |light: &&RenderLight| {
        light.kind == RenderLightKind::Directional
            && light.color.cmpgt(Vec3::ZERO).any()
            && light.direction.try_normalize().is_some()
    };
    let given_way = lights.iter().filter(shines).count();
    let brightest =
        (lights.iter().filter(shines)).max_by(|a, b| lux(a.color).total_cmp(&lux(b.color)));
    if let Some(light) = brightest {
        let toward = -light.direction.normalize();
        let off = to_degrees(libm::acosf(toward.dot(sun.way).clamp(-1.0, 1.0)));
        warn!(
            code = codes::RENDERER_SKY_SUN_REPLACES.as_str(),
            lights = given_way,
            off,
            lux = lux(light.color),
            sky_lux,
            "directional lights under an image sky give way to its sun"
        );
    }
}

/// The sky a frame shows, as [`RenderData::sky`](crate::RenderData::sky) gives it.
///
/// Its sun lights once, as a light. The sun is what's past the median of the sky 6° to 12° round
/// its brightest texel, within 4° of that texel. There's a sun if that texel is at least 100 times
/// the median, and what's past it is at least a tenth of the sky's light. So the brightest star of
/// a starry sky isn't one, nor a lamp in a bright room. The sky's light leaves the sun out. The sun
/// lights in place of the frame's directional lights, casting shadows as far as the brightest of
/// them would. It does so from the fourth frame showing the image, and until then the directional
/// lights light. A sky without a sun, such as an overcast one, lights by all of itself. Paths
/// traced take the sun from the image with the rest of the sky instead, as Cycles does, and leave
/// the light out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyImage {
    /// Its equirectangular image of the world around.
    ///
    /// The center column is toward +X, a quarter across toward -Z, three quarters toward +Z, and
    /// the top row straight up. Khronos's glTF Sample Renderer and three.js map one the same way.
    /// It's a color texture, of high dynamic range if [`Texels::Hdr`](crate::Texels::Hdr) or
    /// [`Texels::Bc6h`](crate::Texels::Bc6h). The view shows and lights by it as its slot shows it,
    /// not while the slot shows a stand-in.
    pub texture: Texture,
    /// The luminance in cd/m² a texel of 1 stands for. The image's colors are multiplied by it
    /// before exposure, like lit shading multiplies light in lux and candela.
    pub luminance: f32,
    /// How far the image is turned about +Y, in radians, counterclockwise seen from above (+X
    /// toward -Z). Its sun turns with it; rotating an image sky reuses its unturned prefiltered
    /// cubes and rotates lookups at shade time.
    pub rotation: f32,
}

impl SkyImage {
    /// The name of the first field that's a NaN or an infinity, if any.
    ///
    /// Such a sky would show and light black, and prefilter again every frame, so it shows as none.
    pub fn non_finite(&self) -> Option<&'static str> {
        let numbers = [("luminance", self.luminance), ("rotation", self.rotation)];
        (numbers.into_iter()).find_map(|(name, number)| (!number.is_finite()).then_some(name))
    }
}

/// What a frame prefilters the sky's light from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Source {
    /// An image sky, with its texture shown for the `shown`th time, `size` texels across and down.
    Image {
        sky: SkyImage,
        size: [u32; 2],
        shown: u64,
    },
    /// The atmosphere, as the frame lights and sees it.
    Atmosphere(Lit),
}

impl Source {
    /// Whether light prefiltered from `held` stands for this: the same showing of the same image,
    /// at any rotation, or an atmosphere [near](Lit::near) it.
    fn held_by(&self, held: &Source) -> bool {
        match (self, held) {
            (Source::Image { .. }, Source::Image { .. }) => self.showing() == held.showing(),
            (Source::Atmosphere(lit), Source::Atmosphere(was)) => lit.near(was),
            _ => false,
        }
    }

    /// An image sky's texture and how many times its slot has changed image. Its sun is found from
    /// these, at any turn. `None` for the atmosphere.
    fn showing(&self) -> Option<(u32, u64)> {
        match self {
            Source::Image { sky, shown, .. } => Some((sky.texture.index, *shown)),
            Source::Atmosphere(_) => None,
        }
    }

    /// How far the sky is turned about +Y: an image sky's [`SkyImage::rotation`], 0 for the
    /// atmosphere.
    pub(crate) fn turn(&self) -> f32 {
        match self {
            Source::Image { sky, .. } => sky.rotation,
            Source::Atmosphere(_) => 0.0,
        }
    }

    /// The sky texture the view shows: an image sky's, or 0 for the atmosphere, because the view
    /// draws the atmosphere otherwise.
    fn texture(&self) -> u32 {
        match self {
            Source::Image { sky, .. } => sky.texture.index,
            Source::Atmosphere(_) => 0,
        }
    }
}

/// The sky's part of the frame's data: `Frame`'s fields from `sky` on in `shaders/mesh.slang`,
/// field for field. All 0 in a frame without a sky.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct SkyData {
    pub(crate) sky: u32,
    /// The slots of the diffuse and specular light's cubes.
    pub(crate) irradiance: u32,
    pub(crate) specular: u32,
    /// 0 for a frame without a sky.
    pub(crate) specular_levels: u32,
    /// The split sum table's slot.
    pub(crate) brdf: u32,
    /// Like [`SkyImage::luminance`].
    pub(crate) luminance: f32,
}

const _: () = {
    assert!(size_of::<SkyData>() == 24);
    assert!(offset_of!(SkyData, sky) == 0);
    assert!(offset_of!(SkyData, irradiance) == 4);
    assert!(offset_of!(SkyData, specular) == 8);
    assert!(offset_of!(SkyData, specular_levels) == 12);
    assert!(offset_of!(SkyData, brdf) == 16);
    assert!(offset_of!(SkyData, luminance) == 20);
};

/// The sky's light the view's pass shades by: [`SkyData`], the radiance cube's slot and side, and
/// the image sky's rotation cosine and sine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SkyLit {
    pub(crate) data: SkyData,
    pub(crate) radiance: [u32; 2],
    pub(crate) turn: [f32; 2],
}

impl Default for SkyLit {
    fn default() -> Self {
        Self {
            data: SkyData::default(),
            radiance: [0; 2],
            turn: [1.0, 0.0],
        }
    }
}

/// `Push` in `shaders/prefilter.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct PrefilterPush {
    sun: u64,
    partials: u64,
    source_size: [u32; 2],
    source: u32,
    target: u32,
    size: u32,
    roughness: f32,
    samples: u32,
    groups: u32,
}

const _: () = {
    assert!(size_of::<PrefilterPush>() <= 128);
    assert!(size_of::<PrefilterPush>() == 48);
    assert!(offset_of!(PrefilterPush, sun) == 0);
    assert!(offset_of!(PrefilterPush, partials) == 8);
    assert!(offset_of!(PrefilterPush, source_size) == 16);
    assert!(offset_of!(PrefilterPush, source) == 24);
    assert!(offset_of!(PrefilterPush, target) == 28);
    assert!(offset_of!(PrefilterPush, size) == 32);
    assert!(offset_of!(PrefilterPush, roughness) == 36);
    assert!(offset_of!(PrefilterPush, samples) == 40);
    assert!(offset_of!(PrefilterPush, groups) == 44);
};

/// `Push` in `shaders/sky.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct DrawPush {
    world_from_clip: gg_core::math::Mat4,
    sky: u32,
    scale: f32,
}

const _: () = {
    assert!(size_of::<DrawPush>() <= 128);
    assert!(size_of::<DrawPush>() == 72);
    assert!(offset_of!(DrawPush, world_from_clip) == 0);
    assert!(offset_of!(DrawPush, sky) == 64);
    assert!(offset_of!(DrawPush, scale) == 68);
};

/// The pipelines that prefilter the sky and draw it behind the world.
pub(crate) struct SkyPass {
    sun_scan: ComputePipeline,
    sun_reduce: ComputePipeline,
    cube: ComputePipeline,
    downsample: ComputePipeline,
    irradiance: ComputePipeline,
    specular: ComputePipeline,
    table: ComputePipeline,
    draw: Pipeline,
}

impl SkyPass {
    /// Makes the pipelines, each on a thread of its own: [`parallel`] says why.
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let _zone = gg_core::zone!();
        thread::scope(|scope| {
            let compute = |name, entry| {
                parallel::make(scope, move || {
                    ComputePipeline::new(device, name, PREFILTER, entry)
                })
            };
            let sun_scan = compute("sky sun scan", c"sun_scan_main");
            let sun_reduce = compute("sky sun reduce", c"sun_reduce_main");
            let cube = compute("sky cube", c"cube_main");
            let downsample = compute("sky levels", c"downsample_main");
            let irradiance = compute("sky irradiance", c"irradiance_main");
            let specular = compute("sky specular", c"specular_main");
            let table = compute("split sum", c"brdf_main");
            let draw = parallel::make(scope, || {
                Pipeline::graphics(
                    device,
                    &GraphicsDesc {
                        ids_write: true,
                        // Drawn first, at depth 0, which the cleared depth passes. It writes no
                        // depth or motion.
                        ..GraphicsDesc::new(
                            "sky",
                            SPIRV,
                            c"fragment_main",
                            Format::HDR.with_ids().with_motion().with_depth(),
                            Blend::Opaque,
                        )
                    },
                )
            });
            Ok(Self {
                sun_scan: sun_scan.made()?,
                sun_reduce: sun_reduce.made()?,
                cube: cube.made()?,
                downsample: downsample.made()?,
                irradiance: irradiance.made()?,
                specular: specular.made()?,
                table: table.made()?,
                draw: draw.made()?,
            })
        })
    }

    /// Records `plan`'s passes that find an image sky's sun, read it back, and turn the sky into
    /// the cube's first level. They're the next passes of `frame`'s graph.
    ///
    /// # Errors
    ///
    /// - The frames' readback buffer can't be made, as [`Frame::read_back`] says.
    ///
    /// # Panics
    ///
    /// - The plan's sky isn't an image.
    pub(crate) fn image_to_cube(&self, frame: &mut Frame<'_>, plan: &Plan) -> Result<()> {
        let (Source::Image { sky, .. }, Some(sun)) = (plan.source, plan.sun) else {
            panic!("an image sky is turned into a cube, and the plan's isn't one");
        };
        let mut pass = frame.compute(sun.scan);
        pass.set_pipeline(&self.sun_scan);
        let push = PrefilterPush {
            sun: 0,
            partials: pass.address(sun.partials),
            source_size: [0; 2],
            source: sky.texture.index,
            target: 0,
            size: 0,
            roughness: 0.0,
            samples: 0,
            groups: sun.groups,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([sun.groups, 1, 1]);
        drop(pass);
        let mut pass = frame.compute(sun.reduce);
        pass.set_pipeline(&self.sun_reduce);
        let push = PrefilterPush {
            sun: pass.address(sun.sun),
            partials: pass.address(sun.partials),
            source_size: [0; 2],
            source: sky.texture.index,
            target: 0,
            size: 0,
            roughness: 0.0,
            samples: 0,
            groups: sun.groups,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([1, 1, 1]);
        drop(pass);
        frame.read_back(sun.read)?;
        let face = plan.cube_face;
        let mut pass = frame.compute(plan.to_cube);
        pass.set_pipeline(&self.cube);
        let push = PrefilterPush {
            sun: pass.address(sun.sun),
            partials: 0,
            source_size: [0; 2],
            source: sky.texture.index,
            target: pass.storage(plan.images[0], 0),
            size: face,
            roughness: 0.0,
            samples: 0,
            groups: 0,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([face.div_ceil(GROUP), face.div_ceil(GROUP), 6]);
        Ok(())
    }

    /// Records `plan`'s passes after the cube's first level, which prefilter the cube into the
    /// plan's light images. They're the next passes of `frame`'s graph.
    pub(crate) fn prefilter(&self, frame: &mut Frame<'_>, plan: &Plan) {
        let groups = |side: u32, layers: u32| [side.div_ceil(GROUP), side.div_ceil(GROUP), layers];
        let [cube, specular, irradiance, table] = plan.images;
        let face = plan.cube_face;
        for (level, &levels) in (1..).zip(plan.levels.iter().flatten()) {
            let mut pass = frame.compute(levels);
            pass.set_pipeline(&self.downsample);
            let size = face >> level;
            let push = PrefilterPush {
                sun: 0,
                partials: 0,
                source_size: [face; 2],
                source: pass.storage(cube, level - 1),
                target: pass.storage(cube, level),
                size,
                roughness: 0.0,
                samples: 0,
                groups: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(size, 6));
        }
        let mut pass = frame.compute(plan.light);
        let sampled = pass.sampled(cube);
        pass.set_pipeline(&self.specular);
        let last = plan.specular_levels - 1;
        for level in 0..plan.specular_levels {
            let size = plan.specular_face >> level;
            // A step of roughness each, from 0 at the first to 1 at the last.
            let roughness = if last == 0 {
                0.0
            } else {
                level as f32 / last as f32
            };
            let push = PrefilterPush {
                sun: 0,
                partials: 0,
                source_size: [face; 2],
                source: sampled,
                target: pass.storage(specular, level),
                size,
                roughness,
                samples: plan.samples,
                groups: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(size, 6));
        }
        pass.set_pipeline(&self.irradiance);
        let push = PrefilterPush {
            sun: 0,
            partials: 0,
            source_size: [face; 2],
            source: sampled,
            target: pass.storage(irradiance, 0),
            size: IRRADIANCE,
            roughness: 0.0,
            samples: 0,
            groups: 0,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(IRRADIANCE, 6));
        drop(pass);
        if let Some(written) = plan.table {
            let mut pass = frame.compute(written);
            pass.set_pipeline(&self.table);
            let push = PrefilterPush {
                sun: 0,
                partials: 0,
                source_size: [0; 2],
                source: 0,
                target: pass.storage(table, 0),
                size: TABLE,
                roughness: 0.0,
                samples: TABLE_SAMPLES,
                groups: 0,
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(TABLE, 1));
        }
    }

    /// Draws `sky` behind everything the pass draws after it, over the whole target.
    ///
    /// Its colors are multiplied by its luminance and `exposure`'s light scale. It's seen from
    /// `viewpoint` at `aspect` (width over height), offset by antialiasing's `jitter` in normalized
    /// coordinates.
    ///
    /// # Panics
    ///
    /// - The pass isn't into an image of [`Format::HDR`] with IDs, motion and a depth image.
    pub(crate) fn draw(
        &self,
        pass: &mut Pass<'_, '_>,
        viewpoint: &Viewpoint,
        aspect: f32,
        jitter: Vec2,
        sky: &SkyImage,
        exposure: f32,
    ) {
        pass.begin_label(c"sky");
        pass.set_pipeline(&self.draw);
        let push = DrawPush {
            // Back from where the offset drew each pixel's way, then from the world's ways to the
            // image's.
            world_from_clip: Mat4::from_rotation_y(-sky.rotation)
                * viewpoint.ways_from_clip(aspect)
                * taa::jitter(-jitter),
            sky: sky.texture.index,
            scale: sky.luminance * exposure,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
        pass.end_label();
    }
}

/// Buffers and passes that find an image sky's sun in two compute stages and read it back.
#[derive(Clone, Copy)]
struct SunPlan {
    partials: BufferId,
    sun: BufferId,
    scan: PassId,
    reduce: PassId,
    read: PassId,
    groups: u32,
}

/// What a frame that prefilters the sky runs, as [`SkyLight::plan`] adds it to the graph.
pub(crate) struct Plan {
    source: Source,
    cube_face: u32,
    /// Samples per texel of the specular light.
    samples: u32,
    specular_face: u32,
    specular_levels: u32,
    /// The cube, the specular light, the diffuse light and the table, among the frame's targets.
    images: [ImageId; 4],
    /// For an image sky, the scan/reduce sun search and readback.
    sun: Option<SunPlan>,
    to_cube: PassId,
    /// A pass per level after the cube's first, as many as the cube has. So a frame that
    /// prefilters again, as the atmosphere's sun turns, allocates nothing.
    levels: [Option<PassId>; CUBE_LEVELS as usize - 1],
    /// The light from all around.
    light: PassId,
    /// The table, in the first frame that prefilters.
    table: Option<PassId>,
}

impl Plan {
    /// The images the view's pass samples to light by: the specular light, the diffuse light, the
    /// table and the cube.
    pub(crate) fn sampled(&self) -> [ImageId; 4] {
        let [cube, specular, irradiance, table] = self.images;
        [specular, irradiance, table, cube]
    }

    /// The sky's part of the frame's data for a frame that prefilters as planned. `sampled` gives
    /// the light's sampled indices. A texel of 1 stands for `luminance`.
    pub(crate) fn data(&self, sampled: impl Fn(ImageId) -> u32, luminance: f32) -> SkyLit {
        let [specular, irradiance, table, cube] = self.sampled();
        SkyLit {
            data: SkyData {
                sky: self.source.texture(),
                irradiance: sampled(irradiance),
                specular: sampled(specular),
                specular_levels: self.specular_levels,
                brdf: sampled(table),
                luminance,
            },
            radiance: [sampled(cube), self.cube_face],
            turn: turn_vec(self.source.turn()),
        }
    }

    /// The pass that makes the cube's first level, the cube, and its side.
    pub(crate) fn to_cube(&self) -> (PassId, ImageId, u32) {
        (self.to_cube, self.images[0], self.cube_face)
    }
}

/// Frame targets a [`SkyLight`] takes, from [`SkyLight::plan`]'s `first`.
pub(crate) const TARGETS: usize = 4;

/// The sky's prefiltered light, in storage images.
///
/// Prefiltering frames write the images as targets, and later frames sample them. They're the cube,
/// the light from all around, and the split sum's table, made once.
#[derive(Default)]
pub(crate) struct SkyLight {
    cube: Option<StorageImage>,
    specular: Option<StorageImage>,
    irradiance: Option<StorageImage>,
    table: Option<StorageImage>,
    tabled: bool,
    /// What the light was prefiltered from, once a frame has prefiltered it.
    from: Option<Source>,
}

impl SkyLight {
    /// Drops the sky's prefiltered images when no sky is shown, keeping the sky-independent split
    /// sum table.
    pub(crate) fn forget(&mut self) {
        self.cube = None;
        self.specular = None;
        self.irradiance = None;
        self.from = None;
    }

    /// Whether the light holds what `source` stands for, as [`Source::held_by`] says.
    pub(crate) fn holds(&self, source: &Source) -> bool {
        (self.from.as_ref()).is_some_and(|held| source.held_by(held))
    }

    /// The sky's part of the frame's data for a frame that doesn't prefilter `source`. A texel of 1
    /// stands for `luminance`. `None` unless the light holds `source` and is left to sample.
    pub(crate) fn data(&self, source: &Source, luminance: f32) -> Option<SkyLit> {
        if !self.holds(source) {
            return None;
        }
        let specular = self.specular.as_ref()?;
        // Without the cube, the view's shading takes the split sum.
        let radiance = (self.cube.as_ref())
            .and_then(|cube| Some([cube.sampled()?, cube.size()[0]]))
            .unwrap_or_default();
        Some(SkyLit {
            data: SkyData {
                sky: source.texture(),
                irradiance: self.irradiance.as_ref()?.sampled()?,
                specular: specular.sampled()?,
                specular_levels: specular.levels(),
                brdf: self.table.as_ref()?.sampled()?,
                luminance,
            },
            radiance,
            turn: turn_vec(source.turn()),
        })
    }

    /// Makes what a frame needs to prefilter `source`, and adds the passes to `graph`.
    ///
    /// For an image sky, the first passes find its sun into a buffer the cube's first level reads,
    /// and its readback comes next. The passes' images are the frame's targets from `first` on, in
    /// [`SkyLight::targets`]' order:
    ///
    /// - the cube, sized as [`MOST_CUBE`] says, or [`atmosphere::CUBE`] for the atmosphere, with
    ///   its full chain of levels. Its first level's pass samples `sampled`, if given: the
    ///   atmosphere's sky table;
    /// - the specular light, a level per step of roughness;
    /// - the diffuse light;
    /// - the table, if no frame has written it.
    pub(crate) fn plan(
        &mut self,
        device: &Arc<Device>,
        graph: &mut Graph,
        first: usize,
        source: Source,
        sampled: Option<ImageId>,
    ) -> Result<Plan> {
        let _zone = gg_core::zone!();
        let face = match source {
            Source::Image { size, .. } => (size[0] / 4)
                .max(1)
                .next_power_of_two()
                .clamp(LEAST_CUBE, MOST_CUBE),
            Source::Atmosphere(_) => atmosphere::CUBE,
        };
        let samples = match source {
            Source::Image { .. } => SPECULAR_SAMPLES,
            Source::Atmosphere(_) => atmosphere::SAMPLES,
        };
        let cube_levels = face.ilog2() + 1;
        let specular_face = face.clamp(MIN_SPECULAR, MOST_SPECULAR);
        let specular_levels = (specular_face / LEAST_SPECULAR.min(specular_face)).ilog2() + 1;
        let sides = |image: &Option<StorageImage>| image.as_ref().map(StorageImage::size);
        if sides(&self.cube) != Some([face; 2]) {
            let cube = StorageImage::new(device, [face; 2], cube_levels, true, "sky cube")?;
            self.cube = Some(cube);
        }
        if sides(&self.specular) != Some([specular_face; 2]) {
            let specular = [specular_face; 2];
            let made = StorageImage::new(device, specular, specular_levels, true, "sky specular")?;
            self.specular = Some(made);
            self.from = None;
        }
        if self.irradiance.is_none() {
            let made = StorageImage::new(device, [IRRADIANCE; 2], 1, true, "sky irradiance")?;
            self.irradiance = Some(made);
        }
        if self.table.is_none() {
            let made = StorageImage::new(device, [TABLE; 2], 1, false, "split sum")?;
            self.table = Some(made);
        }
        let images = [0, 1, 2, 3].map(|i| graph.target(first + i));
        let [cube, specular, irradiance, table] = images;
        let sun = match source {
            Source::Image { size, .. } => {
                let texels = u64::from(size[0]) * u64::from(size[1]);
                let groups = texels.div_ceil(SUN_GROUP).clamp(1, SUN_SCAN_GROUPS) as u32;
                let partials =
                    graph.buffer("sky sun partials", u64::from(groups) * SUN_PARTIAL_BYTES);
                let sun = graph.buffer(SUN, SUN_BYTES);
                let scan = graph
                    .compute(label!("sky sun scan"))
                    .write_buffer(partials)
                    .add();
                let reduce = graph
                    .compute(label!("sky sun reduce"))
                    .read_buffer(partials)
                    .write_buffer(sun)
                    .add();
                let read = graph.read_back(label!("read sky sun"), sun);
                Some(SunPlan {
                    partials,
                    sun,
                    scan,
                    reduce,
                    read,
                    groups,
                })
            }
            Source::Atmosphere(_) => None,
        };
        let to_cube = graph.compute(label!("sky cube")).write(cube);
        let to_cube = match sampled {
            Some(image) => to_cube.sample(image),
            None => to_cube,
        };
        let to_cube = match sun {
            Some(SunPlan { sun, .. }) => to_cube.read_buffer(sun),
            None => to_cube,
        }
        .add();
        let levels = std::array::from_fn(|level| {
            let below = level as u32 + 1 < cube_levels;
            below.then(|| graph.compute(label!("sky levels")).write(cube).add())
        });
        let light = (graph.compute(label!("sky light")))
            .sample(cube)
            .write(specular)
            .write(irradiance)
            .add();
        let table = (!self.tabled).then(|| graph.compute(label!("split sum")).write(table).add());
        Ok(Plan {
            source,
            cube_face: face,
            samples,
            specular_face,
            specular_levels,
            images,
            sun,
            to_cube,
            levels,
            light,
            table,
        })
    }

    /// The images a frame that prefilters takes as targets, in [`SkyLight::plan`]'s order: the
    /// cube, the specular light, the diffuse light and the table.
    ///
    /// # Panics
    ///
    /// - No plan has made them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; TARGETS] {
        let made = "a plan makes the sky's images";
        [
            self.cube.as_mut().expect(made),
            self.specular.as_mut().expect(made),
            self.irradiance.as_mut().expect(made),
            self.table.as_mut().expect(made),
        ]
        .map(Target::Storage)
    }

    /// Notes that a frame has prefiltered by `plan`.
    ///
    /// The cube is kept, up to 17 MB for an image sky and a megabyte for the atmosphere: the view's
    /// taps of the sky's specular light sample it, and frames prefilter the atmosphere again from it
    /// as its sun turns.
    pub(crate) fn prefiltered(&mut self, plan: &Plan) {
        self.from = Some(plan.source);
        self.tabled |= plan.table.is_some();
    }
}

/// An image sky's sun, as frames that prefilter the sky find it and read it back two frames later.
///
/// It's kept apart from [`SkyLight`], because a frame holds that struct's images as targets while
/// the readback comes.
#[derive(Default)]
pub(crate) struct SkySun {
    /// The first frame that searched an image sky's showing for its sun, and that sky, until that
    /// frame's readback or a later one's comes.
    finding: Option<(u64, Source)>,
    /// The image sky whose sun last read back, and that sun, if it has one, unturned.
    found: Option<(Source, Option<Found>)>,
}

impl SkySun {
    /// The sun of `source`, an image sky, turned as the sky is, once its readback has come and if
    /// it has one. A turn relights at once by the sun held without searching again.
    pub(crate) fn of(&self, source: &Source) -> Option<Found> {
        let (held, sun) = self.found.as_ref()?;
        let shown = source.showing().is_some() && source.showing() == held.showing();
        Some(sun.filter(|_| shown)?.turned(source))
    }

    /// Notes that frame `number` has prefiltered by `plan`, finding an image sky's sun.
    pub(crate) fn prefiltered(&mut self, plan: &Plan, number: u64) {
        self.searched(plan.source, number);
    }

    /// Notes that frame `number` searched `source` for its sun, if it's an image sky.
    ///
    /// A search of the same showing still to read back stays. The search is of the image unturned,
    /// so every frame since found the same sun. A sky turned every frame then reads its sun back
    /// two frames after it first shows, as a sky held still does.
    fn searched(&mut self, source: Source, number: u64) {
        let showing = source.showing();
        if showing.is_some() && self.finding.is_none_or(|(_, was)| was.showing() != showing) {
            self.finding = Some((number, source));
        }
    }

    /// Takes the sun the frame two before `frame` found and read back, turned as the sky was when
    /// its search began.
    ///
    /// It gives the sun only if that frame found and read it back, as the search or after it, and
    /// that showing of its image hadn't found it already. `Some(None)` for a sky without a sun. A
    /// turned sky searches again, and finds the same sun.
    pub(crate) fn read(&mut self, frame: &Frame<'_>) -> Option<Option<Found>> {
        let (read, bytes) = frame.buffer_read(SUN);
        self.take(read, bytes)
    }

    /// [`SkySun::read`], of what frame `read` read back: `bytes`, none if it didn't search.
    fn take(&mut self, read: u64, bytes: &[u8]) -> Option<Option<Found>> {
        let (number, source) = self.finding?;
        // A frame before the search may have searched another showing. One since searched the
        // same, or `searched` would have begun the search anew.
        if read < number {
            return None;
        }
        let sun = found(bytes)?;
        self.finding = None;
        let again = (self.found)
            .is_some_and(|(held, was)| held.showing() == source.showing() && was == sun);
        self.found = Some((source, sun));
        (!again).then_some(sun.map(|sun| sun.turned(&source)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sun's readback as `sun_main` writes it: whether it was found, its way and its color.
    fn bytes(found: u32, way: [f32; 3], color: [f32; 3]) -> Vec<u8> {
        let mut words = [0u32; 12];
        words[3] = found;
        for i in 0..3 {
            words[4 + i] = way[i].to_bits();
            words[8 + i] = color[i].to_bits();
        }
        words.map(u32::to_ne_bytes).concat()
    }

    /// As `sun_main` writes it: a found sun's way, made a unit vector, and its color. None if not
    /// found, of no light, or of no way.
    #[test]
    fn a_found_sun_reads_back_as_its_way_and_color() {
        let sun = found(&bytes(1, [0.0, 2.0, 0.0], [0.5, 0.4, 0.3]));
        let up = Found {
            way: Vec3::Y,
            color: Vec3::new(0.5, 0.4, 0.3),
        };
        assert_eq!(sun, Some(Some(up)));
        let light = up.light(1000.0, Some(50.0));
        assert_eq!(light.direction, Vec3::NEG_Y);
        assert_eq!(light.color, Vec3::new(500.0, 400.0, 300.0));
        assert_eq!(found(&bytes(0, [0.0, 1.0, 0.0], [1.0; 3])), Some(None));
        assert_eq!(found(&bytes(1, [0.0, 1.0, 0.0], [0.0; 3])), Some(None));
        assert_eq!(found(&bytes(1, [0.0; 3], [1.0; 3])), Some(None));
        assert_eq!(found(&bytes(1, [0.0, 1.0, 0.0], [f32::NAN; 3])), Some(None));
        assert_eq!(found(&[]), None);
    }

    /// A sky turned every frame from its first showing reads its sun back from its first search,
    /// two frames later, and reports it once. The sun then lights turned as the sky is.
    #[test]
    fn a_sky_turned_every_frame_finds_its_sun() {
        let sky = |rotation: f32| Source::Image {
            sky: SkyImage {
                texture: Texture { index: 1 },
                luminance: 1.0,
                rotation,
            },
            size: [64, 32],
            shown: 1,
        };
        let readback = bytes(1, [1.0, 0.0, 0.0], [0.5; 3]);
        let mut sun = SkySun::default();
        let mut reported = Vec::new();
        // Each frame takes what the frame two before read back, then searches the sky turned on.
        for number in 1..=6_u64 {
            let read = number.saturating_sub(2);
            let bytes: &[u8] = if read > 0 { &readback } else { &[] };
            if let Some(found) = sun.take(read, bytes) {
                reported.push((number, found));
            }
            sun.searched(sky(0.1 * number as f32), number);
        }
        let unturned = Found {
            way: Vec3::X,
            color: Vec3::splat(0.5),
        };
        assert_eq!(reported, [(3, Some(unturned.turned(&sky(0.1))))]);
        assert_eq!(sun.of(&sky(0.7)), Some(unturned.turned(&sky(0.7))));
    }

    #[test]
    fn source_held_by_ignores_image_rotation() {
        let make = |index: u32, shown: u64, rotation: f32| Source::Image {
            sky: SkyImage {
                texture: Texture { index },
                luminance: 1.0,
                rotation,
            },
            size: [128, 64],
            shown,
        };
        let base = make(1, 1, 0.0);
        assert!(make(1, 1, 1.25).held_by(&base));
        assert!(make(1, 1, -2.5).held_by(&base));
        assert!(!make(2, 1, 0.0).held_by(&base));
        assert!(!make(1, 2, 0.0).held_by(&base));
        assert_eq!(turn_vec(0.0), [1.0, 0.0]);
        assert_eq!(turn_vec(-0.0), [1.0, 0.0]);
        let quarter = turn_vec(std::f32::consts::FRAC_PI_2);
        assert!(quarter[0].abs() < 1e-6 && (quarter[1] - 1.0).abs() < 1e-6);
        assert_eq!(SkyLit::default().turn, [1.0, 0.0]);
    }

    #[test]
    fn sky_light_forget_clears_sky_state_and_keeps_table_flag() {
        let source = Source::Image {
            sky: SkyImage {
                texture: Texture { index: 1 },
                luminance: 1.0,
                rotation: 0.0,
            },
            size: [64, 32],
            shown: 1,
        };
        let mut light = SkyLight {
            cube: None,
            specular: None,
            irradiance: None,
            table: None,
            tabled: true,
            from: Some(source),
        };
        assert!(light.holds(&source));
        light.forget();
        assert!(!light.holds(&source));
        assert!(light.cube.is_none());
        assert!(light.specular.is_none());
        assert!(light.irradiance.is_none());
        assert!(light.from.is_none());
        assert!(light.tabled);
    }
}
