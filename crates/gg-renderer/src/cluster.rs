//! Clustered lighting: the frame's lights binned into clusters of the view on the GPU.
//!
//! The view is cut into tiles across and down, and into slices along its depth. Each lit fragment
//! then shades by its cluster's lights, not every light. `shaders/clusters.slang` bins the lights
//! and `shaders/model.slang` reads them.
//!
//! It follows Olsson, Billeter and Assarsson, "Clustered Deferred and Forward Shading", HPG 2012.
//! Slices grow exponentially with depth under perspective.

use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::label;
use gg_core::math::{DVec3, Mat4, Vec3, Vec4, libm};
use gg_gpu::{BufferId, ComputePipeline, Device, Frame, Graph, PassId};

use crate::draws::too_many;
use crate::light::{GpuLight, SunOverride};
use crate::{Projection, RenderLight, RenderLightKind, Viewpoint};

pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/clusters.spv"));

/// The view's tiles across and down, and its slices along its depth.
const ACROSS: u32 = 16;
const DOWN: u32 = 9;
const SLICES: u32 = 24;
const CLUSTERS: u32 = ACROSS * DOWN * SLICES;

/// Camera-centered world-space light grid dimensions for off-frustum RT reflection hits.
const WORLD_X: u32 = 16;
const WORLD_Y: u32 = 8;
const WORLD_Z: u32 = 16;
const WORLD_CELLS: u32 = WORLD_X * WORLD_Y * WORLD_Z;
/// Header words before the world grid's counts and index lists: `(origin.x, origin.y, origin.z, inv_cell)`.
const WORLD_HEADER: u32 = 4;
/// Number of log2 stack-histogram bins used to choose the outlier-resistant world-grid cell size.
const WORLD_HIST_BINS: usize = 16;

/// The most lights a frame keeps.
///
/// It bounds the clusters' buffer to under 2 MiB and the binning to 14 million tests of a light
/// against a cluster. Past it, a frame keeps the shadows' caster, then directional lights, then
/// those nearest the view (with sticky hysteresis to prevent boundary chatter).
pub(crate) const MAX_LIGHTS: usize = 4096;

/// The most binned lights kept per cluster.
const MAX_CLUSTER_LIGHTS: u32 = 128;

/// Multiplicative and additive gap discount for lights kept in the prior over-[`MAX_LIGHTS`] frame.
const HYSTERESIS_FACTOR: f32 = 0.85;
const HYSTERESIS_ABS: f32 = 2.0;

/// Power-of-two capacity of the open-addressed hysteresis key table (load factor at most 0.5).
const KEY_TABLE_LEN: usize = 8192;
const KEY_TABLE_MASK: usize = KEY_TABLE_LEN - 1;

/// The shadows' caster: its index among the lights, its unit direction and its shadow distance, as
/// [`LightSummary::shadow_caster`](crate::light::LightSummary::shadow_caster) finds it.
pub(crate) type Caster = (usize, Vec3, f32);

/// The frame's lights as shaders read them, and the binning pipeline.
pub(crate) struct Lighting {
    binning: Option<ComputePipeline>,
    chosen: Chosen,
}

