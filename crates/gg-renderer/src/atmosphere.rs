//! The atmosphere: a sky made from its sun.
//!
//! It follows Sébastien Hillaire's "A Scalable and Production Ready Sky and Atmosphere Rendering
//! Technique" (EGSR 2020) and his reference implementation
//! (github.com/sebh/UnrealEngineSkyAtmosphere, MIT licensed, Copyright (c) 2020 Epic Games, Inc.),
//! as `shaders/atmosphere.slang` says. Frames that show the atmosphere make its tables on the GPU,
//! each only as its inputs change ([`Tables`]). The tables give:
//!
//! - the sky behind the world, with the sun's disk;
//! - the haze between the viewer and what's lit;
//! - the cube the sky's light is prefiltered from, like an image sky's.
//!
//! Its sun is the frame's brightest shining directional light. The sun's illuminance is taken
//! outside the atmosphere. Once a frame, the CPU dims the light that reaches the world by the
//! transmittance from the viewer toward the sun. The CPU sums it the same way the GPU's table does.

use std::mem::offset_of;
use std::sync::Arc;
use std::thread;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec2, Vec3, libm};
use gg_core::{Result, label};
use gg_gpu::{
    Blend, ComputePipeline, Device, Format, Frame, Graph, GraphicsDesc, ImageId, Pass, PassId,
    Pipeline, StorageImage, Target,
};

use crate::light::LightSummary;
use crate::{Viewpoint, parallel, sky, taa};

static COMPUTE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/atmosphere.spv"));
static SKY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/atmosphere_sky.spv"));

/// Hillaire's atmosphere, given by [`RenderData::atmosphere`](crate::RenderData::atmosphere).
///
/// It models Rayleigh's and Mie's scattering and ozone's absorption, over a planet of Earth's
/// radius (6,360 km) up to 100 km, like the paper. World units are meters, +Y up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Atmosphere {
    /// Rayleigh's scattering at the ground, per channel, in millionths per meter.
    ///
    /// It thins exponentially by a scale height of 8 km. It makes the sky blue and sunsets red.
    pub rayleigh: Vec3,
    /// Mie's scattering at the ground, the same in every channel, in millionths per meter.
    ///
    /// It thins by a scale height of 1.2 km. It's the haze that whitens the sky round the sun and
    /// toward the horizon.
    pub mie: f32,
    /// What Mie's haze absorbs, in the same units and thinning the same way.
    pub mie_absorption: f32,
    /// How much Mie's haze scatters forward, by Henyey-Greenstein's phase function.
    ///
    /// -1 scatters all back, 1 all forward, and 0 the same every way.
    pub mie_anisotropy: f32,
    /// Ozone's absorption per channel, in millionths per meter.
    ///
    /// It's densest 25 km up, and thins to none 15 km above and below.
    pub ozone: Vec3,
    /// The ground's albedo, which lights the atmosphere from below and shows below the horizon.
    pub ground_albedo: Vec3,
    /// The world origin's height above the ground, in meters. The viewer is that plus its own Y,
    /// kept 10 m above the ground and 10 m below the atmosphere's top.
    pub altitude: f32,
    /// The angle across the sun's disk, in radians.
    pub sun_size: f32,
}

impl Atmosphere {
    /// Earth's atmosphere, like the paper's, in millionths per meter.
    ///
    /// Rayleigh is (5.802, 13.558, 33.1), Mie 3.996 absorbing 0.444 with anisotropy 0.8, and ozone
    /// (0.650, 1.881, 0.085). Ground albedo is 0.3, the origin is on the ground, and the sun is
    /// 0.5357° across.
    pub const EARTH: Self = Self {
        rayleigh: Vec3::new(5.802, 13.558, 33.1),
        mie: 3.996,
        mie_absorption: 0.444,
        mie_anisotropy: 0.8,
        ozone: Vec3::new(0.650, 1.881, 0.085),
        ground_albedo: Vec3::splat(0.3),
        altitude: 0.0,
        sun_size: 0.009_35,
    };
}

impl Default for Atmosphere {
    /// [`Atmosphere::EARTH`].
    fn default() -> Self {
        Self::EARTH
    }
}

/// Heights in kilometers, equal to `atmosphere.slang`'s.
///
/// They are the planet's radius and the atmosphere's top, the Rayleigh and Mie scale heights, and
/// ozone's densest height and how far above and below it ozone thins to none.
const GROUND: f32 = 6360.0;
const TOP: f32 = 6460.0;
const RAYLEIGH_HEIGHT: f32 = 8.0;
const MIE_HEIGHT: f32 = 1.2;
const OZONE_HEIGHT: f32 = 25.0;
const OZONE_WIDTH: f32 = 15.0;

/// How far above the ground and below the atmosphere's top the viewer is kept, in kilometers.
///
/// Any nearer the ground, the sky table's horizon map breaks down. Any nearer the top, the sky
/// becomes a planet seen from space, and the sky doesn't draw that.
const OFFSET: f32 = 0.01;

/// Millionths per meter in per-kilometer units, as the shaders take them.
const PER_KM: f32 = 1.0e-3;

/// `TRANSMITTANCE_STEPS` in `atmosphere.slang`.
const TRANSMITTANCE_STEPS: u32 = 40;

/// The tables' sizes, the same as in `atmosphere.slang`: transmittance, multiple scattering, sky
/// view, and aerial perspective (`SLICES` slices of `SLICES` by `SLICES` froxels, side by side).
const TRANSMITTANCE: [u32; 2] = [256, 64];
const MULTIPLE: [u32; 2] = [32, 32];
const SKY_VIEW: [u32; 2] = [192, 108];
const SLICES: u32 = 32;
const AERIAL: [u32; 2] = [SLICES * SLICES, SLICES];