/// The frame's lights as shaders read them, chosen and ordered on the CPU.
///
/// Its lists are kept between frames, so a frame with no more lights than the last allocates
/// nothing.
#[derive(Default)]
struct Chosen {
    /// The lights kept that are [`RenderLight::everywhere`] first, then the rest, each in the
    /// frame's order.
    lights: Vec<GpuLight>,
    /// Reusable scratch buffer holding binned lights during the single-pass partition.
    binned_scratch: Vec<GpuLight>,
    everywhere: u32,
    /// How far ahead of the view the farthest binned light reaches. A perspective's slices end
    /// there.
    reach: f32,
    /// Outlier-resistant cell size of the camera-centered world-space light grid, in world units.
    world_cell_size: f32,
    /// The shadows' caster, by its index among `lights`.
    caster: Option<(u32, Vec3, f32)>,
    /// The kept lights' indices among the frame's, in order. Past [`MAX_LIGHTS`], it first holds
    /// each light's [`rank`] above its index.
    kept: Vec<u64>,
    /// Open-addressed set of origin-invariant light keys kept in the previous capped frame.
    prev_keys: Vec<u64>,
    /// Double-buffered key table filled while partitioning the current capped frame.
    next_keys: Vec<u64>,
    /// Whether `prev_keys` holds valid keys from the immediately preceding capped frame.
    has_prev_keys: bool,
    /// Whether a frame past [`MAX_LIGHTS`] was warned of.
    capped: AtomicBool,
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn quantize(value: f64) -> u64 {
    if !value.is_finite() {
        return 0x8000_0000_0000_0000;
    }
    ((value * 16.0).round() as i64) as u64
}

/// Origin-invariant non-zero key identifying a local light across frames and floating-origin
/// rebases (0 is reserved for empty slots in the open-addressed key table).
fn light_key(light: &RenderLight, origin: DVec3) -> u64 {
    let kind_tag = match light.kind {
        RenderLightKind::Directional => 0_u64,
        RenderLightKind::Point => 1_u64,
        RenderLightKind::Spot { .. } => 2_u64,
    };
    let qx = quantize(f64::from(light.position.x) + origin.x);
    let qy = quantize(f64::from(light.position.y) + origin.y);
    let qz = quantize(f64::from(light.position.z) + origin.z);
    let range_bits = match light.range {
        Some(range) if range > 0.0 && range.is_finite() => u64::from(range.to_bits()),
        _ => 0,
    };
    let mut h = splitmix64(kind_tag);
    h = splitmix64(h ^ qx);
    h = splitmix64(h ^ qy);
    h = splitmix64(h ^ qz);
    h = splitmix64(h ^ range_bits);
    h | 1
}

fn key_table_insert(table: &mut [u64], key: u64) {
    debug_assert_eq!(table.len(), KEY_TABLE_LEN);
    debug_assert_ne!(key, 0);
    let mut slot = (key as usize) & KEY_TABLE_MASK;
    loop {
        let entry = table[slot];
        if entry == 0 || entry == key {
            table[slot] = key;
            return;
        }
        slot = (slot + 1) & KEY_TABLE_MASK;
    }
}

fn key_table_contains(table: &[u64], key: u64) -> bool {
    debug_assert_eq!(table.len(), KEY_TABLE_LEN);
    debug_assert_ne!(key, 0);
    let mut slot = (key as usize) & KEY_TABLE_MASK;
    loop {
        let entry = table[slot];
        if entry == key {
            return true;
        }
        if entry == 0 {
            return false;
        }
        slot = (slot + 1) & KEY_TABLE_MASK;
    }
}

/// Converts `light` at frame index `i` to GPU form, applying [`SunOverride::Dim`] if matching.
#[inline]
fn gpu_light_for(i: usize, light: &RenderLight, sun_override: SunOverride) -> GpuLight {
    if let SunOverride::Dim { index, scale } = sun_override
        && i == index
    {
        let dimmed = RenderLight {
            color: light.color * scale,
            ..*light
        };
        GpuLight::new(&dimmed)
    } else {
        GpuLight::new(light)
    }
}

/// What orders `light` for keeping past [`MAX_LIGHTS`], least first.
///
/// The shadows' caster (`casts`) comes first, then directional lights. The rest follow by how far
/// `eye` is from where each reaches, nearest first: its range's sphere, or its position for a
/// light without a range. Lights kept in the prior frame (`prev_keys`) receive a hysteresis
/// discount so boundary lights do not chatter. A distance that isn't a number counts as the
/// farthest.
fn rank(
    light: &RenderLight,
    casts: bool,
    eye: Vec3,
    prev_keys: Option<&[u64]>,
    origin: DVec3,
) -> u32 {
    if casts {
        return 0;
    }
    if light.kind == RenderLightKind::Directional {
        return 1;
    }
    let reach = match light.range {
        Some(range) if !light.everywhere() => range,
        _ => 0.0,
    };
    let gap = (light.position - eye).length() - reach;
    // Written so a NaN never counts as near, as `f32::max` would make it.
    let gap = if gap.is_nan() {
        f32::INFINITY
    } else if gap > 0.0 {
        gap
    } else {
        0.0
    };
    let eff_gap = if gap.is_finite()
        && let Some(prev) = prev_keys
        && key_table_contains(prev, light_key(light, origin))
    {
        let discounted = gap * HYSTERESIS_FACTOR - HYSTERESIS_ABS;
        if discounted > 0.0 { discounted } else { 0.0 }
    } else {
        gap
    };
    // A float from 0 to infinity orders as its bits do, and 2 more fits.
    2 + eff_gap.to_bits()
}

/// Accumulates one binned light's required world-grid cell size into a 16-bin log2 stack histogram.
#[inline]
fn record_world_scale(
    position: Vec3,
    range: f32,
    eye: Vec3,
    hist: &mut [u32; WORLD_HIST_BINS],
    total: &mut u32,
    max_s: &mut f32,
) {
    let d = (position - eye).abs();
    let sx = (d.x + range) / (0.5 * WORLD_X as f32);
    let sy = (d.y + range) / (0.5 * WORLD_Y as f32);
    let sz = (d.z + range) / (0.5 * WORLD_Z as f32);
    let s = sx.max(sy).max(sz);
    if !s.is_finite() || s <= 0.0 {
        return;
    }
    *max_s = max_s.max(s);
    // Bin 0 covers (0, 0.5]; bin b (1..=14) covers (0.5 * 2^(b-1), 0.5 * 2^b]; bin 15 covers > 8192.
    let bin = if s <= 0.5 {
        0
    } else if s > 8192.0 {
        WORLD_HIST_BINS - 1
    } else {
        (libm::ceilf(libm::log2f(s * 2.0)) as usize).min(WORLD_HIST_BINS - 1)
    };
    hist[bin] += 1;
    *total += 1;
}

/// Computes the 95th-percentile outlier-resistant world-grid cell size from the 16-bin histogram.
fn finalize_world_cell_size(hist: &[u32; WORLD_HIST_BINS], total: u32, max_s: f32) -> f32 {
    if total == 0 || !max_s.is_finite() || max_s <= 0.0 {
        return 4.0;
    }
    let target = ((u64::from(total) * 95).div_ceil(100) as u32).max(1);
    let mut seen = 0u32;
    let mut p95_bound = max_s;
    for (bin, &count) in hist.iter().enumerate() {
        seen += count;
        if seen >= target {
            p95_bound = if bin + 1 < WORLD_HIST_BINS {
                0.5 * (1u32 << bin) as f32
            } else {
                max_s
            };
            break;
        }
    }
    max_s.min(p95_bound).max(0.5)
}

impl Chosen {
    /// Keeps at most [`MAX_LIGHTS`] of `lights` (applying `sun_override`) and orders them as
    /// shaders read them.
    ///
    /// Finds how far ahead of `viewpoint` the binned ones reach and where `caster` is among them.
    /// Under [`SunOverride::ReplaceDirectionals`], the replacement sun is always placed at shader
    /// index 0 and directional lights in `lights` are skipped. Past the cap it warns
    /// `renderer.too_many_draws` once a run and applies sticky hysteresis unless `cut`.
    ///
    /// # Panics
    ///
    /// - There are 2^32 lights or more.
    fn order(
        &mut self,
        lights: &[RenderLight],
        sun_override: SunOverride,
        caster: Option<Caster>,
        viewpoint: &Viewpoint,
        origin: DVec3,
        cut: bool,
    ) {
        u32::try_from(lights.len()).expect("fewer than 2^32 lights");
        let eye = viewpoint.position.as_vec3();
        let ahead = viewpoint.rotation * Vec3::NEG_Z;
        let effective_count = match sun_override {
            SunOverride::ReplaceDirectionals(_) => {
                if lights.len() < MAX_LIGHTS {
                    lights.len() + 1
                } else {
                    1 + lights
                        .iter()
                        .filter(|light| light.kind != RenderLightKind::Directional)
                        .count()
                }
            }
            SunOverride::None | SunOverride::Dim { .. } => lights.len(),
        };
        self.lights.clear();
        self.binned_scratch.clear();
        self.caster = None;
        self.reach = f32::MIN;
        let mut hist = [0u32; WORLD_HIST_BINS];
        let mut hist_total = 0u32;
        let mut max_s = 0.0_f32;

        if effective_count <= MAX_LIGHTS {
            self.has_prev_keys = false;
            match sun_override {
                SunOverride::ReplaceDirectionals(sun) => {
                    self.lights.push(GpuLight::new(&sun));
                    if let Some((_, direction, distance)) = caster {
                        self.caster = Some((0, direction, distance));
                    }
                    for light in lights {
                        if light.kind == RenderLightKind::Directional {
                            continue;
                        }
                        if light.everywhere() {
                            self.lights.push(GpuLight::new(light));
                        } else {
                            self.binned_scratch.push(GpuLight::new(light));
                            let range = light.range.expect("a light that's binned has a range");
                            let reach = ahead.dot(light.position - eye) + range;
                            self.reach = self.reach.max(reach);
                            record_world_scale(
                                light.position,
                                range,
                                eye,
                                &mut hist,
                                &mut hist_total,
                                &mut max_s,
                            );
                        }
                    }
                }
                SunOverride::None | SunOverride::Dim { .. } => {
                    for (i, light) in lights.iter().enumerate() {
                        let gpu = gpu_light_for(i, light, sun_override);
                        if light.everywhere() {
                            if let Some((cast, direction, distance)) = caster
                                && cast == i
                            {
                                self.caster = Some((self.lights.len() as u32, direction, distance));
                            }
                            self.lights.push(gpu);
                        } else {
                            debug_assert!(
                                caster.is_none_or(|(cast, ..)| cast != i),
                                "shadow casters are directional and always light everywhere"
                            );
                            self.binned_scratch.push(gpu);
                            let range = light.range.expect("a light that's binned has a range");
                            let reach = ahead.dot(light.position - eye) + range;
                            self.reach = self.reach.max(reach);
                            record_world_scale(
                                light.position,
                                range,
                                eye,
                                &mut hist,
                                &mut hist_total,
                                &mut max_s,
                            );
                        }
                    }
                }
            }
            self.everywhere = self.lights.len() as u32;
            self.lights.extend_from_slice(&self.binned_scratch);
            self.world_cell_size = finalize_world_cell_size(&hist, hist_total, max_s);
            return;
        }

        if cut {
            self.has_prev_keys = false;
        }
        if self.prev_keys.len() != KEY_TABLE_LEN {
            self.prev_keys.resize(KEY_TABLE_LEN, 0);
        }
        if self.next_keys.len() != KEY_TABLE_LEN {
            self.next_keys.resize(KEY_TABLE_LEN, 0);
        }
        self.next_keys.fill(0);
        let prev = self.has_prev_keys.then_some(self.prev_keys.as_slice());

        let past = "it keeps the shadows' caster, directional lights, then the nearest";
        too_many(
            &self.capped,
            "lights",
            (MAX_LIGHTS as u64, effective_count as u64),
            past,
        );

        self.kept.clear();
        let keep = match sun_override {
            SunOverride::ReplaceDirectionals(_) => {
                let ranked = (lights.iter().enumerate())
                    .filter(|(_, light)| light.kind != RenderLightKind::Directional)
                    .map(|(i, light)| {
                        u64::from(rank(light, false, eye, prev, origin)) << 32 | i as u64
                    });
                self.kept.extend(ranked);
                MAX_LIGHTS - 1
            }
            SunOverride::None | SunOverride::Dim { .. } => {
                let casts = caster.map(|(i, ..)| i);
                let ranked = (lights.iter().enumerate()).map(|(i, light)| {
                    u64::from(rank(light, casts == Some(i), eye, prev, origin)) << 32 | i as u64
                });
                self.kept.extend(ranked);
                MAX_LIGHTS
            }
        };
        self.kept.select_nth_unstable(keep - 1);
        self.kept.truncate(keep);
        for kept in &mut self.kept {
            *kept &= u64::from(u32::MAX);
        }
        self.kept.sort_unstable();

        if let SunOverride::ReplaceDirectionals(sun) = sun_override {
            self.lights.push(GpuLight::new(&sun));
            if let Some((_, direction, distance)) = caster {
                self.caster = Some((0, direction, distance));
            }
        }
        let map_caster = !matches!(sun_override, SunOverride::ReplaceDirectionals(_));
        for &idx in &self.kept {
            let (i, light) = (idx as usize, &lights[idx as usize]);
            if light.kind != RenderLightKind::Directional {
                key_table_insert(&mut self.next_keys, light_key(light, origin));
            }
            let gpu = gpu_light_for(i, light, sun_override);
            if light.everywhere() {
                if map_caster
                    && let Some((cast, direction, distance)) = caster
                    && cast == i
                {
                    self.caster = Some((self.lights.len() as u32, direction, distance));
                }
                self.lights.push(gpu);
            } else {
                self.binned_scratch.push(gpu);
                let range = light.range.expect("a light that's binned has a range");
                let reach = ahead.dot(light.position - eye) + range;
                self.reach = self.reach.max(reach);
                record_world_scale(
                    light.position,
                    range,
                    eye,
                    &mut hist,
                    &mut hist_total,
                    &mut max_s,
                );
            }
        }
        self.everywhere = self.lights.len() as u32;
        self.lights.extend_from_slice(&self.binned_scratch);
        self.world_cell_size = finalize_world_cell_size(&hist, hist_total, max_s);
        std::mem::swap(&mut self.prev_keys, &mut self.next_keys);
        self.has_prev_keys = true;
    }
}

/// The clusters' buffer in a frame's graph, and the pass that copies the lights to the buffer's
/// front and bins them.
pub(crate) struct ClusterPlan {
    pub(crate) buffer: BufferId,
    pass: PassId,
    /// Max binned light indices stored per cluster (at most [`MAX_CLUSTER_LIGHTS`]).
    words: u32,
    /// The light copies' words. The cluster counts and indices start after them.
    bits: u32,
    /// Word offset from the buffer's start to the world-space light grid header.
    world_offset: u32,
}

/// `Clusters` in `shaders/mesh.slang`, field for field. `Clusters` documents the fields.
///
/// The default has no clusters, so every fragment shades by every light.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct ClusterData {
    everywhere: u32,
    words: u32,
    bits: u32,
    x: Vec4,
    y: Vec4,
    w: Vec4,
    depth: Vec4,
    slice_scale: f32,
    slice_bias: f32,
    perspective: u32,
    across: u32,
    down: u32,
    slices: u32,
    world_offset: u32,
}