/// The side of the cube the sky's light is prefiltered from. The sky is smooth except at the
/// horizon, and its prefiltered light is smoother still.
pub(crate) const CUBE: u32 = 128;

/// How far the sun may turn, in radians, before the sky's light is prefiltered again, by its
/// height.
///
/// - [`LEAST_TURN`] at the horizon and below. There the light falls by half to three quarters a
///   degree.
/// - Higher, the turn grows by e every [`TURN_GROWTH`] up, because the light changes slower. It
///   stops at [`MOST_TURN`], so the light changes by at most about 2% a step.
/// - [`MOST_TURN`] again past [`NIGHT`], once the sky is dark.
///
/// [`RISE`] is the most the viewer rises or falls, in meters. A two-minute day (3° a second)
/// prefilters every frame at 60 fps while the sun is low, and about three times a second while
/// it's high.
const LEAST_TURN: f32 = 0.01 * std::f32::consts::PI / 180.0;
const TURN_GROWTH: f32 = 5.0 * std::f32::consts::PI / 180.0;
const MOST_TURN: f32 = std::f32::consts::PI / 180.0;
const NIGHT: f32 = -18.0 * std::f32::consts::PI / 180.0;
const RISE: f32 = 100.0;

/// Samples per texel of the sky's prefiltered specular light from the atmosphere's cube.
///
/// They're fewer than an image sky's, because the sky is smooth and prefiltered often.
pub(crate) const SAMPLES: u32 = 64;

/// Threads across and down per table workgroup, the same as in `atmosphere.slang`.
const GROUP: u32 = 8;

/// The atmosphere as a frame lights and sees it: its sun and the viewer's height.
///
/// The sun is the frame's brightest shining directional light, the first among equals.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    atmosphere: Atmosphere,
    /// The sun's light, by its index among the frame's, if one shines.
    sun: Option<usize>,
    /// The unit way toward the sun; straight up without one.
    to_sun: Vec3,
    /// What [`Seen::illuminance`] returns.
    illuminance: f32,
    /// The sun's color as a share of its illuminance.
    tint: Vec3,
    /// The viewer's height above the ground, in meters, kept within the atmosphere.
    height: f32,
    /// What of the sun's light reaches the viewer, per channel: see [`sunlight`].
    sunlight: Vec3,
}

impl Seen {
    pub(crate) fn new(
        atmosphere: Atmosphere,
        lights: &LightSummary,
        viewpoint: &Viewpoint,
    ) -> Self {
        let (sun, to_sun, illuminance, tint) = match lights.brightest_directional {
            Some(brightest) => {
                let max = brightest.color.max_element();
                let to_sun = -brightest.direction;
                (
                    Some(brightest.index),
                    to_sun,
                    max,
                    (brightest.color / max).max(Vec3::ZERO),
                )
            }
            None => (None, Vec3::Y, 0.0, Vec3::ZERO),
        };
        let height = ((f64::from(atmosphere.altitude) + viewpoint.position.y) as f32)
            .clamp(OFFSET * 1000.0, (TOP - GROUND - OFFSET) * 1000.0);
        let radius = GROUND + height / 1000.0;
        Self {
            atmosphere,
            sun,
            to_sun,
            illuminance,
            tint,
            height,
            sunlight: sunlight(&atmosphere, radius, to_sun.y),
        }
    }

    /// The sun's illuminance outside the atmosphere, in its brightest channel, in lux.
    ///
    /// The tables' light (of illuminance 1) is multiplied by it. 0 without a sun.
    pub(crate) fn illuminance(&self) -> f32 {
        self.illuminance
    }

    /// The sun's index among the frame's lights, if one shines.
    pub(crate) fn sun_index(&self) -> Option<usize> {
        self.sun
    }

    /// What of the sun's light reaches the viewer, per channel: see [`sunlight`].
    pub(crate) fn sunlight(&self) -> Vec3 {
        self.sunlight
    }

    /// Whether it dims one of the frame's lights: the sun's.
    pub(crate) fn dims(&self) -> bool {
        self.sun.is_some()
    }

    /// Whether its sun has set: a light stands for it, and none of its light reaches the viewer.
    pub(crate) fn set(&self) -> bool {
        self.sun.is_some() && self.sunlight == Vec3::ZERO
    }

    /// The cosine of the angle from the sun's center to its disk's edge.
    fn sun_cosine(&self) -> f32 {
        libm::cosf(self.atmosphere.sun_size.max(1.0e-5) / 2.0)
    }

    /// The sun disk's luminance for an illuminance of 1: 1 over its solid angle.
    pub(crate) fn disk(&self) -> f32 {
        1.0 / (2.0 * std::f32::consts::PI * (1.0 - self.sun_cosine())).max(1.0e-12)
    }

    /// What the sky's light is prefiltered from, for [`Lit::near`] to compare.
    pub(crate) fn lit(&self) -> Lit {
        Lit {
            atmosphere: self.atmosphere,
            to_sun: self.to_sun,
            tint: self.tint,
            height: self.height,
        }
    }

    /// The atmosphere's shader data. Its froxels see along `ways_from_clip`, the unjittered
    /// [`Viewpoint::ways_from_clip`].
    pub(crate) fn data(&self, ways_from_clip: Mat4) -> AtmosphereData {
        let atmosphere = &self.atmosphere;
        let mie = atmosphere.mie.max(0.0) * PER_KM;
        AtmosphereData {
            ways_from_clip,
            rayleigh: atmosphere.rayleigh.max(Vec3::ZERO) * PER_KM,
            mie_scattering: mie,
            ozone: atmosphere.ozone.max(Vec3::ZERO) * PER_KM,
            mie_extinction: mie + atmosphere.mie_absorption.max(0.0) * PER_KM,
            ground_albedo: atmosphere.ground_albedo.clamp(Vec3::ZERO, Vec3::ONE),
            mie_anisotropy: atmosphere.mie_anisotropy.clamp(-0.999, 0.999),
            sun: self.to_sun,
            height: self.height / 1000.0,
            tint: self.tint,
            sun_cosine: self.sun_cosine(),
        }
    }
}

/// What the sky's light was prefiltered from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Lit {
    atmosphere: Atmosphere,
    to_sun: Vec3,
    tint: Vec3,
    height: f32,
}

impl Lit {
    /// Whether light prefiltered from `held` stands for this.
    ///
    /// It does when:
    ///
    /// - the atmosphere and the sun color are the same;
    /// - the sun turned no further than [`turn`] allows at the lower of its two heights;
    /// - the viewer moved at most [`RISE`] meters.
    ///
    /// The illuminance doesn't count, because the light is for an illuminance of 1.
    pub(crate) fn near(&self, held: &Lit) -> bool {
        let lower = libm::asinf(self.to_sun.y.min(held.to_sun.y).clamp(-1.0, 1.0));
        // Compares by the chord between the two ways. In an f32, the chord keeps a hundredth of a
        // degree, and a cosine wouldn't.
        let chord = 2.0 * libm::sinf(turn(lower) / 2.0);
        self.atmosphere == held.atmosphere
            && self.tint == held.tint
            && (self.to_sun - held.to_sun).length() <= chord
            && (self.height - held.height).abs() <= RISE
    }
}

/// How far the sun may turn, in radians, at `elevation` radians above the horizon: see
/// [`LEAST_TURN`].
fn turn(elevation: f32) -> f32 {
    if elevation < NIGHT {
        MOST_TURN
    } else {
        (LEAST_TURN * libm::expf(elevation / TURN_GROWTH)).clamp(LEAST_TURN, MOST_TURN)
    }
}

/// How far along unit `way` from `from` a ray first meets the sphere of `radius` round the planet's
/// center.
///
/// From inside the sphere it's the distance to the far side. It's -1 if the ray doesn't meet the
/// sphere. Like `nearest` in `atmosphere.slang`.
fn nearest(from: Vec3, way: Vec3, radius: f32) -> f32 {
    let b = from.dot(way);
    let c = from.dot(from) - radius * radius;
    let discriminant = b * b - c;
    if discriminant < 0.0 {
        return -1.0;
    }
    let root = discriminant.sqrt();
    let (near, far) = (-b - root, -b + root);
    if near < 0.0 && far < 0.0 {
        -1.0
    } else if near < 0.0 {
        far.max(0.0)
    } else if far < 0.0 {
        near.max(0.0)
    } else {
        near.min(far).max(0.0)
    }
}

/// Extinction per kilometer at `radius` kilometers from the planet's center.
fn extinction(atmosphere: &Atmosphere, radius: f32) -> Vec3 {
    let height = radius - GROUND;
    let rayleigh = atmosphere.rayleigh.max(Vec3::ZERO) * libm::expf(-height / RAYLEIGH_HEIGHT);
    let haze = atmosphere.mie.max(0.0) + atmosphere.mie_absorption.max(0.0);
    let mie = haze * libm::expf(-height / MIE_HEIGHT);
    let ozone = (1.0 - (height - OZONE_HEIGHT).abs() / OZONE_WIDTH).clamp(0.0, 1.0);
    (rayleigh + Vec3::splat(mie) + atmosphere.ozone.max(Vec3::ZERO) * ozone) * PER_KM
}

/// The share of light reaching a point `radius` kilometers from the planet's center, along a way of
/// zenith cosine `mu`.
///
/// The light comes from outside the atmosphere, or from the ground if the ground is in the way.
/// It's `optical_depth` in `atmosphere.slang`, and the GPU's table sums it the same way.
pub(crate) fn transmittance(atmosphere: &Atmosphere, radius: f32, mu: f32) -> Vec3 {
    let from = Vec3::new(0.0, radius, 0.0);
    let way = Vec3::new((1.0 - mu * mu).max(0.0).sqrt(), mu, 0.0);
    // To the ground, if the way goes into it, otherwise out of the atmosphere.
    let bottom = nearest(from, way, GROUND);
    let top = nearest(from, way, TOP).max(0.0);
    let end = if bottom > 0.0 { top.min(bottom) } else { top };
    let step = end / TRANSMITTANCE_STEPS as f32;
    let depth: Vec3 = (0..TRANSMITTANCE_STEPS)
        .map(|i| {
            extinction(
                atmosphere,
                (from + way * ((i as f32 + 0.5) * step)).length(),
            )
        })
        .sum();
    let depth = depth * step;
    Vec3::new(
        libm::expf(-depth.x),
        libm::expf(-depth.y),
        libm::expf(-depth.z),
    )
}

/// What of a sun's light reaches a point `radius` kilometers from the planet's center, with the
/// sun's center at zenith cosine `mu`.
///
/// It's the transmittance toward the sun, times the share of its disk above the horizon. All of
/// the disk counts with its lowest point at the horizon, and none with its highest. So the light
/// fades as the sun sets, rather than going out at once.
fn sunlight(atmosphere: &Atmosphere, radius: f32, mu: f32) -> Vec3 {
    let share = GROUND / radius;
    let horizon = -(1.0 - share * share).max(0.0).sqrt();
    // By the angles above the horizon of the disk's center and of the horizon.
    let half = (atmosphere.sun_size / 2.0).max(1.0e-6);
    let above = libm::asinf(mu.clamp(-1.0, 1.0)) - libm::asinf(horizon);
    let shown = (above / (2.0 * half) + 0.5).clamp(0.0, 1.0);
    if shown == 0.0 {
        return Vec3::ZERO;
    }
    // Just over the horizon, where a disk partly set still shines.
    transmittance(atmosphere, radius, mu.max(horizon + 1.0e-4)) * shown
}