const _: () = {
    assert!(offset_of!(ClusterData, everywhere) == 0);
    assert!(offset_of!(ClusterData, x) == 12);
    assert!(offset_of!(ClusterData, y) == 28);
    assert!(offset_of!(ClusterData, w) == 44);
    assert!(offset_of!(ClusterData, depth) == 60);
    assert!(offset_of!(ClusterData, slice_scale) == 76);
    assert!(offset_of!(ClusterData, world_offset) == 100);
    assert!(size_of::<ClusterData>() == 104);
};

/// `BinPush` in `shaders/clusters.slang`.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct BinPush {
    right: Vec4,
    up: Vec4,
    ahead: Vec4,
    lights: u64,
    copies: u64,
    clusters: u64,
    first: u32,
    count: u32,
    words: u32,
    across: u32,
    down: u32,
    slices: u32,
    x_scale: f32,
    y_scale: f32,
    slice_scale: f32,
    slice_bias: f32,
    perspective: u32,
    light_words: u32,
    world_cell_size: f32,
    world_offset: u32,
}

const _: () = {
    assert!(offset_of!(BinPush, right) == 0);
    assert!(offset_of!(BinPush, up) == 16);
    assert!(offset_of!(BinPush, ahead) == 32);
    assert!(offset_of!(BinPush, lights) == 48);
    assert!(offset_of!(BinPush, copies) == 56);
    assert!(offset_of!(BinPush, clusters) == 64);
    assert!(offset_of!(BinPush, first) == 72);
    assert!(offset_of!(BinPush, light_words) == 116);
    assert!(offset_of!(BinPush, world_cell_size) == 120);
    assert!(offset_of!(BinPush, world_offset) == 124);
    assert!(size_of::<BinPush>() == 128);
};

impl Lighting {
    pub(crate) fn new() -> Self {
        Self {
            binning: None,
            chosen: Chosen::default(),
        }
    }

    pub(crate) fn has_pipeline(&self) -> bool {
        self.binning.is_some()
    }

    pub(crate) fn make_pipeline(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "light clusters", SPIRV, c"bin_main")
    }

    pub(crate) fn install_pipeline(&mut self, binning: ComputePipeline) {
        self.binning = Some(binning);
    }

    /// Clears sticky over-[`MAX_LIGHTS`] hysteresis history (e.g. on a camera cut).
    pub(crate) fn forget(&mut self) {
        self.chosen.has_prev_keys = false;
    }

    /// Keeps at most [`MAX_LIGHTS`] of `lights` (applying `sun_override`) and orders them as
    /// shaders read them.
    ///
    /// Finds how far ahead of `viewpoint` the binned ones reach and where the shadows' `caster` is
    /// among them. Past the cap it warns `renderer.too_many_draws` once a run and applies sticky
    /// hysteresis using origin-invariant world keys unless `cut`.
    ///
    /// # Panics
    ///
    /// - There are 2^32 lights or more.
    pub(crate) fn order(
        &mut self,
        lights: &[RenderLight],
        sun_override: SunOverride,
        caster: Option<Caster>,
        viewpoint: &Viewpoint,
        origin: DVec3,
        cut: bool,
    ) {
        let _zone = gg_core::zone!();
        self.chosen
            .order(lights, sun_override, caster, viewpoint, origin, cut);
    }

    pub(crate) fn lights(&self) -> &[GpuLight] {
        &self.chosen.lights
    }

    /// [`Lighting::lights`], for the frame's lamps to tell each where its shadow's tiles are
    /// ([`crate::lamps`]).
    pub(crate) fn lights_mut(&mut self) -> &mut [GpuLight] {
        &mut self.chosen.lights
    }

    /// Whether a point or spot light has a shadow distance, before the frame's lamps are planned.
    pub(crate) fn lamps_cast(&self) -> bool {
        (self.chosen.lights.iter()).any(|light| {
            let mut light = *light;
            light.take_shadow_distance().is_some()
        })
    }

    /// Leaves every point and spot light without a shadow, for a frame that plans no lamps.
    pub(crate) fn uncast_lamps(&mut self) {
        for light in &mut self.chosen.lights {
            light.take_shadow_distance();
        }
    }

    /// The shadows' caster among [`Lighting::lights`], as the last [`Lighting::order`] found it:
    /// its index as shaders read the lights, its unit direction and its shadow distance.
    pub(crate) fn caster(&self) -> Option<(u32, Vec3, f32)> {
        self.chosen.caster
    }

    /// Whether [`Lighting::caster`]'s light has a size, so its shadows have penumbrae.
    pub(crate) fn caster_sized(&self) -> bool {
        self.chosen
            .caster
            .is_some_and(|(at, ..)| self.chosen.lights[at as usize].sized())
    }

    /// Declares the clusters' buffer and their pass in `graph`, if a light is binned. The pass runs
    /// on the compute queue, beside the graphics passes declared between it and the first reader.
    ///
    /// # Panics
    ///
    /// - The light copies take 2^32 words or more.
    pub(crate) fn plan(&self, graph: &mut Graph) -> Option<ClusterPlan> {
        let binned = self.chosen.lights.len() as u32 - self.chosen.everywhere;
        if binned == 0 {
            return None;
        }
        let words = binned.min(MAX_CLUSTER_LIGHTS);
        let bits = size_of_val(self.chosen.lights.as_slice()) / 4;
        let bits = u32::try_from(bits).expect("the lights' copies take fewer than 2^32 words");
        let frustum_words = u64::from(CLUSTERS) * (1 + u64::from(words));
        let world_offset = u32::try_from(u64::from(bits) + frustum_words)
            .expect("the clusters' words take fewer than 2^32 words");
        let world_words = u64::from(WORLD_HEADER) + u64::from(WORLD_CELLS) * (1 + u64::from(words));
        let bytes = (u64::from(world_offset) + world_words) * 4;
        let buffer = graph.buffer("light clusters", bytes);
        let pass = (graph.compute(label!("light clusters")).on_compute_queue())
            .write_buffer(buffer)
            .add();
        Some(ClusterPlan {
            buffer,
            pass,
            words,
            bits,
            world_offset,
        })
    }

    /// Records `plan`'s pass as the frame's next.
    ///
    /// The pass copies the lights from `lights`, where the frame uploaded them, to the buffer's
    /// front. It bins them for `viewpoint` at `aspect` (width over height). Returns the lights'
    /// address for the view's shaders (the copies) and the clusters' data. Without a plan, returns
    /// `lights` and no clusters.
    pub(crate) fn bin(
        &self,
        frame: &mut Frame<'_>,
        plan: Option<&ClusterPlan>,
        lights: u64,
        viewpoint: &Viewpoint,
        aspect: f32,
    ) -> (u64, ClusterData) {
        let Some(plan) = plan else {
            let data = ClusterData {
                everywhere: self.chosen.everywhere,
                ..ClusterData::default()
            };
            return (lights, data);
        };
        let mut pass = frame.compute(plan.pass);
        let copies = pass.address(plan.buffer);
        let data = ClusterData {
            words: plan.words,
            bits: plan.bits,
            world_offset: plan.world_offset,
            ..clusters(self.chosen.everywhere, self.chosen.reach, viewpoint, aspect)
        };
        let projection = viewpoint.projection_matrix(aspect);
        let view =
            Mat4::from_rotation_translation(viewpoint.rotation, viewpoint.position.as_vec3())
                .inverse();
        let push = BinPush {
            right: view.row(0),
            up: view.row(1),
            ahead: data.depth,
            lights,
            copies,
            clusters: copies + u64::from(plan.bits) * 4,
            first: self.chosen.everywhere,
            count: self.chosen.lights.len() as u32 - self.chosen.everywhere,
            words: plan.words,
            across: ACROSS,
            down: DOWN,
            slices: SLICES,
            // Both projections are symmetric, so view-space X and Y are clip space's over these,
            // times the depth with perspective.
            x_scale: 1.0 / projection.x_axis.x,
            y_scale: 1.0 / projection.y_axis.y,
            slice_scale: data.slice_scale,
            slice_bias: data.slice_bias,
            perspective: data.perspective,
            light_words: plan.bits,
            world_cell_size: self.chosen.world_cell_size,
            world_offset: plan.world_offset,
        };
        let binning = self
            .binning
            .as_ref()
            .expect("light cluster pipeline prepared before frame");
        pass.set_pipeline(binning);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([CLUSTERS + WORLD_CELLS, 1, 1]);
        (copies, data)
    }
}