/// `Atmosphere` in `shaders/atmosphere.slang`, field for field, in kilometers.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
pub(crate) struct AtmosphereData {
    /// Maps clip space to the ways the view sees, unjittered. The froxels see along these ways.
    ways_from_clip: Mat4,
    rayleigh: Vec3,
    mie_scattering: f32,
    ozone: Vec3,
    mie_extinction: f32,
    ground_albedo: Vec3,
    mie_anisotropy: f32,
    /// The unit way toward the sun, and the viewer's height above the ground in kilometers. It's a
    /// height, not a radius, because an f32 loses meters at the planet's radius.
    sun: Vec3,
    height: f32,
    /// The sun's color as a share of its illuminance, and the cosine of its disk's radius.
    tint: Vec3,
    sun_cosine: f32,
}

const _: () = {
    assert!(offset_of!(AtmosphereData, ways_from_clip) == 0);
    assert!(offset_of!(AtmosphereData, rayleigh) == 64);
    assert!(offset_of!(AtmosphereData, ozone) == 80);
    assert!(offset_of!(AtmosphereData, ground_albedo) == 96);
    assert!(offset_of!(AtmosphereData, sun) == 112);
    assert!(offset_of!(AtmosphereData, tint) == 128);
    assert!(offset_of!(AtmosphereData, sun_cosine) == 140);
    assert!(size_of::<AtmosphereData>() == 144);
};

/// The aerial perspective's part of the frame's data: `Aerial` in `shaders/mesh.slang`, field for
/// field. `luminance` is 0 without an atmosphere.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct AerialData {
    /// World to clip space, unjittered: where a point falls among the froxels.
    clip_from_world: Mat4,
    /// The froxels' bindless slot.
    texture: u32,
    /// What their light is multiplied by before exposure: the sun's illuminance.
    luminance: f32,
}

const _: () = {
    assert!(offset_of!(AerialData, clip_from_world) == 0);
    assert!(offset_of!(AerialData, texture) == 64);
    assert!(offset_of!(AerialData, luminance) == 68);
    assert!(size_of::<AerialData>() == 72);
};

impl AerialData {
    pub(crate) fn new(clip_from_world: Mat4, texture: u32, illuminance: f32) -> Self {
        Self {
            clip_from_world,
            texture,
            luminance: illuminance,
        }
    }
}

/// `Push` in `shaders/atmosphere.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Push {
    world_from_clip: Mat4,
    atmosphere: u64,
    transmittance: u32,
    multiple: u32,
    sky_view: u32,
    target: u32,
    size: u32,
    scale: f32,
    disk: f32,
    unused: u32,
}

const _: () = {
    assert!(offset_of!(Push, world_from_clip) == 0);
    assert!(offset_of!(Push, atmosphere) == 64);
    assert!(offset_of!(Push, transmittance) == 72);
    assert!(offset_of!(Push, unused) == 100);
    assert!(size_of::<Push>() == 104);
    assert!(size_of::<Push>() <= 128);
};

impl Push {
    /// Makes a table pass's push of the atmosphere data at `atmosphere`, writing storage slot
    /// `target`. The rest of what the pass reads is set after this.
    fn of(atmosphere: u64, target: u32) -> Self {
        Self {
            world_from_clip: Mat4::ZERO,
            atmosphere,
            transmittance: 0,
            multiple: 0,
            sky_view: 0,
            target,
            size: 0,
            scale: 0.0,
            disk: 0.0,
            unused: 0,
        }
    }
}

/// What the sky's draw takes. `scale` is the sun's illuminance times the exposure. `disk` is the
/// disk's luminance for an illuminance of 1.
pub(crate) struct Drawn {
    pub(crate) atmosphere: u64,
    pub(crate) transmittance: u32,
    pub(crate) sky_view: u32,
    pub(crate) scale: f32,
    pub(crate) disk: f32,
}

impl AtmosphereData {
    /// What each table is made from, of this data: see [`Tables`].
    ///
    /// They are the air's tables' (transmittance and multiple scattering), the sky view's and the
    /// aerial perspective's. Each holds the fields its table reads, and zeros for the rest.
    fn inputs(&self) -> [Self; 3] {
        let sky = Self {
            ways_from_clip: Mat4::ZERO,
            sun_cosine: 0.0,
            ..*self
        };
        let air = Self {
            sun: Vec3::ZERO,
            height: 0.0,
            tint: Vec3::ZERO,
            ..sky
        };
        [air, sky, *self]
    }
}

/// Frame targets [`Tables`] take, from [`Tables::plan`]'s `first`.
pub(crate) const TARGETS: usize = 4;

/// The atmosphere's tables, kept from frame to frame in storage images.
///
/// A frame remakes a table only as what it's made from changes, like the sky's light is
/// prefiltered only as it changes. The inputs are compared bit for bit:
///
/// - Transmittance and multiple scattering are made from the air: the atmosphere alone.
/// - The sky view is made from them, the sun and the viewer's height.
/// - The aerial perspective is made from those and the way the view looks, so it's made each
///   frame the camera turns.
///
/// A table is noted as made only once its frame was submitted. So a failed frame's tables are made
/// again.
#[derive(Default)]
pub(crate) struct Tables {
    /// Transmittance, multiple scattering, sky view and aerial perspective.
    active: Option<[StorageImage; TARGETS]>,
    /// Staged replacement tables allocated before `Frames::begin`.
    staged: Option<[StorageImage; TARGETS]>,
    /// What the air's tables, the sky view and the aerial perspective were made from, as
    /// [`AtmosphereData::inputs`] gives it. `None` until a submitted frame made them.
    made: [Option<AtmosphereData>; 3],
}

impl Tables {
    /// Stages the atmosphere images if none exist yet, keeping committed state untouched until
    /// `Frames::begin` succeeds, and adds the passes that make the tables `data` changes to
    /// `graph`.
    ///
    /// The tables are the frame's targets from `first` on, in [`Tables::targets`]' order. The
    /// passes are compute passes on the graphics queue, because they write images. Transmittance
    /// comes first, because the rest read it. Then come multiple scattering, then sky view and
    /// aerial perspective.
    pub(crate) fn plan(
        &mut self,
        device: &Arc<Device>,
        graph: &mut Graph,
        first: usize,
        data: AtmosphereData,
    ) -> Result<Plan> {
        self.staged = None;
        if self.active.is_none() {
            let image = |size, name| StorageImage::new(device, size, 1, false, name);
            self.staged = Some([
                image(TRANSMITTANCE, "atmosphere transmittance")?,
                image(MULTIPLE, "atmosphere multiple scattering")?,
                image(SKY_VIEW, "atmosphere sky view")?,
                image(AERIAL, "atmosphere aerial perspective")?,
            ]);
        }
        let fresh = self.staged.is_some();
        let inputs = data.inputs();
        let changed = std::array::from_fn(|i| {
            let new = bytemuck::bytes_of(&inputs[i]);
            fresh || self.made[i].is_none_or(|made| bytemuck::bytes_of(&made) != new)
        });
        let [air, sky, hazed] = changed;
        let images = [0, 1, 2, 3].map(|i| graph.target(first + i));
        let [transmittance, multiple, sky_view, aerial] = images;
        let made = air.then(|| {
            (graph.compute(label!("atmosphere transmittance")))
                .overwrite(transmittance)
                .add()
        });
        let many = air.then(|| {
            (graph.compute(label!("atmosphere multiple scattering")))
                .sample(transmittance)
                .overwrite(multiple)
                .add()
        });
        let seen = sky.then(|| {
            (graph.compute(label!("atmosphere sky view")))
                .sample(transmittance)
                .sample(multiple)
                .overwrite(sky_view)
                .add()
        });
        let hazed = hazed.then(|| {
            (graph.compute(label!("atmosphere aerial perspective")))
                .sample(transmittance)
                .sample(multiple)
                .overwrite(aerial)
                .add()
        });
        Ok(Plan {
            images,
            passes: [made, many, seen, hazed],
            data,
            inputs,
            changed,
        })
    }

    /// Promotes staged images into `active` after `Frames::begin` succeeds.
    pub(crate) fn commit(&mut self) {
        if let Some(staged) = self.staged.take() {
            self.active = Some(staged);
            self.made = [None; 3];
        }
    }

    /// Drops staged images without disturbing `active` or `made`.
    pub(crate) fn rollback(&mut self) {
        self.staged = None;
    }

    /// The images a frame that shows the atmosphere takes as targets, in [`Tables::plan`]'s
    /// order.
    ///
    /// # Panics
    ///
    /// - No plan has made them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; TARGETS] {
        let images = self
            .staged
            .as_mut()
            .or(self.active.as_mut())
            .expect("a frame binds the tables its plan made");
        images.each_mut().map(Target::Storage)
    }

    /// Notes that a frame made the tables by `plan`, once it's submitted.
    pub(crate) fn made(&mut self, plan: &Plan) {
        for ((made, inputs), changed) in self.made.iter_mut().zip(plan.inputs).zip(plan.changed) {
            if changed {
                *made = Some(inputs);
            }
        }
    }

    /// Lets the images go, once a frame renders the view without the atmosphere.
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }
}

/// The atmosphere's tables in a frame's graph, and the passes that remake those that changed.
pub(crate) struct Plan {
    /// Transmittance, multiple scattering, sky view and aerial perspective: the frame's targets.
    images: [ImageId; 4],
    /// The passes that make them, for those the frame remakes.
    passes: [Option<PassId>; 4],
    /// What the frame's atmosphere is, and what each table is made from of it.
    data: AtmosphereData,
    inputs: [AtmosphereData; 3],
    /// Whether the frame remakes the air's tables, the sky view and the aerial perspective.
    changed: [bool; 3],
}

impl Plan {
    /// The tables the view's passes sample: transmittance, sky view and aerial perspective.
    pub(crate) fn sampled(&self) -> [ImageId; 3] {
        let [transmittance, _, sky_view, aerial] = self.images;
        [transmittance, sky_view, aerial]
    }

    pub(crate) fn transmittance(&self) -> ImageId {
        self.images[0]
    }

    pub(crate) fn sky_view(&self) -> ImageId {
        self.images[2]
    }

    pub(crate) fn aerial(&self) -> ImageId {
        self.images[3]
    }
}

/// The pipelines that make the tables and the sky's cube, and draw the sky behind the world.
pub(crate) struct AtmospherePass {
    transmittance: ComputePipeline,
    multiple: ComputePipeline,
    sky_view: ComputePipeline,
    aerial: ComputePipeline,
    cube: ComputePipeline,
    draw: Pipeline,
}