/// Returns the clusters for `viewpoint` at `aspect`, without their words.
///
/// Tiles follow the projection. With perspective, slices grow exponentially from the near plane to
/// `reach`, or to twice the near distance if that's farther. Without perspective, slices are even
/// from near to far.
fn clusters(everywhere: u32, reach: f32, viewpoint: &Viewpoint, aspect: f32) -> ClusterData {
    let clip = viewpoint.view_projection(aspect);
    let [x, y, _, w] = [0, 1, 2, 3].map(|row| clip.row(row));
    let ahead = viewpoint.rotation * Vec3::NEG_Z;
    let slices = SLICES as f32;
    let (slice_scale, slice_bias, perspective) = match viewpoint.projection {
        Projection::Perspective { near, .. } => {
            let far = reach.max(2.0 * near);
            let scale = slices / libm::log2f(far / near);
            (scale, -libm::log2f(near) * scale, 1)
        }
        Projection::Orthographic { near, far, .. } => {
            let (near, far) = (near.min(far), near.max(far));
            let scale = slices / (far - near);
            (scale, -near * scale, 0)
        }
    };
    ClusterData {
        everywhere,
        words: 0,
        bits: 0,
        // Maps clip space's -1..1 onto 0..tiles across, and down, because its Y points down.
        x: (x + w) * (0.5 * ACROSS as f32),
        y: (y + w) * (0.5 * DOWN as f32),
        w,
        depth: ahead.extend(-ahead.dot(viewpoint.position.as_vec3())),
        slice_scale,
        slice_bias,
        perspective,
        across: ACROSS,
        down: DOWN,
        slices: SLICES,
        world_offset: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use gg_core::math::Quat;

    use super::*;

    /// Where `data` puts `p`: tile across, down, and slice. It finds them like `cluster` in
    /// `shaders/model.slang`.
    fn placed(data: &ClusterData, p: Vec3) -> [f32; 3] {
        let q = p.extend(1.0);
        let w = data.w.dot(q);
        let depth = data.depth.dot(q);
        let along = if data.perspective == 1 {
            libm::log2f(depth)
        } else {
            depth
        };
        [
            data.x.dot(q) / w,
            data.y.dot(q) / w,
            along * data.slice_scale + data.slice_bias,
        ]
    }

    fn near_to(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)
    }

    /// A point light at `position`, reaching `range`.
    fn point(position: Vec3, range: Option<f32>) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Point,
            position,
            direction: Vec3::NEG_Z,
            color: Vec3::ONE,
            range,
            shadow_distance: None,
            size: 0.0,
        }
    }

    /// A directional light, casting shadows if `distance` is given.
    fn directional(distance: Option<f32>) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Directional,
            shadow_distance: distance,
            size: 0.0,
            ..point(Vec3::ZERO, None)
        }
    }

    /// The caster found among `lights`, as the frame finds it.
    fn caster_of(lights: &[RenderLight]) -> Option<Caster> {
        crate::shadow::caster(lights)
    }

    /// Up to the cap, a frame keeps every light, as shaders read them, the caster where
    /// `shader_index` puts it.
    ///
    /// Past it, of 4,196 lights it keeps 4,096: the caster, the other directional lights, then the
    /// lights nearest the eye, each list in the frame's order. A light at NaN is never the nearest.
    /// The binned lights reach as far as the kept ones do. It warns once a run.
    #[test]
    fn a_frame_keeps_the_caster_directional_lights_then_the_nearest() {
        let viewpoint = Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: FRAC_PI_2,
                near: 0.1,
            },
        };
        let ahead = |i: usize| Vec3::new(0.0, 0.0, -(i as f32));
        let mut chosen = Chosen::default();
        let few = [
            point(ahead(3), Some(1.0)),
            directional(None),
            point(ahead(2), None),
            directional(Some(50.0)),
            point(ahead(4), Some(2.0)),
        ];
        chosen.order(
            &few,
            SunOverride::None,
            caster_of(&few),
            &viewpoint,
            DVec3::ZERO,
            false,
        );
        for (i, light) in few.iter().enumerate() {
            let at = crate::light::shader_index(&few, i) as usize;
            assert_eq!(chosen.lights[at], GpuLight::new(light), "light {i}");
        }
        assert_eq!(chosen.everywhere, 3);
        let at = crate::light::shader_index(&few, 3);
        assert_eq!(chosen.caster, Some((at, Vec3::NEG_Z, 50.0)));
        assert_eq!(chosen.reach, 6.0, "the light at 4, reaching 2");
        assert!(!chosen.capped.load(std::sync::atomic::Ordering::Relaxed));

        // A light at NaN first, binned lights ever farther, then the caster last. Lights with no
        // range at 10 and a directional light at 50 light everywhere. The counts are the cap's,
        // written out, so a cap raised or dropped fails.
        const KEPT: usize = 4096;
        let count = KEPT + 100;
        let mut many: Vec<_> = (0..count).map(|i| point(ahead(i), Some(0.5))).collect();
        many[0].position = Vec3::NAN;
        many[10].range = None;
        many[50] = directional(None);
        many[count - 1] = directional(Some(50.0));
        chosen.order(
            &many,
            SunOverride::None,
            caster_of(&many),
            &viewpoint,
            DVec3::ZERO,
            false,
        );
        let everywhere = [10, 50, count - 1].map(|i| GpuLight::new(&many[i]));
        assert_eq!(chosen.lights[..3], everywhere);
        assert_eq!(
            (chosen.everywhere, chosen.caster.map(|(at, ..)| at)),
            (3, Some(2))
        );
        let nearest: Vec<_> = (1..count - 1)
            .filter(|i| ![10, 50].contains(i))
            .take(KEPT - 3)
            .collect();
        let binned: Vec<_> = nearest.iter().map(|&i| GpuLight::new(&many[i])).collect();
        assert_eq!(chosen.lights.len(), KEPT);
        assert!(chosen.lights[3..] == binned[..], "the nearest, in order");
        let farthest = *nearest.last().expect("lights kept");
        assert_eq!(chosen.reach, farthest as f32 + 0.5);
        assert!(chosen.capped.load(std::sync::atomic::Ordering::Relaxed));
    }

    /// Past [`MAX_LIGHTS`], kept lights hold steady through small camera motion and floating-origin
    /// rebases, and immediately re-select nearest lights after a cut or dropping under the cap.
    #[test]
    fn hysteresis_prevents_boundary_chatter_past_max_lights_and_resets_on_cut() {
        let view_at = |x: f64| Viewpoint {
            position: DVec3::new(x, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: FRAC_PI_2,
                near: 0.1,
            },
        };
        let mut chosen = Chosen::default();
        // 4,095 close anchor lights at x = 0, plus two boundary competitors at x = -20 and x = +20.
        let mut lights: Vec<_> = (0..MAX_LIGHTS - 1)
            .map(|i| point(Vec3::new(0.0, 0.0, -(i as f32) * 0.001), Some(0.5)))
            .collect();
        let left_idx = lights.len();
        lights.push(point(Vec3::new(-20.0, 0.0, 0.0), Some(0.5)));
        let right_idx = lights.len();
        lights.push(point(Vec3::new(20.0, 0.0, 0.0), Some(0.5)));

        // Frame 1: camera slightly left (-0.5) -> keeps left_idx, drops right_idx.
        chosen.order(
            &lights,
            SunOverride::None,
            None,
            &view_at(-0.5),
            DVec3::ZERO,
            false,
        );
        assert_eq!(chosen.lights.len(), MAX_LIGHTS);
        assert!(chosen.kept.contains(&(left_idx as u64)));
        assert!(!chosen.kept.contains(&(right_idx as u64)));

        // Frame 2: camera steps slightly right (+0.5), making right_idx closer by 1 m, well inside
        // the 15% + 2 m hysteresis band -> left_idx stays kept with zero chatter.
        chosen.order(
            &lights,
            SunOverride::None,
            None,
            &view_at(0.5),
            DVec3::ZERO,
            false,
        );
        assert!(
            chosen.kept.contains(&(left_idx as u64)),
            "hysteresis holds previously kept boundary light"
        );
        assert!(!chosen.kept.contains(&(right_idx as u64)));

        // Frame 3: floating-origin rebase shifts origin by (+500, 0, 0) and positions by (-500, 0, 0).
        // Origin-invariant world keys keep hysteresis intact across the rebase.
        let shift = DVec3::new(500.0, 0.0, 0.0);
        let rebased_lights: Vec<_> = lights
            .iter()
            .map(|l| RenderLight {
                position: l.position - shift.as_vec3(),
                ..*l
            })
            .collect();
        chosen.order(
            &rebased_lights,
            SunOverride::None,
            None,
            &view_at(0.5 - shift.x),
            shift,
            false,
        );
        assert!(
            chosen.kept.contains(&(left_idx as u64)),
            "hysteresis survives floating-origin rebase"
        );
        assert!(!chosen.kept.contains(&(right_idx as u64)));

        // Frame 4: cut resets hysteresis -> nearer right_idx immediately takes the slot.
        chosen.order(
            &rebased_lights,
            SunOverride::None,
            None,
            &view_at(0.5 - shift.x),
            shift,
            true,
        );
        assert!(
            chosen.kept.contains(&(right_idx as u64)),
            "cut resets hysteresis to nearest lights"
        );
        assert!(!chosen.kept.contains(&(left_idx as u64)));

        // Dropping to <= MAX_LIGHTS resets hysteresis state as well.
        chosen.order(
            &lights[..10],
            SunOverride::None,
            None,
            &view_at(-0.5),
            DVec3::ZERO,
            false,
        );
        assert!(!chosen.has_prev_keys);

        // Verify SunOverride::Dim and SunOverride::ReplaceDirectionals keep exact shader layout.
        let sun = RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: Vec3::NEG_Y,
            color: Vec3::new(10.0, 8.0, 6.0),
            range: None,
            shadow_distance: Some(75.0),
            size: 0.0,
        };
        let mixed = [
            point(Vec3::new(0.0, 0.0, -2.0), Some(4.0)),
            directional(Some(30.0)),
        ];
        chosen.order(
            &mixed,
            SunOverride::Dim {
                index: 1,
                scale: Vec3::new(0.5, 0.25, 0.1),
            },
            Some((1, Vec3::NEG_Z, 30.0)),
            &view_at(0.0),
            DVec3::ZERO,
            false,
        );
        let mut expected_dimmed = mixed[1];
        expected_dimmed.color *= Vec3::new(0.5, 0.25, 0.1);
        assert_eq!(chosen.lights[0], GpuLight::new(&expected_dimmed));
        assert_eq!(chosen.caster, Some((0, Vec3::NEG_Z, 30.0)));

        // ReplaceDirectionals (uncapped) puts `sun` at index 0 and drops directional lights.
        chosen.order(
            &mixed,
            SunOverride::ReplaceDirectionals(sun),
            Some((0, Vec3::NEG_Y, 75.0)),
            &view_at(0.0),
            DVec3::ZERO,
            false,
        );
        assert_eq!(chosen.lights.len(), 2);
        assert_eq!(chosen.lights[0], GpuLight::new(&sun));
        assert_eq!(chosen.lights[1], GpuLight::new(&mixed[0]));
        assert_eq!(chosen.everywhere, 1);
        assert_eq!(chosen.caster, Some((0, Vec3::NEG_Y, 75.0)));

        // ReplaceDirectionals (capped) puts `sun` at shader index 0 and drops directional lights.
        let mut many_with_dir = lights.clone();
        many_with_dir[0] = directional(Some(10.0));
        chosen.order(
            &many_with_dir,
            SunOverride::ReplaceDirectionals(sun),
            Some((0, Vec3::NEG_Y, 75.0)),
            &view_at(0.0),
            DVec3::ZERO,
            true,
        );
        assert_eq!(chosen.lights.len(), MAX_LIGHTS);
        assert_eq!(chosen.lights[0], GpuLight::new(&sun));
        assert_eq!(chosen.everywhere, 1);
        assert_eq!(chosen.caster, Some((0, Vec3::NEG_Y, 75.0)));
    }

    /// The clusters span the view: its top left is at the first tile, its bottom right past the
    /// last. With perspective, the near plane is at the first slice, and the lights' reach (at
    /// least twice the near distance) is past the last. Each doubling of distance gets the same
    /// number of slices. Without perspective, near to far is cut in even slices.
    #[test]
    fn clusters_span_the_view() {
        let aspect = 16.0 / 9.0;
        let viewpoint = Viewpoint {
            position: DVec3::new(1.0, 2.0, 3.0),
            rotation: Quat::from_rotation_y(0.5),
            projection: Projection::Perspective {
                fov: FRAC_PI_2,
                near: 0.5,
            },
        };
        let ahead = viewpoint.rotation * Vec3::NEG_Z;
        let right = viewpoint.rotation * Vec3::X;
        let up = viewpoint.rotation * Vec3::Y;
        // A quarter turn from bottom to top: at a distance ahead, the view reaches as far up, and
        // `aspect` times as far across.
        let seen = |depth: f32, across: f32, upward: f32| {
            let off = right * (across * depth * aspect) + up * (upward * depth);
            viewpoint.position.as_vec3() + ahead * depth + off
        };
        let data = clusters(3, 32.0, &viewpoint, aspect);
        assert_eq!(data.everywhere, 3);
        assert!(near_to(
            placed(&data, seen(0.5, -1.0, 1.0)),
            [0.0, 0.0, 0.0]
        ));
        assert!(near_to(
            placed(&data, seen(32.0, 1.0, -1.0)),
            [16.0, 9.0, 24.0]
        ));
        // Six doublings from 0.5 to 32, four slices each: twelve slices in, three doublings.
        assert!(near_to(
            placed(&data, seen(4.0, 0.0, 0.0)),
            [8.0, 4.5, 12.0]
        ));
        let short = clusters(0, 0.6, &viewpoint, aspect);
        assert!(near_to(
            placed(&short, seen(1.0, 0.0, 0.0)),
            [8.0, 4.5, 24.0]
        ));
        let orthographic = Viewpoint {
            projection: Projection::Orthographic {
                height: 4.0,
                near: -2.0,
                far: 10.0,
            },
            ..viewpoint
        };
        let seen = |depth: f32, across: f32, upward: f32| {
            let off = right * (across * 2.0 * aspect) + up * (upward * 2.0);
            viewpoint.position.as_vec3() + ahead * depth + off
        };
        let data = clusters(0, 32.0, &orthographic, aspect);
        assert!(near_to(
            placed(&data, seen(-2.0, -1.0, 1.0)),
            [0.0, 0.0, 0.0]
        ));
        assert!(near_to(
            placed(&data, seen(10.0, 1.0, -1.0)),
            [16.0, 9.0, 24.0]
        ));
        assert!(near_to(
            placed(&data, seen(4.0, 0.0, 0.0)),
            [8.0, 4.5, 12.0]
        ));
    }

    /// Far outlier lights do not blow up the world-space light grid's cell size, tiny ranges stay
    /// floored at 0.5, tight scenes keep their exact max scale, and scenes without binned lights
    /// fall back to 4.0.
    #[test]
    fn world_grid_cell_size_ignores_far_outliers() {
        let viewpoint = Viewpoint {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            projection: Projection::Perspective {
                fov: FRAC_PI_2,
                near: 0.1,
            },
        };
        let mut chosen = Chosen::default();

        // No binned lights -> default 4.0.
        chosen.order(
            &[directional(None)],
            SunOverride::None,
            None,
            &viewpoint,
            DVec3::ZERO,
            false,
        );
        assert_eq!(chosen.world_cell_size, 4.0);

        // 50 local point lights within 8 m (range 2 m -> s <= 1.25) plus 2 extreme outliers at
        // 10,000 m (range 50 m -> s ~ 1256). The 95th-percentile bin caps cell size at <= 2.0.
        let mut with_outliers: Vec<_> = (0..50)
            .map(|i| point(Vec3::new((i % 10) as f32 * 0.8, 0.0, 0.0), Some(2.0)))
            .collect();
        with_outliers.push(point(Vec3::new(10_000.0, 0.0, 0.0), Some(50.0)));
        with_outliers.push(point(Vec3::new(-10_000.0, 0.0, 0.0), Some(50.0)));
        chosen.order(
            &with_outliers,
            SunOverride::None,
            None,
            &viewpoint,
            DVec3::ZERO,
            false,
        );
        assert!(
            (0.5..=2.0).contains(&chosen.world_cell_size),
            "outliers expanded world_cell_size to {}",
            chosen.world_cell_size
        );

        // Tiny local cluster floors at 0.5.
        let tiny = [point(Vec3::new(0.1, 0.0, 0.0), Some(0.2))];
        chosen.order(
            &tiny,
            SunOverride::None,
            None,
            &viewpoint,
            DVec3::ZERO,
            false,
        );
        assert_eq!(chosen.world_cell_size, 0.5);

        // Clean scene without outliers keeps tight max_s (|20| + 4) / 8 = 3.0.
        let clean = [point(Vec3::new(20.0, 0.0, 0.0), Some(4.0))];
        chosen.order(
            &clean,
            SunOverride::None,
            None,
            &viewpoint,
            DVec3::ZERO,
            false,
        );
        assert_eq!(chosen.world_cell_size, 3.0);
    }
}