impl AtmospherePass {
    /// Makes the pipelines, each on a thread of its own: [`parallel`] says why.
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let _zone = gg_core::zone!();
        thread::scope(|scope| {
            let compute = |name, entry| {
                parallel::make(scope, move || {
                    ComputePipeline::new(device, name, COMPUTE, entry)
                })
            };
            let transmittance = compute("atmosphere transmittance", c"transmittance_main");
            let multiple = compute("atmosphere multiple scattering", c"multiple_main");
            let sky_view = compute("atmosphere sky view", c"sky_view_main");
            let aerial = compute("atmosphere aerial perspective", c"aerial_main");
            let cube = compute("atmosphere cube", c"cube_main");
            let draw = parallel::make(scope, || {
                Pipeline::graphics(
                    device,
                    &GraphicsDesc {
                        ids_write: true,
                        // Drawn first, at depth 0, which passes against the cleared depth. Like an
                        // image sky, it writes no depth or motion.
                        ..GraphicsDesc::new(
                            "atmosphere sky",
                            SKY,
                            c"fragment_main",
                            Format::HDR.with_ids().with_motion().with_lit().with_depth(),
                            Blend::Opaque,
                        )
                    },
                )
            });
            Ok(Self {
                transmittance: transmittance.made()?,
                multiple: multiple.made()?,
                sky_view: sky_view.made()?,
                aerial: aerial.made()?,
                cube: cube.made()?,
                draw: draw.made()?,
            })
        })
    }

    /// Uploads `plan`'s atmosphere data and records the passes that remake its tables, as the
    /// next of `frame`'s graph.
    ///
    /// Returns the address the data is uploaded at, for the frame's other uses.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan) -> Result<u64> {
        let groups =
            |[width, height]: [u32; 2], deep| [width.div_ceil(GROUP), height.div_ceil(GROUP), deep];
        let [transmittance, multiple, sky_view, aerial] = plan.images;
        let [made, many, seen, hazed] = plan.passes;
        let address = frame.upload(bytemuck::bytes_of(&plan.data))?.address();
        if let Some(made) = made {
            let mut pass = frame.compute(made);
            pass.set_pipeline(&self.transmittance);
            let push = Push::of(address, pass.storage(transmittance, 0));
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(TRANSMITTANCE, 1));
        }
        if let Some(many) = many {
            let mut pass = frame.compute(many);
            pass.set_pipeline(&self.multiple);
            let push = Push {
                transmittance: pass.sampled(transmittance),
                ..Push::of(address, pass.storage(multiple, 0))
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            // A workgroup per texel, a thread per way round it.
            let [width, height] = MULTIPLE;
            pass.dispatch([width, height, 1]);
        }
        for (pass, image, pipeline, size, slices) in [
            (seen, sky_view, &self.sky_view, SKY_VIEW, 1),
            (hazed, aerial, &self.aerial, [SLICES; 2], SLICES),
        ] {
            let Some(pass) = pass else { continue };
            let mut pass = frame.compute(pass);
            pass.set_pipeline(pipeline);
            let push = Push {
                transmittance: pass.sampled(transmittance),
                multiple: pass.sampled(multiple),
                ..Push::of(address, pass.storage(image, 0))
            };
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(size, slices));
        }
        Ok(address)
    }

    /// Records the pass that makes the first level of `prefiltering`'s cube, as the next of
    /// `frame`'s graph.
    ///
    /// The pass makes the level from `plan`'s sky table, without the sun's disk, for the
    /// atmosphere data at `atmosphere`.
    pub(crate) fn cube(
        &self,
        frame: &mut Frame<'_>,
        prefiltering: &sky::Plan,
        plan: &Plan,
        atmosphere: u64,
    ) {
        let (to_cube, cube, face) = prefiltering.to_cube();
        let mut pass = frame.compute(to_cube);
        pass.set_pipeline(&self.cube);
        let push = Push {
            sky_view: pass.sampled(plan.sky_view()),
            size: face,
            ..Push::of(atmosphere, pass.storage(cube, 0))
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([face.div_ceil(GROUP), face.div_ceil(GROUP), 6]);
    }

    /// Draws the atmosphere's sky over the whole target, behind everything the pass draws after it.
    ///
    /// `drawn` says how. The sky is seen from `viewpoint` at `aspect` (width over height), offset
    /// by antialiasing's `jitter` in normalized coordinates.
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
        drawn: &Drawn,
    ) {
        pass.begin_label(c"atmosphere sky");
        pass.set_pipeline(&self.draw);
        let push = Push {
            // Back from where the offset drew each pixel's way.
            world_from_clip: viewpoint.ways_from_clip(aspect) * taa::jitter(-jitter),
            transmittance: drawn.transmittance,
            sky_view: drawn.sky_view,
            scale: drawn.scale,
            disk: drawn.disk,
            ..Push::of(drawn.atmosphere, 0)
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.draw(3, 1);
        pass.end_label();
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Quat, to_radians};

    use super::*;
    use crate::{Projection, RenderLight, RenderLightKind};

    fn viewpoint(height: f32) -> Viewpoint {
        Viewpoint {
            position: DVec3::new(3.0, f64::from(height), -2.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
        }
    }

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

    /// Straight up, the transmittance has a closed form. Each scattering's integrated density is
    /// its scale height, less what lies past the top. Ozone's tent is 15 km across. Toward the
    /// horizon far less comes through, and blue least, which is how a low sun reddens.
    #[test]
    fn the_transmittance_is_the_papers_model() {
        let earth = Atmosphere::EARTH;
        let up = transmittance(&earth, GROUND, 1.0);
        let thickness = TOP - GROUND;
        let integral = |height: f32| height * (1.0 - libm::expf(-thickness / height));
        let depth = (earth.rayleigh * integral(RAYLEIGH_HEIGHT)
            + Vec3::splat((earth.mie + earth.mie_absorption) * integral(MIE_HEIGHT))
            + earth.ozone * OZONE_WIDTH)
            * PER_KM;
        let expected = Vec3::new(
            libm::expf(-depth.x),
            libm::expf(-depth.y),
            libm::expf(-depth.z),
        );
        assert!(
            up.abs_diff_eq(expected, 2.0e-3),
            "{up} straight up, not {expected}"
        );
        // About (0.94, 0.87, 0.76).
        assert!(
            (0.93..0.95).contains(&up.x) && (0.75..0.77).contains(&up.z),
            "{up}"
        );
        let low = transmittance(&earth, GROUND, libm::cosf(to_radians(85.0)));
        assert!(
            low.x > low.y && low.y > low.z && low.x < 0.6 * up.x,
            "{low} 5° up"
        );
    }

    /// The transmittance from `height` km up, along a way of zenith cosine `mu`, out of the
    /// atmosphere. It's the paper's model, summed in doubles at the midpoints of 200,000 steps.
    fn modelled(earth: &Atmosphere, height: f64, mu: f64) -> [f64; 3] {
        let (ground, top) = (f64::from(GROUND), f64::from(TOP));
        let from = ground + height;
        let reach = -from * mu + (from * from * (mu * mu - 1.0) + top * top).sqrt();
        let steps = 200_000;
        let step = reach / f64::from(steps);
        let mut depth = [0.0_f64; 3];
        for i in 0..steps {
            let t = (f64::from(i) + 0.5) * step;
            let up = (from * from + t * t + 2.0 * from * t * mu).sqrt() - ground;
            let rayleigh = libm::exp(-up / 8.0);
            let mie = libm::exp(-up / 1.2);
            let ozone = (1.0 - (up - 25.0).abs() / 15.0).clamp(0.0, 1.0);
            let haze = f64::from(earth.mie + earth.mie_absorption);
            for (channel, depth) in depth.iter_mut().enumerate() {
                *depth += (f64::from(earth.rayleigh[channel]) * rayleigh
                    + haze * mie
                    + f64::from(earth.ozone[channel]) * ozone)
                    * 1.0e-3
                    * step;
            }
        }
        depth.map(|depth| libm::exp(-depth))
    }

    /// At 85°, 89° and 89.9° from the zenith, 10 m up (as low as the viewer goes), each channel is
    /// within 2%. That holds even near the horizon, where blue comes through at a thousandth of
    /// red.
    #[test]
    fn toward_a_low_sun_the_transmittance_is_the_papers_model() {
        let earth = Atmosphere::EARTH;
        for zenith in [85.0_f32, 89.0, 89.9] {
            let mu = libm::cosf(to_radians(zenith));
            let got = transmittance(&earth, GROUND + OFFSET, mu);
            let want = modelled(&earth, f64::from(OFFSET), f64::from(mu));
            for (channel, (&got, want)) in got.to_array().iter().zip(want).enumerate() {
                let off = (f64::from(got) / want - 1.0).abs();
                assert!(off < 0.02, "{zenith}° channel {channel}: {got}, not {want}");
            }
        }
    }

    /// The sun is the first among equals. It's dimmed less high than low, and out once set. Other
    /// lights aren't dimmed.
    #[test]
    fn the_brightest_directional_light_is_the_sun_dimmed_by_the_air() {
        let down = Vec3::new(0.0, -1.0, 0.0);
        let mut lights = vec![
            RenderLight {
                kind: RenderLightKind::Point,
                ..directional(down, Vec3::splat(9.0e5))
            },
            directional(down, Vec3::splat(2.0e4)),
            directional(Vec3::ZERO, Vec3::splat(8.0e5)),
            directional(down, Vec3::new(1.0e5, 0.9e5, 0.8e5)),
            directional(Vec3::NEG_X, Vec3::new(1.0e5, 0.9e5, 0.8e5)),
        ];
        let seen = Seen::new(
            Atmosphere::EARTH,
            &LightSummary::scan(&lights),
            &viewpoint(1.7),
        );
        assert_eq!(seen.sun, Some(3), "past the brighter that shines no way");
        assert_eq!(seen.illuminance(), 1.0e5);
        assert_eq!(seen.tint, Vec3::new(1.0, 0.9, 0.8));
        let before = lights.clone();
        if let Some(sun) = seen.sun_index() {
            lights[sun].color *= seen.sunlight();
        }
        let through = transmittance(&Atmosphere::EARTH, GROUND + 0.01, 1.0);
        assert!(
            lights[3].color.abs_diff_eq(before[3].color * through, 1.0),
            "{:?}",
            lights[3]
        );
        assert_eq!(lights[..3], before[..3]);
        assert_eq!(lights[4], before[4]);
        // A low sun is dimmer and redder; a set sun is out.
        let low = Seen::new(
            Atmosphere::EARTH,
            &LightSummary::scan(&[lights[4]]),
            &viewpoint(1.7),
        )
        .sunlight;
        assert!(
            low.x < through.x && low.z / low.x < through.z / through.x,
            "{low}"
        );
        let set = directional(Vec3::new(1.0, 0.1, 0.0), Vec3::ONE);
        let night = Seen::new(
            Atmosphere::EARTH,
            &LightSummary::scan(&[set]),
            &viewpoint(1.7),
        );
        assert_eq!(night.sunlight, Vec3::ZERO);
        assert!(night.set() && !seen.set(), "set at night alone");
        // Without a sun, none.
        let dark = Seen::new(Atmosphere::EARTH, &LightSummary::scan(&[]), &viewpoint(1.7));
        assert_eq!((dark.sun, dark.illuminance()), (None, 0.0));
    }

    /// The sun fades over its disk's height, rather than going out at once.
    #[test]
    fn a_setting_sun_fades() {
        let earth = Atmosphere::EARTH;
        let half = earth.sun_size / 2.0;
        let at = |angle: f32| sunlight(&earth, GROUND + 0.01, libm::sinf(angle)).x;
        let share = GROUND / (GROUND + 0.01);
        let horizon = -libm::asinf((1.0 - share * share).sqrt());
        let [above, middle, below] = [half, 0.0, -half].map(|offset| at(horizon + offset));
        assert!(
            above > middle && middle > below && below == 0.0,
            "{above} {middle} {below}"
        );
        assert!(middle > 0.2 * above, "{middle} of {above}");
    }

    /// Prefiltered again as the sun turns past 1° high in the sky, less the lower it is.
    ///
    /// Also once the viewer moves 100 m, or the sun's color or the atmosphere changes, but not as
    /// the sun brightens.
    #[test]
    fn the_skys_light_is_prefiltered_again_as_the_sun_turns() {
        let sun = |angle: f32, color: Vec3| {
            let way = Vec3::new(libm::cosf(angle), -libm::sinf(angle), 0.0);
            directional(way, color)
        };
        let lit = |light: RenderLight, height: f32, atmosphere: Atmosphere| {
            Seen::new(
                atmosphere,
                &LightSummary::scan(&[light]),
                &viewpoint(height),
            )
            .lit()
        };
        let earth = Atmosphere::EARTH;
        let held = lit(sun(0.5, Vec3::ONE), 10.0, earth);
        let degree = to_radians(1.0);
        assert!(lit(sun(0.5 + 0.9 * degree, Vec3::ONE), 10.0, earth).near(&held));
        assert!(lit(sun(0.5, Vec3::splat(5.0)), 10.0, earth).near(&held));
        assert!(lit(sun(0.5, Vec3::ONE), 90.0, earth).near(&held));
        assert!(!lit(sun(0.5 + 1.1 * degree, Vec3::ONE), 10.0, earth).near(&held));
        assert!(!lit(sun(0.5, Vec3::ONE), 120.0, earth).near(&held));
        assert!(!lit(sun(0.5, Vec3::new(1.0, 0.5, 0.5)), 10.0, earth).near(&held));
        let hazier = Atmosphere { mie: 8.0, ..earth };
        assert!(!lit(sun(0.5, Vec3::ONE), 10.0, hazier).near(&held));
        // A lower sun prefilters sooner, because the light changes faster: a hundredth of a
        // degree at the horizon and below, about 0.074° at 10°, and a degree again past twilight.
        for (elevation, most) in [(0.0, 0.01), (-5.0, 0.01), (10.0, 0.0739), (-30.0, 1.0)] {
            let from = to_radians(elevation);
            let held = lit(sun(from, Vec3::ONE), 10.0, earth);
            // Turning down, so the lower of the two is where it started.
            let turned = |by: f32| lit(sun(from - to_radians(by), Vec3::ONE), 10.0, earth);
            assert!(turned(0.97 * most).near(&held), "{elevation}°");
            assert!(!turned(1.03 * most).near(&held), "{elevation}°");
        }
    }

    /// Each table is remade only as what it reads changes.
    ///
    /// Turning the view changes only the aerial perspective's inputs. Moving up or turning the
    /// sun changes the sky view's too. Only a change of the air changes the air's tables.
    #[test]
    fn tables_are_remade_only_as_what_they_read_changes() {
        let sun = directional(Vec3::new(0.3, -0.8, 0.2), Vec3::splat(100_000.0));
        let seen = |atmosphere, height, to_sun: Vec3| {
            let light = directional(-to_sun, Vec3::splat(100_000.0));
            Seen::new(
                atmosphere,
                &LightSummary::scan(&[light]),
                &viewpoint(height),
            )
        };
        let ways = viewpoint(2.0).ways_from_clip(1.5);
        let turned = Viewpoint {
            rotation: Quat::from_rotation_y(0.2),
            ..viewpoint(2.0)
        };
        let to_sun = -sun.direction.normalize();
        let base = seen(Atmosphere::EARTH, 2.0, to_sun).data(ways).inputs();
        let changed = |inputs: [AtmosphereData; 3]| {
            [0, 1, 2].map(|i| bytemuck::bytes_of(&inputs[i]) != bytemuck::bytes_of(&base[i]))
        };
        let same = seen(Atmosphere::EARTH, 2.0, to_sun).data(ways).inputs();
        assert_eq!(changed(same), [false; 3], "the same frame again");
        let looked = seen(Atmosphere::EARTH, 2.0, to_sun).data(turned.ways_from_clip(1.5));
        assert_eq!(
            changed(looked.inputs()),
            [false, false, true],
            "the view turned"
        );
        let risen = seen(Atmosphere::EARTH, 500.0, to_sun).data(ways).inputs();
        assert_eq!(changed(risen), [false, true, true], "the viewer rose");
        let lower = Vec3::new(0.3, 0.4, 0.2).normalize();
        let set = seen(Atmosphere::EARTH, 2.0, lower).data(ways).inputs();
        assert_eq!(changed(set), [false, true, true], "the sun turned");
        let hazier = Atmosphere {
            mie: 8.0,
            ..Atmosphere::EARTH
        };
        let hazed = seen(hazier, 2.0, to_sun).data(ways).inputs();
        assert_eq!(changed(hazed), [true; 3], "the air changed");
    }
}
