//! Bounce light: probes round what the view shows nearest that trace the world, whose light lit
//! shading takes from all around in place of the sky's.
//!
//! `shaders/bounce.slang` defines how shading reads the probes and how their atlases store them.
//! This module places the cascades, schedules probe updates, and plans and records the compute
//! passes before the view's each frame that takes bounce light:
//!
//! 1. **`bounce light clear`** (only when images were freshly allocated) zeroes all three probe
//!    atlases (`probes.slang`'s `clear_main`).
//! 2. **`bounce light entering`** (only when `cascade_mask != 0`) resets newly wrapped or reset
//!    cells in the states atlas (`probes.slang`'s `entering_main`).
//! 3. **`bounce light schedule`** deterministically selects up to `pair_budget` pairs into
//!    `selected` and writes stats into `control` (`probes.slang`'s `schedule_main`).
//! 4. **`bounce light ways`** picks the ways of [`AIMED_RAYS`] rays round the lamps that light a
//!    probe most (`probes.slang`'s `ways_main`).
//! 5. **`bounce light rays`** traces [`RAYS`] primary rays, those aimed, and [`NEE_RAYS`] emitter NEE
//!    rays per probe through [`TracedScene`] (`trace.slang`'s `probes_main` / `probes_walk_main`).
//! 6. **`bounce light states`** updates probe offsets and active/OFF states before blending and
//!    packs per-half flags into `selected.y` (`probes.slang`'s `states_main`).
//! 7. **`bounce light irradiance`** and **`bounce light distances`** blend rays for active probes
//!    into the irradiance and distance atlases (`probes.slang`'s `irradiance_main`,
//!    `distances_main`).
//!
//! The cascades anchor camera-forward using a damped near-median depth focus ([`Focus`]), which
//! **`bounce light focus`** computes in post passes (`shaders/focus.slang`) and reads back two
//! frames later.
//!
//! All pre-submit preparation is pure (`&self`, `&Images`); persistent pass and image state mutates
//! only in [`BounceLightPass::updated`] after `frame.submit()` succeeds.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::{DVec3, IVec3, Mat4, Vec3, Vec4, libm};
use gg_core::{Result, label};
use gg_gpu::{
    BufferId, Compute, ComputePass, ComputePipeline, Device, Frame, Graph, ImageId, PassId,
    StorageImage, Target,
};

use crate::light::GpuLight;
use crate::mesh::{FrameData, MeshPass};
use crate::sky::Source;
use crate::trace::{QUERIED, TraceData, TracePush, WALKED};
use crate::traced::TracedScene;
use crate::{Atmosphere, Draws};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/probes.spv"));
static FOCUS_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/focus.spv"));

/// Light that bounces off the view's models into shade via cascades of irradiance probes.
///
/// Each probe holds the light reaching it from every way, from rays traced a few frames apart.
/// Lit shading takes it in place of the sky's light, diffused and reflected, so what's covered
/// loses the sky it can't see and gains the light round it. Only models bounce light or cover:
/// not sprites or games' shaders (skinned meshes are traced under ray queries, not walked BVHs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BounceLight {
    /// World units between neighboring probes nearest what the view shows.
    ///
    /// 1 by default, for rooms a few meters across. Light varies no faster than half this, which is
    /// how far apart they stand where the view looks near. Where it looks far, they stand farther
    /// apart by octaves, as the view's width there asks.
    /// If it isn't positive and finite, nothing bounces and none of the passes run.
    pub spacing: f32,
}

impl Default for BounceLight {
    fn default() -> Self {
        Self { spacing: 1.0 }
    }
}

impl BounceLight {
    /// Whether it lights anything: its spacing is positive and finite.
    pub(crate) fn lights(&self) -> bool {
        self.spacing.is_finite() && self.spacing > 0.0
    }
}

/// Probes across, up and deep in a cascade, and cascades: `PROBES` and `PROBE_CASCADES` in
/// `shaders/mesh.slang`.
pub(crate) const PROBES: [i32; 3] = [24, 12, 24];
pub(crate) const CASCADES: usize = 4;

/// The most of ambient occlusion's radius with bounce light, in cells of the cascade that lights a point.
///
/// Probes stand 0.2 cells off walls, and find what hides light from farther off than half a cell.
pub(crate) const OCCLUSION_CELLS: f32 = 0.5;

/// The images bounce light keeps: irradiance, distances and states.
pub(crate) const TARGETS: usize = 3;

/// Buffer readback name for the view's near-median focus ([`Readbacks::from_frame`]).
pub(crate) const FOCUS: &str = "bounce light focus";

/// Buffer readback name for scheduler control counters ([`Readbacks::from_frame`]).
pub(crate) const CONTROL: &str = "bounce light control";

/// Probes and pairs per cascade, and total pairs across all cascades.
const PROBES_PER_CASCADE: u32 = (PROBES[0] * PROBES[1] * PROBES[2]) as u32;
const PAIRS: u32 = PROBES_PER_CASCADE / 2;
const TOTAL_PAIRS: u32 = PAIRS * CASCADES as u32;

/// Primary rays and emitter NEE rays traced per probe update (`RAYS` and `NEE_RAYS` in
/// `shaders/bounce.slang`).
const RAYS: u32 = 64;
const NEE_RAYS: u32 = 16;
/// Rays aimed round the lamps per probe update besides, and the lamps: `AIMED_RAYS` and `LAMPS_ROUND`
/// there.
const AIMED_RAYS: u32 = 16;
const LAMPS_ROUND: u32 = 4;

/// Base pairs updated per frame through ray queries and walked hierarchies.
const QUERIED_PAIRS: u32 = 512;
const WALKED_PAIRS: u32 = 256;

/// How many times the base budget a frame updates while probes that came in warm, while they look for
/// light that changed, and for most of [`REFINES`]. A walk through Sponza at 4.8 units a second needs it
/// all: a tenth of the view's bounce light is at least 12% off with it, and 29% with twice the base
/// budget.
const BURST_MULTIPLIER: u32 = 3;
/// How many times the base budget a frame updates from a reset of every probe until they've settled:
/// they're warm, and have had [`UNSEEN_REFINES`]. The view shows no light worth keeping till then, so
/// what matters is how few frames that takes: about 45.
const RESET_MULTIPLIER: u32 = 12;
/// The updates probes have past a reset's warming at a raised budget. The 10 that warm them leave their
/// light uneven by several percent, and these take that to about 2%.
const REFINES: f32 = 22.0;
/// How many of those come before the probes count as settled, which is when a fade over the cut lifts.
/// Light moves most in these. With 12, a view hardly moves less once it shows, and is dark for longer.
const UNSEEN_REFINES: f32 = 6.0;
/// The pairs that frames' budgets add up to by which every probe has entered after a reset: some enter
/// twice, and others scroll in meanwhile.
const SWEEP_PAIRS: u32 = 3 * TOTAL_PAIRS;
/// The pairs they add up to by which a reset's probes are warm, however many are on: past the sweep, the
/// 9 updates that take one from its first to `WARM_AGE` (`shaders/bounce.slang`).
const RESET_PAIRS: u32 = SWEEP_PAIRS + 9 * TOTAL_PAIRS;
/// The most pairs a frame updates: a cascade's.
const MOST_PAIRS: u32 = PAIRS;
/// The frames a raised budget lasts at least, after a cut, a finished load or an octave step.
const BURST_FRAMES: u32 = 6;

/// The pairs of probes that may enter or warm while the rest count as settled: those that turn on in
/// open air once a ray finds something thin near them. Each warms unseen (`probe_maturity` in
/// `shaders/bounce.slang`).
const FEW_PAIRS: u32 = TOTAL_PAIRS / 256;

/// The most updates a probe's running mean holds, while nothing changes: `MOST_HISTORY` in
/// `shaders/bounce.slang`. Its newest update then weighs 0.8% of it.
const MOST_HISTORY: u32 = 256;

/// The most updates a probe's running mean holds in a world that changes, so that each new one
/// weighs 2.5% (`NEWER` in `shaders/probes.slang`) and light that's gone fades in about 40.
const LIVE_HISTORY: u32 = 83;

/// Rounds in which probes look for new light after the lights or the meshes change: the first finds
/// the lights' own, and the others what bounces of it. By a model of a white room, 4 leave it within 1% of
/// where a lamp that dims by 15% takes it, and 3% where that's 40%.
const RELIT_ROUNDS: u32 = 4;

/// The frames that probes found relit warm for at least, before how many still do is read back.
const RELIT_LEAST: u32 = 6;

/// Bits of `ProbesUpdate::relit`: what probes do after the lights or the scene change, as
/// `shaders/bounce.slang` says.
const RELIT_LOOKS: u32 = 1;
const RELIT_WARMS: u32 = 2;
const RELIT_FOLLOWS: u32 = 4;
const RELIT_REBUILT: u32 = 8;
const RELIT_WAITS: u32 = 16;

/// The share of the sun's light that must come, go or turn within a round for probes to look for it by new
/// rays. Those that missed its patch before can't say what changed.
const SUN_JUMPS: f32 = 0.2;

/// Atlas dimensions in texels: irradiance over the guides (`768x4608`), distances (`768x4608`), states
/// over two texels a probe of what its last rays found (`96x864`).
const SIZES: [[u32; 2]; TARGETS] = [
    [
        96 * IRRADIANCE_TILE,
        2 * 72 * IRRADIANCE_TILE * CASCADES as u32,
    ],
    [48 * 16, 72 * 16 * CASCADES as u32],
    [96, 3 * 72 * CASCADES as u32],
];

/// Workgroup side in `probes.slang`'s `clear_main` (`[numthreads(8, 8, 1)]`).
const CLEAR_GROUP: u32 = 8;
/// Texels a side of a probe's irradiance and of its guide (`IRRADIANCE_TILE` in
/// `shaders/bounce.slang`).
const IRRADIANCE_TILE: u32 = 8;

/// Workgroup threads in `probes.slang`'s `entering_main` (`[numthreads(64, 1, 1)]`).
const ENTERING_GROUP: u32 = 64;

/// Indices into the 4-word GPU control counter
/// (`{ selected_pairs, unsettled_pairs, active_pairs, entering_pairs }`).
const CONTROL_ENTERING_INDEX: usize = 1;
const CONTROL_ACTIVE_INDEX: usize = 2;
const CONTROL_RAW_ENTERING_INDEX: usize = 3;

/// `ProbesData::flags` bit 0: scene has a sky (`PROBE_FLAG_HAS_SKY` in `shaders/bounce.slang`).
const PROBES_FLAG_HAS_SKY: u32 = 1;
/// `ProbesData::flags` bit 1: the probes that a full reset started over are warm, so view shading hides
/// newly scrolled ones until their warming passes average out (`PROBE_FLAG_MATURE_ONLY` in
/// `shaders/bounce.slang`).
const PROBES_FLAG_MATURE_ONLY: u32 = 2;

/// [`ProbesData::flags`] bit 2: the frame's ambient occlusion is the gather's light
/// ([`near`](crate::near)), which stands in for the probes' on what's opaque.
pub(crate) const PROBES_FLAG_NEAR: u32 = 4;

/// Focus histogram bins, stride and workgroup side (`BINS`, `STRIDE`, `GROUP` in `focus.slang`).
const FOCUS_BINS: u64 = 96;
const STRIDE: u32 = 8;
const GROUP: u32 = 8;

/// Exponential damping factor for focus distance and point (`lerp(prev, seen, FOCUS_DAMP)`).
const FOCUS_DAMP: f64 = 0.15;

/// Cell-stray hysteresis before a cascade shifts, in cells from its center cell's middle.
const STRAY: f64 = 0.75;

/// Symmetric octave hysteresis before `grown` steps by at most `±1`.
const OCTAVE_HYSTERESIS: f64 = 0.75;

/// Signed octave bounds for cascade spacing (`spacing * 2^grown`): half the scene's
/// [`BounceLight::spacing`] at the least, for what the view shows near.
const MIN_GROWN: i32 = -1;
const MAX_GROWN: i32 = 14;

/// Bounce light's probes as frame shaders read them: `Probes` in `shaders/mesh.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct ProbesData {
    /// Cascade corner in frame space (`xyz`) and spacing (`w`, 0 = inactive).
    pub(crate) corners: [Vec4; CASCADES],
    /// Toroidal wrap origin (`xyz` in `0..PROBES`) and image cascade slot (`w` in `0..4`).
    pub(crate) wraps: [[u32; 4]; CASCADES],
    /// Bindless sampled irradiance texture slot (0 = bounce light inactive).
    pub(crate) irradiance: u32,
    /// Bindless sampled distances texture slot.
    pub(crate) distances: u32,
    /// Bindless sampled states texture slot.
    pub(crate) states: u32,
    /// Bit 0 = `has_sky`, bit 1 = `mature_only`.
    pub(crate) flags: u32,
}

const _: () = {
    assert!(size_of::<ProbesData>() == 144);
    assert!(offset_of!(ProbesData, corners) == 0);
    assert!(offset_of!(ProbesData, wraps) == 64);
    assert!(offset_of!(ProbesData, irradiance) == 128);
    assert!(offset_of!(ProbesData, distances) == 132);
    assert!(offset_of!(ProbesData, states) == 136);
    assert!(offset_of!(ProbesData, flags) == 140);
};

/// Per-frame probe update parameters: `ProbeUpdate` in `shaders/bounce.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, NoUninit)]
pub(crate) struct ProbesUpdate {
    /// Cell delta per cascade (`xyz`), and `w = 1` for a full cascade reset, or 2 for the one that was
    /// the coarsest until now.
    pub(crate) moved: [[i32; 4]; CASCADES],
    /// Toroidal wrap origin (`xyz`) and image cascade slot (`w` in `0..4`).
    pub(crate) wraps: [[u32; 4]; CASCADES],
    /// Cascade corners in frame space (`xyz`) and spacing (`w`, 0 = inactive).
    pub(crate) corners: [Vec4; CASCADES],
    /// The exposure an emission of 1 shows as 1 at, which emission is divided by.
    pub(crate) emission_exposure: f32,
    /// 1 when previous-frame probes hold valid light to bounce, else 0.
    pub(crate) bouncing: u32,
    /// Deterministic RNG seed.
    pub(crate) seed: u32,
    /// Maximum pairs scheduled this frame.
    pub(crate) pair_budget: u32,
    /// Round-robin start pair index in `0..TOTAL_PAIRS`, or while probes look for new light,
    /// how many pairs did so.
    pub(crate) cursor: u32,
    /// Periodic recheck phase in `0..8`.
    pub(crate) recheck_phase: u32,
    /// Bindless storage texture slot for irradiance.
    pub(crate) irradiance_storage: u32,
    /// Bindless storage texture slot for distances.
    pub(crate) distances_storage: u32,
    /// Bindless storage texture slot for states.
    pub(crate) states_storage: u32,
    /// Bindless sampled texture slot for irradiance.
    pub(crate) irradiance_sampled: u32,
    /// Bindless sampled texture slot for distances.
    pub(crate) distances_sampled: u32,
    /// Bindless sampled texture slot for states.
    pub(crate) states_sampled: u32,
    /// Emitter triangle count for probe NEE.
    pub(crate) emitter_count: u32,
    /// How many updates a probe remembers, at most [`MOST_HISTORY`].
    pub(crate) history: u32,
    /// [`RELIT_LOOKS`] and [`RELIT_WARMS`], by turns after the lights or the scene change, and other
    /// such bits, else 0.
    pub(crate) relit: u32,
    /// Of `pair_budget`, the pairs that settled probes may take.
    pub(crate) steady_budget: u32,
}

const _: () = {
    assert!(size_of::<ProbesUpdate>() == 256);
    assert!(offset_of!(ProbesUpdate, moved) == 0);
    assert!(offset_of!(ProbesUpdate, wraps) == 64);
    assert!(offset_of!(ProbesUpdate, corners) == 128);
    assert!(offset_of!(ProbesUpdate, emission_exposure) == 192);
    assert!(offset_of!(ProbesUpdate, bouncing) == 196);
    assert!(offset_of!(ProbesUpdate, seed) == 200);
    assert!(offset_of!(ProbesUpdate, pair_budget) == 204);
    assert!(offset_of!(ProbesUpdate, cursor) == 208);
    assert!(offset_of!(ProbesUpdate, recheck_phase) == 212);
    assert!(offset_of!(ProbesUpdate, irradiance_storage) == 216);
    assert!(offset_of!(ProbesUpdate, distances_storage) == 220);
    assert!(offset_of!(ProbesUpdate, states_storage) == 224);
    assert!(offset_of!(ProbesUpdate, irradiance_sampled) == 228);
    assert!(offset_of!(ProbesUpdate, distances_sampled) == 232);
    assert!(offset_of!(ProbesUpdate, states_sampled) == 236);
    assert!(offset_of!(ProbesUpdate, emitter_count) == 240);
    assert!(offset_of!(ProbesUpdate, history) == 244);
    assert!(offset_of!(ProbesUpdate, relit) == 248);
    assert!(offset_of!(ProbesUpdate, steady_budget) == 252);
};

/// Push constants for `probes.slang` passes and target of `TracePush::probes`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, NoUninit)]
pub(crate) struct ProbesPush {
    /// Device address of [`ProbesUpdate`].
    pub(crate) update: u64,
    /// Device address of the primary ray results buffer.
    pub(crate) rays: u64,
    /// Device address of the emitter NEE ray buffer.
    pub(crate) nee: u64,
    /// Device address of the scheduled pairs buffer.
    pub(crate) selected: u64,
    /// Device address of the 16-byte control counters buffer.
    pub(crate) control: u64,
    /// Bitmask of cascades needing `entering_main`.
    pub(crate) cascade_mask: u32,
    pub(crate) _pad: u32,
    /// Device address of the frame's data, for the irradiance pass.
    pub(crate) frame: u64,
}

const _: () = {
    assert!(size_of::<ProbesPush>() <= 128);
    assert!(size_of::<ProbesPush>() == 56);
    assert!(offset_of!(ProbesPush, update) == 0);
    assert!(offset_of!(ProbesPush, rays) == 8);
    assert!(offset_of!(ProbesPush, nee) == 16);
    assert!(offset_of!(ProbesPush, selected) == 24);
    assert!(offset_of!(ProbesPush, control) == 32);
    assert!(offset_of!(ProbesPush, cascade_mask) == 40);
    assert!(offset_of!(ProbesPush, _pad) == 44);
};

/// `FocusPush` in `shaders/focus.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct FocusPush {
    world_from_clip: Mat4,
    eye: [f32; 3],
    depth: u32,
    size: [u32; 2],
    bins: u64,
    focus: u64,
    unused: [u32; 2],
}

const _: () = {
    assert!(size_of::<FocusPush>() <= 128);
    assert!(size_of::<FocusPush>() == 112);
    assert!(offset_of!(FocusPush, world_from_clip) == 0);
    assert!(offset_of!(FocusPush, eye) == 64);
    assert!(offset_of!(FocusPush, depth) == 76);
    assert!(offset_of!(FocusPush, size) == 80);
    assert!(offset_of!(FocusPush, bins) == 88);
    assert!(offset_of!(FocusPush, focus) == 96);
    assert!(offset_of!(FocusPush, unused) == 104);
};

/// Cascade probe volume snapped to integer world cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Volume {
    /// Each cascade's first cell, in integer cells of its spacing from the world origin.
    corners: [IVec3; CASCADES],
    /// Requested base spacing from [`BounceLight::spacing`].
    spacing: f32,
    /// Signed octave exponent in `[MIN_GROWN, MAX_GROWN]`; cascade `c` spacing is
    /// `spacing * 2^(grown + c)`.
    grown: i32,
    /// Image atlas cascade slot (`0..4`) owned by each logical cascade.
    slots: [u32; CASCADES],
}

/// Cascade index of `last` whose spacing equals logical `cascade` at `grown`, if any.
fn renamed(grown: i32, last: &Volume, cascade: usize) -> Option<usize> {
    let from = cascade as i64 + i64::from(grown) - i64::from(last.grown);
    usize::try_from(from).ok().filter(|&from| from < CASCADES)
}

impl Volume {
    /// Fits the cascade volume around the damped focus point (or `eye`) in world space.
    ///
    /// - Uses `±0.75` octave hysteresis and clamps transitions from `last` to at most `±1` octave
    ///   within `[MIN_GROWN, MAX_GROWN]`, rotating atlas slots so 3 of 4 cascades preserve their
    ///   probes on every step.
    /// - Centers each cascade on `origin + focus_point.unwrap_or(eye)` snapped in `f64` to whole
    ///   world cells with [`STRAY`] hysteresis, so Cascade 0 stays centered on what the view shows.
    /// - Takes `guess` as its octave where neither `last` nor `damped_dist` tells.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a different fact about the view, from a different place"
    )]
    pub(crate) fn fit(
        light: BounceLight,
        origin: DVec3,
        eye: DVec3,
        focus_point: Option<DVec3>,
        damped_dist: Option<f64>,
        width: f64,
        last: Option<&Volume>,
        guess: i32,
    ) -> Self {
        let base_spacing = f64::from(light.spacing);
        let held = last.map_or(guess, |last| last.grown);
        let grown = match damped_dist {
            Some(dist) if dist.is_finite() && dist > 0.0 && width.is_finite() && width > 0.0 => {
                // Size against the coarsest cascade's smaller vertical extent (96 cells of the
                // finest) so the focused scene stays inside it, away from `edge_fade`.
                let across = f64::from(PROBES[1] << (CASCADES - 1)) * base_spacing;
                let octaves = libm::log2(dist * width / across);
                if !octaves.is_finite() {
                    held
                } else if let Some(last) = last {
                    let base = f64::from(last.grown);
                    if octaves > base + OCTAVE_HYSTERESIS {
                        (last.grown + 1).min(MAX_GROWN)
                    } else if octaves < base - OCTAVE_HYSTERESIS {
                        (last.grown - 1).max(MIN_GROWN)
                    } else {
                        last.grown
                    }
                } else {
                    libm::round(octaves).clamp(f64::from(MIN_GROWN), f64::from(MAX_GROWN)) as i32
                }
            }
            _ => held,
        };
        let center = focus_point.filter(|point| point.is_finite()).unwrap_or(eye);
        let world_center = origin + center;
        let half = IVec3::from_array(PROBES.map(|probes| probes / 2));
        let corners = std::array::from_fn(|cascade| {
            let apart = base_spacing * libm::exp2(f64::from(grown + cascade as i32));
            let cells = world_center / apart;
            let mut middle = cells.floor();
            let kept = last.and_then(|last| {
                renamed(grown, last, cascade).map(|from| (last.corners[from] + half).as_dvec3())
            });
            if let Some(kept) = kept {
                let near = (cells - (kept + 0.5)).abs().cmple(DVec3::splat(STRAY));
                middle = DVec3::select(near, kept, middle);
            }
            let most = f64::from(i32::MAX / 2);
            IVec3::new(
                middle.x.clamp(-most, most) as i32,
                middle.y.clamp(-most, most) as i32,
                middle.z.clamp(-most, most) as i32,
            ) - half
        });
        let mut slots = [u32::MAX; CASCADES];
        if let Some(last) = last {
            for (cascade, slot) in slots.iter_mut().enumerate() {
                if let Some(from) = renamed(grown, last, cascade) {
                    *slot = last.slots[from];
                }
            }
        }
        let taken = slots;
        let mut free = (0..CASCADES as u32).filter(|slot| !taken.contains(slot));
        for slot in slots.iter_mut().filter(|slot| **slot == u32::MAX) {
            *slot = free.next().expect("as many slots as cascades");
        }
        Self {
            corners,
            spacing: light.spacing,
            grown,
            slots,
        }
    }

    /// World units between neighboring probes of `cascade`.
    pub(crate) fn spacing(&self, cascade: usize) -> f32 {
        (f64::from(self.spacing) * libm::exp2(f64::from(self.grown + cascade as i32))) as f32
    }

    /// Cell delta of each cascade from `last`, or `None` for a cascade that resets.
    fn moved(&self, last: &Volume) -> [Option<IVec3>; CASCADES] {
        std::array::from_fn(|cascade| {
            renamed(self.grown, last, cascade)
                .map(|from| self.corners[cascade] - last.corners[from])
        })
    }

    /// GPU representation in frame space relative to `origin`.
    fn data(&self, origin: DVec3, images: [u32; TARGETS], has_sky: bool) -> ProbesData {
        let mut data = ProbesData {
            irradiance: images[0],
            distances: images[1],
            states: images[2],
            flags: if has_sky { PROBES_FLAG_HAS_SKY } else { 0 },
            ..ProbesData::default()
        };
        for cascade in 0..CASCADES {
            let spacing = self.spacing(cascade);
            let first = (self.corners[cascade].as_dvec3() + 0.5) * f64::from(spacing) - origin;
            let first = first.as_vec3();
            data.corners[cascade] = Vec4::new(first.x, first.y, first.z, spacing);
            let wraps = self.corners[cascade].to_array();
            data.wraps[cascade] = [
                wraps[0].rem_euclid(PROBES[0]) as u32,
                wraps[1].rem_euclid(PROBES[1]) as u32,
                wraps[2].rem_euclid(PROBES[2]) as u32,
                self.slots[cascade],
            ];
        }
        data
    }
}

/// Camera and world parameters for a frame that uses bounce light.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    /// The frame's number.
    pub(crate) number: u64,
    /// The frame's floating origin in world space.
    pub(crate) origin: DVec3,
    /// Eye position relative to `origin` (frame space).
    pub(crate) eye: DVec3,
    /// Horizontal view width one unit in front of the eye (`2 * tan(fov_x / 2)`).
    pub(crate) width: f64,
    /// Whether this frame cuts and forgets temporal probe history.
    pub(crate) cut: bool,
    /// Whether a sky (atmosphere or image sky) lights the scene.
    pub(crate) has_sky: bool,
}

/// Completed GPU readbacks copied from [`Frame::buffer_read`] before `frame.submit()`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Readbacks {
    /// `(frame_number, [mean_x, mean_y, mean_z, point_count])` from [`FOCUS`].
    pub(crate) focus: Option<(u64, [f32; 4])>,
    /// `(frame_number, [selected, unsettled_pairs, active_pairs, entering_pairs])` from [`CONTROL`].
    pub(crate) control: Option<(u64, [u32; 4])>,
}

impl Readbacks {
    /// Parses completed [`FOCUS`] and [`CONTROL`] buffer readbacks from `frame`.
    pub(crate) fn from_frame(frame: &Frame<'_>) -> Self {
        Self {
            focus: parse_f32x4(frame.buffer_read(FOCUS)),
            control: parse_u32x4(frame.buffer_read(CONTROL)),
        }
    }
}

/// Parses a 16-byte buffer readback into four `f32` words.
fn parse_f32x4((frame, bytes): (u64, &[u8])) -> Option<(u64, [f32; 4])> {
    if frame == 0 {
        return None;
    }
    let words = bytes.as_chunks::<4>().0.first_chunk::<4>()?;
    Some((frame, words.map(f32::from_ne_bytes)))
}

/// Parses a 16-byte buffer readback into four `u32` words.
fn parse_u32x4((frame, bytes): (u64, &[u8])) -> Option<(u64, [u32; 4])> {
    if frame == 0 {
        return None;
    }
    let words = bytes.as_chunks::<4>().0.first_chunk::<4>()?;
    Some((frame, words.map(u32::from_ne_bytes)))
}

/// Exponentially damped near-median view focus tracked in frame space across frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Focus {
    /// Recent submitted frames' `(frame_number, frame_space_eye)`.
    eyes: [(u64, DVec3); 4],
    /// Highest frame number committed via [`Focus::saw`].
    last_seen: u64,
    /// Earliest frame number whose focus readback counts (advances on cuts).
    since: u64,
    /// Damped focus point in frame space.
    point: Option<DVec3>,
    /// Damped focus distance from the eye in world units.
    damped_dist: Option<f64>,
}

impl Focus {
    /// Records that `seen.number` submitted from frame-space `seen.eye`, resetting on cuts or full
    /// probe resets so pre-reset focus reads cannot shift post-load cascade placement.
    fn saw(&mut self, seen: Seen, reset: bool) {
        if seen.cut || reset {
            self.since = seen.number;
            self.point = None;
            self.damped_dist = None;
        }
        self.last_seen = self.last_seen.max(seen.number);
        self.eyes[(seen.number % 4) as usize] = (seen.number, seen.eye);
    }

    /// Resets focus state immediately on a cut so skipped frames never accept pre-cut reads.
    fn cut(&mut self) {
        self.since = self.last_seen.saturating_add(1);
        self.point = None;
        self.damped_dist = None;
    }

    /// Takes the focus along as the view jumps to frame-space `eye`, dropping reads from before.
    /// Returns how far it jumped.
    ///
    /// The view there likely looks about as far, and damping would leave the finest probes behind.
    fn jumped(&mut self, eye: DVec3) -> DVec3 {
        let by = eye - self.eyes[(self.last_seen % 4) as usize].1;
        if let Some(point) = &mut self.point {
            *point += by;
        }
        self.since = self.last_seen.saturating_add(1);
        by
    }

    /// Rebases frame-space focus point and saved eyes when the floating origin shifts by `by`.
    fn moved(&mut self, by: Vec3) {
        let shift = by.as_dvec3();
        if let Some(point) = &mut self.point {
            *point -= shift;
        }
        for (number, eye) in &mut self.eyes {
            if *number != 0 {
                *eye -= shift;
            }
        }
    }

    /// Applies a focus readback from `frame`, snapping on first read or damping with [`FOCUS_DAMP`].
    fn apply(&mut self, frame: u64, [x, y, z, points]: [f32; 4]) {
        let from_eye = DVec3::new(f64::from(x), f64::from(y), f64::from(z));
        // NaN fails `>` too.
        let found = points > 0.0 && from_eye.is_finite();
        if frame == 0 || frame < self.since || !found {
            return;
        }
        let Some(&(_, eye)) = self.eyes.iter().find(|&&(number, _)| number == frame) else {
            return;
        };
        let seen_point = eye + from_eye;
        let seen_dist = from_eye.length();
        match (self.point, self.damped_dist) {
            (Some(prev_point), Some(prev_dist)) => {
                self.point = Some(prev_point.lerp(seen_point, FOCUS_DAMP));
                self.damped_dist = Some(prev_dist + (seen_dist - prev_dist) * FOCUS_DAMP);
            }
            _ => {
                self.point = Some(seen_point);
                self.damped_dist = Some(seen_dist);
            }
        }
    }
}

/// Probe atlas images and carried cross-frame state held by [`Carried`](crate::frame::Carried).
#[derive(Default)]
pub(crate) struct Images {
    active: Option<[StorageImage; TARGETS]>,
    staged: Option<[StorageImage; TARGETS]>,
    /// Last committed cascade volume (integer world cells).
    last: Option<Volume>,
    /// True after allocation until the first frame clearing the atlases submits.
    needs_clear: bool,
    /// Latched on [`Images::cut`] so a skipped frame right after a cut never drops the reset.
    cut_pending: bool,
    /// Latched true once initial scene streaming and BVH building finish. Only a cut to a view whose
    /// scene still loads resets it, because all it lights by is new.
    initial_load_complete: bool,
    /// Damped view focus tracked in frame space.
    focus: Focus,
    /// [`Volume::grown`] as last committed, which a cut keeps.
    ///
    /// The view's focus is read back three frames late, and a step it takes then drops the coarsest
    /// cascade, all that a reset has traced by then. The last view's step is the best guess at the
    /// next one's, whatever their spacings, since a view's spacing is set to suit how far it sees.
    grown: i32,
}

impl Images {
    /// Lazily stages the three `Rgba16Float` probe atlases on first active frame without touching
    /// committed state until `Frames::begin` succeeds.
    pub(crate) fn prepare(&mut self, device: &Arc<Device>) -> Result<()> {
        self.staged = None;
        if self.active.is_some() {
            return Ok(());
        }
        let names = [
            "bounce light irradiance",
            "bounce light distances",
            "bounce light states",
        ];
        let [irradiance, distances, states] =
            [0, 1, 2].map(|i| StorageImage::new(device, SIZES[i], 1, false, names[i]));
        self.staged = Some([irradiance?, distances?, states?]);
        Ok(())
    }

    /// Promotes staged probe atlases into `active` after `Frames::begin` succeeds.
    pub(crate) fn commit(&mut self) {
        if let Some(staged) = self.staged.take() {
            self.active = Some(staged);
            self.last = None;
            self.needs_clear = true;
        }
    }

    /// Drops staged probe atlases without disturbing `active` or carried state.
    pub(crate) fn rollback(&mut self) {
        self.staged = None;
    }

    /// Latches a cut reset and clears carried volume and focus state so skipped frames keep it.
    pub(crate) fn cut(&mut self) {
        self.cut_pending = true;
        self.last = None;
        self.focus.cut();
    }

    /// Moves the cascades along with the view as it jumps to frame-space `eye`. The probes that
    /// stay among them go on.
    ///
    /// Past the reach of all but the coarsest cascade it's a cut. The coarsest's probes alone show
    /// the new place dark for three frames, and a cut's settle sooner. So is a second jump with no
    /// frame submitted since the first, such as in a covered window, which would move the focus by
    /// the first's way twice.
    pub(crate) fn jumped(&mut self, eye: DVec3) {
        let again = self.focus.since > self.focus.last_seen;
        let by = self.focus.jumped(eye);
        let left = self.last.is_some_and(|last| {
            let across =
                IVec3::from_array(PROBES).as_dvec3() * f64::from(last.spacing(CASCADES - 2));
            by.abs().cmpge(across).any()
        });
        if left || again {
            self.cut();
        }
    }

    /// Rebases frame-space focus coordinates when the floating origin shifts by `by`.
    ///
    /// Cascade corners live in integer absolute world cells (`origin + center`), so they stay
    /// invariant under origin shifts without resetting probes.
    pub(crate) fn moved(&mut self, by: Vec3) {
        self.focus.moved(by);
    }

    /// Drops the probe images and resets all carried volume, focus, and initial-load state.
    pub(crate) fn forget(&mut self) {
        self.active = None;
        self.staged = None;
        self.last = None;
        self.needs_clear = false;
        self.cut_pending = false;
        self.initial_load_complete = false;
        self.focus = Focus::default();
        self.grown = 0;
    }

    /// Returns the last committed volume's [`ProbesData::corners`] from `origin`, if any.
    pub(crate) fn last_corners(&self, origin: DVec3) -> Option<[Vec4; CASCADES]> {
        (self.last).map(|volume| volume.data(origin, [0; TARGETS], false).corners)
    }

    /// Returns the probe images as frame targets.
    ///
    /// # Panics
    ///
    /// - [`Images::prepare`] has not allocated them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; TARGETS] {
        let images = self
            .staged
            .as_mut()
            .or(self.active.as_mut())
            .expect("a frame binds the probes it prepared");
        images.each_mut().map(Target::Storage)
    }
}

/// Pure pre-submit computation of next-frame bounce-light state.
///
/// Built by [`BounceLightPass::prepare_frame`] without mutating pass or image state, and committed
/// by [`BounceLightPass::updated`] only after `frame.submit()` succeeds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameState {
    volume: Volume,
    seen: Seen,
    first: usize,
    max_pairs: u32,
    /// Whether every probe started over in this frame, or did lately and they still warm.
    resetting: bool,
    needs_clear: bool,
    cascade_mask: u32,
    resets_all: bool,
    octave_stepped: bool,
    next_cursor: u32,
    next_seed: u32,
    next_recheck_phase: u32,
    next_burst_frames: u32,
    next_initial_load_complete: bool,
    /// GPU `ProbesData` template with `corners`, `wraps`, and `flags` populated.
    probes: ProbesData,
    /// GPU `ProbesUpdate` template (slot indices, `emitter_count`, and `emission_exposure` set at
    /// record).
    update: ProbesUpdate,
}

impl FrameState {
    /// Whether the frame shows probes that all started over lately and still warm: a sky's light where
    /// none may reach, and noise.
    pub(crate) fn resetting(&self) -> bool {
        self.resetting
    }

    /// The frame's [`ProbesData::corners`], by which ambient occlusion reaches.
    pub(crate) fn corners(&self) -> [Vec4; CASCADES] {
        self.probes.corners
    }
}

/// Pure CPU scheduler and settling state owned by [`BounceLightPass`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct SchedulerState {
    base_pairs: u32,
    cursor: u32,
    seed: u32,
    recheck_phase: u32,
    burst_frames: u32,
    unsettled_entering: u32,
    /// What's left of [`RESET_PAIRS`] while a reset's probes enter and warm, or 0. It ends sooner once a
    /// frame's control says that they're warm. But where the view moves, those that scroll in never let
    /// it.
    warming: u32,
    /// The updates that each probe has yet to take of [`REFINES`] and of [`UNSEEN_REFINES`].
    refines: f32,
    unseen_refines: f32,
    /// Whether a reset's probes still enter, so none bounce light. It ends as `warming` does: by a
    /// frame's control, or after [`SWEEP_PAIRS`] in a view that turns too fast for one to say so.
    initial_sweep_pending: bool,
    /// The pairs with a probe that's on. A pair takes a whole place in a frame's budget.
    active_pairs: u32,
    /// The first frame whose control counts every pair that entered, and the last that reset all.
    control_since: u64,
    reset_since: u64,
    active: bool,
    partial: bool,
    /// Whether the load has finished since the frame was prepared, so the next frame resets every
    /// probe.
    reset_due: bool,
}

/// How far the scheduler's cursor moves on past a frame that updates `pair_budget` pairs, among
/// `active_pairs`: about as many pairs as they are spread over.
fn stride(active_pairs: u32, pair_budget: u32) -> u32 {
    let active_pairs = active_pairs.max(pair_budget);
    let mut stride = (u64::from(TOTAL_PAIRS) * u64::from(pair_budget) / u64::from(active_pairs))
        .clamp(u64::from(pair_budget), u64::from(MOST_PAIRS)) as u32;
    // Coprime to `TOTAL_PAIRS`, 2^9 * 3^3, so that the cursor comes by every pair without locking
    // into a short orbit.
    if stride.is_multiple_of(2) {
        stride += 1;
    }
    if stride.is_multiple_of(3) {
        stride += 2;
    }
    stride
}

/// How many updates each of `active_pairs` takes in a frame of `pair_budget` pairs, 1 at most. It
/// shares them with an eighth of those turned off, which are looked at again (`schedule_main`).
fn updates(active_pairs: u32, pair_budget: u32) -> f32 {
    let active_pairs = active_pairs.min(TOTAL_PAIRS);
    let pairs = active_pairs + (TOTAL_PAIRS - active_pairs) / 8;
    (pair_budget as f32 / pairs as f32).min(1.0)
}

impl SchedulerState {
    fn new(base_pairs: u32) -> Self {
        Self {
            base_pairs,
            cursor: 0,
            seed: 0,
            recheck_phase: 0,
            burst_frames: 0,
            unsettled_entering: 0,
            warming: 0,
            refines: 0.0,
            unseen_refines: 0.0,
            initial_sweep_pending: false,
            active_pairs: TOTAL_PAIRS,
            control_since: 0,
            reset_since: 0,
            active: false,
            partial: false,
            reset_due: false,
        }
    }

    /// Computes next-frame probe state without mutating `self` or `images`.
    fn prepare_frame(
        &self,
        images: &Images,
        light: BounceLight,
        seen: Seen,
        first: usize,
        partial: bool,
        streaming_empty: bool,
    ) -> FrameState {
        let needs_clear = images.needs_clear || images.staged.is_some();
        let is_cut = seen.cut || images.cut_pending;
        let loaded = !partial && streaming_empty;
        let initial_load_complete = images.initial_load_complete && (loaded || !is_cut);
        let load_just_completed = !initial_load_complete && loaded;
        let next_initial_load_complete = initial_load_complete || load_just_completed;
        let last = images.last.filter(|last| {
            !is_cut && !load_just_completed && !needs_clear && last.spacing == light.spacing
        });
        let (focus_point, damped_dist) = if is_cut || load_just_completed {
            (None, None)
        } else {
            (images.focus.point, images.focus.damped_dist)
        };
        let volume = Volume::fit(
            light,
            seen.origin,
            seen.eye,
            focus_point,
            damped_dist,
            seen.width,
            last.as_ref(),
            images.grown,
        );
        let moved_cells = last.as_ref().map(|prev| volume.moved(prev));
        let resets_all =
            last.is_none() || moved_cells.is_some_and(|m| m.iter().all(Option::is_none));
        let octave_stepped = last.as_ref().is_some_and(|prev| prev.grown != volume.grown);

        let mut moved = [[0i32; 4]; CASCADES];
        let mut cascade_mask = 0u32;
        if resets_all {
            moved = [[0, 0, 0, 1]; CASCADES];
            cascade_mask = (1u32 << CASCADES) - 1;
        } else if let Some(diffs) = moved_cells {
            for (cascade, diff) in diffs.into_iter().enumerate() {
                match diff {
                    Some(delta) => {
                        moved[cascade] = [delta.x, delta.y, delta.z, 0];
                        if delta != IVec3::ZERO {
                            cascade_mask |= 1u32 << cascade;
                        }
                    }
                    None => {
                        moved[cascade] = [0, 0, 0, 1];
                        cascade_mask |= 1u32 << cascade;
                    }
                }
            }
        }

        if octave_stepped {
            // The coarsest cascade was another, whose probes in open air are off.
            cascade_mask |= 1 << (CASCADES - 1);
            // Or the one before it was the coarsest, whose probes in open air are on. Each settled one's
            // next update decides again.
            let grew = last.is_some_and(|last| volume.grown > last.grown);
            if grew && !resets_all {
                moved[CASCADES - 2][3] = 2;
                cascade_mask |= 1 << (CASCADES - 2);
            }
        }

        let trigger_burst =
            is_cut || load_just_completed || needs_clear || octave_stepped || resets_all;
        let active_burst = if trigger_burst {
            BURST_FRAMES
        } else {
            self.burst_frames
        };
        let resetting = needs_clear || resets_all || self.warming > 0;
        let refining = resetting || self.refines > 0.0;
        let times = if resetting || self.unseen_refines > 0.0 {
            RESET_MULTIPLIER
        } else {
            BURST_MULTIPLIER
        };
        let max_pairs = (self.base_pairs * times).min(MOST_PAIRS);
        let pair_budget = if active_burst > 0 || self.unsettled_entering > 0 || refining {
            max_pairs
        } else {
            self.base_pairs
        };
        let next_burst_frames = active_burst.saturating_sub(1);

        let seed = if resets_all { 0 } else { self.seed };
        let next_seed = seed.wrapping_add(1);
        let cursor = if resets_all { 0 } else { self.cursor };
        let active_pairs = if resets_all {
            TOTAL_PAIRS
        } else {
            self.active_pairs
        };
        let next_cursor = (cursor + stride(active_pairs, pair_budget)) % TOTAL_PAIRS;
        let recheck_phase = if resets_all { 0 } else { self.recheck_phase };
        let next_recheck_phase = (recheck_phase + 1) & 7;

        let mut probes = volume.data(seen.origin, [0; TARGETS], seen.has_sky);
        // Hide newly scrolled probes from view shading once those a full reset started over are warm.
        // Cold starts and cuts show probes from age 1, so there's no blackout gap.
        if !resetting {
            probes.flags |= PROBES_FLAG_MATURE_ONLY;
        }
        // Hold multi-bounce off ONLY during the one-time initial cold-start sweep after a full
        // reset so Cascade 0 dark-room probes never read a coarse cascade's outdoor sky on update 1,
        // without re-disabling multi-bounce on routine 1-cell cascade scrolls.
        let bouncing = u32::from(!needs_clear && !resets_all && !self.initial_sweep_pending);
        let update = ProbesUpdate {
            moved,
            wraps: probes.wraps,
            corners: probes.corners,
            emission_exposure: 0.0,
            bouncing,
            seed,
            pair_budget,
            cursor,
            recheck_phase,
            irradiance_storage: 0,
            distances_storage: 0,
            states_storage: 0,
            irradiance_sampled: 0,
            distances_sampled: 0,
            states_sampled: 0,
            emitter_count: 0,
            history: LIVE_HISTORY,
            relit: 0,
            // What probes that warm leave of a reset's budget refines the warm ones.
            steady_budget: if refining { max_pairs } else { self.base_pairs },
        };

        FrameState {
            volume,
            seen,
            first,
            max_pairs,
            resetting,
            needs_clear,
            cascade_mask,
            resets_all,
            octave_stepped,
            next_cursor,
            next_seed,
            next_recheck_phase,
            next_burst_frames,
            next_initial_load_complete,
            probes,
            update,
        }
    }

    /// Commits `state`, post-gather readiness, and `readbacks` after `frame.submit()` succeeds.
    fn updated(
        &mut self,
        images: &mut Images,
        state: &FrameState,
        partial_after: bool,
        streaming_empty_after: bool,
        readbacks: Readbacks,
    ) {
        self.cursor = state.next_cursor;
        self.seed = state.next_seed;
        self.recheck_phase = state.next_recheck_phase;
        self.burst_frames = state.next_burst_frames;
        self.active = true;
        self.partial = partial_after;
        let was_warming = self.warming > 0;
        self.warming = self.warming.saturating_sub(state.update.pair_budget);
        self.initial_sweep_pending &= self.warming > RESET_PAIRS - SWEEP_PAIRS;
        let taken = updates(self.active_pairs, state.update.pair_budget);
        for left in [&mut self.refines, &mut self.unseen_refines] {
            *left = (*left - taken).max(0.0);
        }
        if state.resets_all || state.cascade_mask != 0 {
            self.control_since = state.seen.number;
            if state.resets_all || state.octave_stepped {
                self.unsettled_entering = TOTAL_PAIRS;
            }
            if state.resets_all {
                self.active_pairs = TOTAL_PAIRS;
                self.reset_since = state.seen.number;
            }
            if state.resets_all || state.needs_clear {
                self.initial_sweep_pending = true;
                self.warming = RESET_PAIRS;
                (self.refines, self.unseen_refines) = (0.0, 0.0);
            }
        }
        images.last = Some(state.volume);
        images.grown = state.volume.grown;
        images.needs_clear = false;
        images.cut_pending = false;
        let after_is_ready = !partial_after && streaming_empty_after;
        let load_completed =
            after_is_ready && (state.needs_clear || state.next_initial_load_complete);
        images.initial_load_complete =
            (images.initial_load_complete && state.next_initial_load_complete) || load_completed;
        self.reset_due = after_is_ready && !images.initial_load_complete;
        images.focus.saw(state.seen, state.resets_all);
        if let Some((frame, words)) = readbacks.focus {
            images.focus.apply(frame, words);
        }
        if let Some((frame, words)) = readbacks.control {
            if frame >= self.reset_since {
                self.active_pairs = words[CONTROL_ACTIVE_INDEX];
            }
            if frame >= self.control_since {
                self.unsettled_entering = words[CONTROL_ENTERING_INDEX];
                if words[CONTROL_ENTERING_INDEX] <= FEW_PAIRS {
                    self.warming = 0;
                }
                if words[CONTROL_RAW_ENTERING_INDEX] == 0 {
                    self.initial_sweep_pending = false;
                }
            }
        }
        if was_warming && self.warming == 0 {
            (self.refines, self.unseen_refines) = (REFINES, UNSEEN_REFINES);
        }
    }

    fn inactive(&mut self) {
        self.active = false;
    }

    fn settling(&self) -> bool {
        self.active
            && (self.partial
                || self.reset_due
                || self.unsettled_entering > FEW_PAIRS
                || self.unseen_refines > 0.0
                || self.burst_frames > 0)
    }
}

/// Focus histogram passes planned into the view's post stage ([`BounceLightPass::plan_focus`]).
pub(crate) struct FocusPlan {
    depth: ImageId,
    size: [u32; 2],
    bins: BufferId,
    focus: BufferId,
    clear: PassId,
    find: PassId,
    band: PassId,
    read: PassId,
}

/// Probe update passes planned before the view's draws ([`BounceLightPass::plan_before`]).
pub(crate) struct Plan {
    emitter_tree: BufferId,
    clear: Option<PassId>,
    entering: Option<PassId>,
    schedule: PassId,
    ways: PassId,
    rays: PassId,
    states: PassId,
    irradiance: PassId,
    distances: PassId,
    read_control: PassId,
    rays_buf: BufferId,
    nee_buf: BufferId,
    selected: BufferId,
    control: BufferId,
    images: [ImageId; TARGETS],
    state: FrameState,
}

impl Plan {
    /// Probe atlas images that view shading passes sample.
    pub(crate) fn images(&self) -> [ImageId; TARGETS] {
        self.images
    }

    /// Prepared frame state to pass into [`BounceLightPass::updated`] after submit succeeds.
    pub(crate) fn state(&self) -> &FrameState {
        &self.state
    }

    /// GPU probe data for shading passes, reading bindless slots through `sampled`.
    pub(crate) fn data(&self, sampled: &dyn Fn(ImageId) -> u32) -> ProbesData {
        ProbesData {
            irradiance: sampled(self.images[0]),
            distances: sampled(self.images[1]),
            states: sampled(self.images[2]),
            ..self.state.probes
        }
    }
}

/// Deterministic FNV-1a 64-bit hash over `bytes`, seeded with `offset`.
fn fnv1a_bytes(offset: u64, bytes: &[u8]) -> u64 {
    let mut hash = offset;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

/// Deterministic 128-bit fingerprint of `bytes` (length plus two independent FNV-1a lanes).
fn fingerprint_bytes(bytes: &[u8]) -> [u64; 2] {
    const OFFSET_A: u64 = 0xCBF2_9CE4_8422_2325;
    const OFFSET_B: u64 = 0x8422_2325_CBF2_9CE4;
    let len = (bytes.len() as u64).to_le_bytes();
    let a = fnv1a_bytes(fnv1a_bytes(OFFSET_A, &len), bytes);
    let b = fnv1a_bytes(fnv1a_bytes(OFFSET_B, bytes), &len);
    [a, b]
}

/// [`fingerprint_bytes`] of what `lights` give off ([`GpuLight::given`]). It leaves out where their
/// shadows' tiles are, which probes don't read, and which a lamp gets frames after it comes.
fn fingerprint_lights(lights: &[GpuLight]) -> [u64; 2] {
    lights.iter().fold([0; 2], |[a, b], light| {
        let [c, d] = fingerprint_bytes(&light.given());
        // As FNV-1a takes a byte, so that the lights' order counts.
        [(a, c), (b, d)].map(|(held, new)| (held ^ new).wrapping_mul(0x0000_0100_0000_01B3))
    })
}

/// World and lighting inputs read by [`BounceLightPass::record_before`] to detect static scenes.
#[derive(Clone, Copy)]
pub(crate) struct StaticInputs<'a> {
    pub(crate) draws: &'a Draws,
    pub(crate) lights: &'a [GpuLight],
    pub(crate) sky: Option<(Source, f32)>,
    pub(crate) sky_prefiltered: bool,
    pub(crate) atmosphere: Option<Atmosphere>,
}

/// Deterministic fingerprint of sky and atmosphere light feeding bounce-light probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SkySignature {
    kind: u8,
    texture: u32,
    shown: u64,
    size: [u32; 2],
    rotation_bits: u32,
    luminance_bits: u32,
    atmosphere_hash: [u64; 2],
}

impl SkySignature {
    fn new(sky: Option<(Source, f32)>, atmosphere: Option<Atmosphere>) -> Self {
        let (kind, texture, shown, size, rotation_bits, luminance_bits) = match sky {
            None => (0, 0, 0, [0, 0], 0, 0),
            Some((
                Source::Image {
                    sky, size, shown, ..
                },
                luminance,
            )) => (
                1,
                sky.texture.index,
                shown,
                size,
                sky.rotation.to_bits(),
                luminance.to_bits(),
            ),
            Some((Source::Atmosphere(_), luminance)) => (2, 0, 0, [0, 0], 0, luminance.to_bits()),
        };
        let atmosphere_hash = match atmosphere {
            None => [0, 0],
            Some(a) => {
                let words = [
                    a.rayleigh.x.to_bits(),
                    a.rayleigh.y.to_bits(),
                    a.rayleigh.z.to_bits(),
                    a.mie.to_bits(),
                    a.mie_absorption.to_bits(),
                    a.mie_anisotropy.to_bits(),
                    a.ozone.x.to_bits(),
                    a.ozone.y.to_bits(),
                    a.ozone.z.to_bits(),
                    a.ground_albedo.x.to_bits(),
                    a.ground_albedo.y.to_bits(),
                    a.ground_albedo.z.to_bits(),
                    a.altitude.to_bits(),
                    a.sun_size.to_bits(),
                ];
                fingerprint_bytes(bytemuck::cast_slice(&words))
            }
        };
        Self {
            kind,
            texture,
            shown,
            size,
            rotation_bits,
            luminance_bits,
            atmosphere_hash,
        }
    }
}

/// Deterministic fingerprint of all world state that affects bounce-light probe radiance.
///
/// Any change to geometry, materials, textures, shaders, retained or frame-pushed draws, emitters,
/// lights, sky/atmosphere, floating origin, or emitters' luminance alters this signature and wakes
/// probe updates immediately. The exposure doesn't: probes hold light as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SceneSignature {
    mesh_changes: u64,
    surface_changes: u64,
    scene_changes: u64,
    draws_hash: [u64; 2],
    lights_hash: [u64; 2],
    /// The directional lights' [`GpuLight::sunlight`] together.
    sun_bits: [u32; 3],
    emitter_count: u32,
    origin_bits: [u64; 3],
    /// The exposure an emission of 1 shows as 1 at, or 0 without emitters.
    emission_bits: u32,
    sky: SkySignature,
}

fn scene_signature(
    meshes: &MeshPass,
    inputs: StaticInputs<'_>,
    emitter_count: u32,
    origin: DVec3,
    emission_exposure: f32,
    draw_scratch: &mut Vec<u8>,
) -> SceneSignature {
    meshes.traced_draws(inputs.draws, draw_scratch);
    SceneSignature {
        mesh_changes: meshes.mesh_changes(),
        surface_changes: meshes.surface_changes(),
        scene_changes: meshes.scene_changes(),
        draws_hash: fingerprint_bytes(draw_scratch),
        lights_hash: fingerprint_lights(inputs.lights),
        sun_bits: (inputs.lights.iter().map(GpuLight::sunlight).sum::<Vec3>())
            .to_array()
            .map(f32::to_bits),
        emitter_count,
        origin_bits: [origin.x.to_bits(), origin.y.to_bits(), origin.z.to_bits()],
        emission_bits: if emitter_count > 0 {
            emission_exposure.to_bits()
        } else {
            0
        },
        sky: SkySignature::new(inputs.sky, inputs.atmosphere),
    }
}

impl SceneSignature {
    /// Whether what gives off light and what surfaces are made of is the same in `other`: lights, sky,
    /// emission's luminance, materials and their textures.
    fn lit_as(&self, other: &Self) -> bool {
        let emitting = self.emitter_count > 0 && other.emitter_count > 0;
        (self.lights_hash, self.sky) == (other.lights_hash, other.sky)
            && (!emitting || self.emission_bits == other.emission_bits)
            && self.surface_changes == other.surface_changes
    }

    /// Whether the sun's light is off by [`SUN_JUMPS`] of the brighter from that of `sun_bits`.
    fn sun_jumps(&self, sun_bits: [u32; 3]) -> bool {
        let [here, there] =
            [self.sun_bits, sun_bits].map(|bits| Vec3::from_array(bits.map(f32::from_bits)));
        (here - there).length() > SUN_JUMPS * here.length().max(there.length())
    }

    /// Whether as many meshes have come and gone as in `other`.
    fn built_as(&self, other: &Self) -> bool {
        self.mesh_changes == other.mesh_changes
    }
}

/// Tracks how long the scene has been still, and how long ago its lights changed, which decide how
/// much of the past the probes keep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StaticTracker {
    last_signature: Option<SceneSignature>,
    /// Frames in a row that nothing changed.
    quiet_frames: u32,
    /// Rounds for which probes still look for new light and warm by it, this one included.
    relit_rounds: u32,
    /// Whether they look for it, or warm.
    relit_finds: bool,
    /// Whether all of them do in this round, for meshes that came or went.
    relit_rebuilt: bool,
    /// Whether they do in the next one, for those that did since this one began. Were it to begin again
    /// for each, none would end while a level streams in, and probes that scroll in wait for its end.
    relit_rebuilt_next: bool,
    /// Of `relit_rounds`, those by new rays: after the sun jumped, or for what changed as probes warmed
    /// from a reset, by rays that found some of it.
    relit_anew: u32,
    /// How many pairs have looked for it, or for how many frames they warmed.
    relit_done: u32,
    /// How many rounds have ended since they began to look.
    ///
    /// Past [`RELIT_ROUNDS`] of them, settled probes take new rays in every other frame that others warm in,
    /// or a light that flickers or blinks for good would hold them to one update's. Else they only trace
    /// their last ones again, as while a lamp fades: where they take new ones, what the probes round them
    /// have just changed by is lost, by a model a quarter of a change in a white room.
    relit_lasts: u32,
    /// [`SceneSignature::sun_bits`] as this round began, or before what began the first.
    relit_sun: [u32; 3],
    /// Where the scheduler's cursor stood in the last frame whose settled probes traced their last rays
    /// again while others warmed. Those that take new ones in the next frame are the same.
    relit_cursor: u32,
    /// Rounds for which they still do so at the burst's budget.
    relit_burst: u32,
}

/// What a frame's probes do about the past, evaluated during recording and committed after submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingStatic {
    tracker: StaticTracker,
    /// Whether probe updates stop: every probe's mean is as long as it gets.
    frozen: bool,
    /// `ProbesUpdate::history`.
    history: u32,
    /// `ProbesUpdate::relit`.
    relit: u32,
    /// How many pairs looked for new light in the round's frames before.
    found: u32,
    /// Pairs the frame updates.
    pair_budget: u32,
}

/// What a frame's scene is to its probes.
#[derive(Clone, Copy, Debug, Default)]
struct Scene {
    /// Whether it may count as still.
    eligible: bool,
    /// Whether some of its meshes aren't traced yet.
    partial: bool,
    /// Whether the frame resets every probe.
    reset: bool,
    /// Whether the probes still warm after one that did.
    starting: bool,
}

/// What the probes' updates take, in pairs.
#[derive(Clone, Copy, Debug)]
struct Pairs {
    /// How many are active.
    active: u32,
    /// How many were still to warm a few frames ago.
    warming: u32,
    /// How many the frame updates, and how many it may after a change.
    budget: u32,
    burst: u32,
    /// Of `budget`, how many may be of settled probes.
    steady: u32,
}

impl StaticTracker {
    /// Evaluates the frame of `signature` without mutating `self`.
    fn evaluate(&self, signature: SceneSignature, scene: Scene, pairs: Pairs) -> PendingStatic {
        let last = self.last_signature;
        let quiet_frames = match last {
            Some(last) if scene.eligible && last == signature => {
                self.quiet_frames.saturating_add(1)
            }
            _ => 0,
        };
        let mut tracker = Self {
            last_signature: Some(signature),
            quiet_frames,
            ..*self
        };
        if scene.reset {
            (tracker.relit_rounds, tracker.relit_anew) = (0, 0);
            tracker.relit_rebuilt_next = false;
            tracker.relit_lasts = 0;
        }
        let done = match tracker.relit_finds {
            true if tracker.relit_rebuilt => tracker.relit_done >= TOTAL_PAIRS,
            true => tracker.relit_done >= pairs.active,
            // A few go on turning on.
            false => tracker.relit_done >= RELIT_LEAST && pairs.warming <= pairs.burst / 16,
        };
        if tracker.relit_rounds > 0 && done {
            if !tracker.relit_finds {
                tracker.relit_rounds -= 1;
                tracker.relit_lasts = match tracker.relit_rounds {
                    0 => 0,
                    _ => tracker.relit_lasts.saturating_add(1),
                };
                tracker.relit_sun = last.map_or(signature.sun_bits, |last| last.sun_bits);
                tracker.relit_anew = tracker.relit_anew.saturating_sub(1);
                tracker.relit_burst = tracker.relit_burst.saturating_sub(1);
            }
            tracker.relit_finds = !tracker.relit_finds;
            tracker.relit_rebuilt =
                tracker.relit_finds && std::mem::take(&mut tracker.relit_rebuilt_next);
            tracker.relit_done = 0;
        }
        // What changed as every probe starts over is nothing they held.
        let last = last.filter(|_| !scene.reset);
        let relit = last.is_some_and(|last| !last.lit_as(&signature));
        // What a wall that has loaded hides, probes go on holding, as light through it.
        let built = scene.partial || last.is_some_and(|last| !last.built_as(&signature));
        if relit || built {
            let ongoing = tracker.relit_rounds > 0;
            if !ongoing {
                tracker.relit_sun = last.map_or(signature.sun_bits, |last| last.sun_bits);
            }
            // A round that looks for moved walls goes on to its end, and a frame at least follows it that
            // lets those that scrolled in enter.
            let waits = match tracker.relit_finds {
                true => tracker.relit_rebuilt,
                false => tracker.relit_done == 0 && !scene.partial,
            };
            if ongoing && waits {
                tracker.relit_rebuilt_next |= built;
            } else if built || !ongoing {
                tracker.relit_finds = true;
                tracker.relit_rebuilt = built;
                tracker.relit_rebuilt_next = false;
                tracker.relit_done = 0;
            }
            tracker.relit_rounds = RELIT_ROUNDS;
            if scene.starting || signature.sun_jumps(tracker.relit_sun) {
                tracker.relit_anew = RELIT_ROUNDS;
                tracker.relit_sun = signature.sun_bits;
            }
            // Lights that change every frame don't raise the probes' cost for good.
            if built || !ongoing {
                tracker.relit_burst = RELIT_ROUNDS;
            }
        }
        let pair_budget = match tracker.relit_burst {
            0 => pairs.budget,
            _ => pairs.burst,
        };
        let found = tracker.relit_done;
        let relit = match tracker.relit_rounds {
            0 => 0,
            // What comes while meshes load, or while all probes warm after a cut, is looked for once
            // that's over. Till then, those that scroll in enter and warm.
            _ if scene.starting => 0,
            _ if scene.partial => RELIT_WAITS,
            _ if tracker.relit_finds => {
                tracker.relit_done += pair_budget;
                let all = if tracker.relit_rebuilt {
                    RELIT_REBUILT
                } else {
                    0
                };
                let again = match tracker.relit_anew {
                    0 => RELIT_FOLLOWS,
                    _ => 0,
                };
                RELIT_LOOKS | again | all
            }
            _ => {
                tracker.relit_done += 1;
                let lasts = tracker.relit_lasts >= RELIT_ROUNDS;
                let new_rays = lasts && tracker.relit_done.is_multiple_of(2);
                if tracker.relit_anew > 0 || new_rays {
                    RELIT_WARMS
                } else {
                    RELIT_WARMS | RELIT_FOLLOWS
                }
            }
        };
        // Frames that an update of every probe takes: a few that warm raise the budget for themselves.
        let sweep = pairs.active.div_ceil(pairs.steady) + 1;
        PendingStatic {
            tracker,
            frozen: quiet_frames > MOST_HISTORY.saturating_mul(sweep),
            // Each probe updates once under the shorter history first, to forget what changed. Then its
            // mean grows by the updates it takes: weighed at once as if it held `MOST_HISTORY`, it
            // would keep what it held of a world that moved.
            history: (LIVE_HISTORY + quiet_frames.saturating_sub(1) / sweep).min(MOST_HISTORY),
            relit,
            found,
            pair_budget,
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Updates bounce light's irradiance and distance probe atlases each frame.
pub(crate) struct BounceLightPass {
    /// `None` until the first frame that bounces light, which plans by the rest, makes them.
    pipelines: Option<Pipelines>,
    state: SchedulerState,
    static_tracker: StaticTracker,
    pending_static: Option<PendingStatic>,
    draw_scratch: Vec<u8>,
}

/// The pipelines of probe management, focus binning and ray tracing.
struct Pipelines {
    rays: ComputePipeline,
    probes: ProbePipelines,
}

/// Those that trace no rays, which are quick to make.
pub(crate) struct ProbePipelines {
    clear: ComputePipeline,
    entering: ComputePipeline,
    schedule: ComputePipeline,
    ways: ComputePipeline,
    states: ComputePipeline,
    irradiance: ComputePipeline,
    distances: ComputePipeline,
    focus_clear: ComputePipeline,
    focus_find: ComputePipeline,
    focus_band: ComputePipeline,
}

impl BounceLightPass {
    /// A pass for `device`, without its pipelines.
    pub(crate) fn new(device: &Device) -> Self {
        let base_pairs = if device.ray_query() {
            QUERIED_PAIRS
        } else {
            WALKED_PAIRS
        };
        Self {
            pipelines: None,
            state: SchedulerState::new(base_pairs),
            static_tracker: StaticTracker::default(),
            pending_static: None,
            draw_scratch: Vec::new(),
        }
    }

    pub(crate) fn has_pipelines(&self) -> bool {
        self.pipelines.is_some()
    }

    /// Makes the pipeline that traces the probes' rays.
    pub(crate) fn make_rays(device: &Arc<Device>) -> Result<ComputePipeline> {
        let spirv = if device.ray_query() { QUERIED } else { WALKED };
        ComputePipeline::new(device, "bounce light rays", spirv, c"probes_main")
    }

    /// Makes the other pipelines.
    pub(crate) fn make_probes(device: &Arc<Device>) -> Result<ProbePipelines> {
        let probes = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        let focus = |name, entry| ComputePipeline::new(device, name, FOCUS_SPIRV, entry);
        Ok(ProbePipelines {
            clear: probes("bounce light clear", c"clear_main")?,
            entering: probes("bounce light entering", c"entering_main")?,
            schedule: probes("bounce light schedule", c"schedule_main")?,
            ways: probes("bounce light ways", c"ways_main")?,
            states: probes("bounce light states", c"states_main")?,
            irradiance: probes("bounce light irradiance", c"irradiance_main")?,
            distances: probes("bounce light distances", c"distances_main")?,
            focus_clear: focus("bounce light focus clear", c"clear_main")?,
            focus_find: focus("bounce light focus", c"focus_main")?,
            focus_band: focus("bounce light focus band", c"band_main")?,
        })
    }

    pub(crate) fn install_pipelines(&mut self, rays: ComputePipeline, probes: ProbePipelines) {
        self.pipelines = Some(Pipelines { rays, probes });
    }

    fn pipelines(&self) -> &Pipelines {
        (self.pipelines.as_ref()).expect("made before a frame that bounces light is recorded")
    }

    /// Upper-bounds frame-arena bytes uploaded by [`record_before`](Self::record_before).
    pub(crate) fn upload_bytes() -> u64 {
        let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
        8 * aligned(size_of::<ProbesUpdate>())
            + aligned(size_of::<ProbesPush>())
            + aligned(size_of::<TraceData>())
            + 4 * aligned(size_of::<FrameData>())
    }

    /// Computes next-frame bounce-light state without mutating `self` or `images`.
    pub(crate) fn prepare_frame(
        &self,
        images: &Images,
        light: BounceLight,
        seen: Seen,
        first: usize,
        partial: bool,
        streaming_empty: bool,
    ) -> FrameState {
        let _zone = gg_core::zone!("bounce light prepare");
        self.state
            .prepare_frame(images, light, seen, first, partial, streaming_empty)
    }

    /// Commits `state`, post-gather readiness, and `readbacks` after `frame.submit()` succeeds.
    pub(crate) fn updated(
        &mut self,
        images: &mut Images,
        state: &FrameState,
        partial_after: bool,
        streaming_empty_after: bool,
        readbacks: Readbacks,
    ) {
        let mut state = *state;
        let frozen = if let Some(pending) = self.pending_static.take() {
            self.static_tracker = pending.tracker;
            // A reset goes on for as long as nothing traces its probes.
            state.update.pair_budget = pending.pair_budget;
            pending.frozen
        } else {
            false
        };
        let (prev_cursor, prev_seed, prev_recheck) =
            (self.state.cursor, self.state.seed, self.state.recheck_phase);
        self.state.updated(
            images,
            &state,
            partial_after,
            streaming_empty_after,
            readbacks,
        );
        if frozen {
            self.state.cursor = prev_cursor;
            self.state.seed = prev_seed;
            self.state.recheck_phase = prev_recheck;
        }
    }

    /// Marks bounce light inactive when a frame renders without it.
    pub(crate) fn inactive(&mut self) {
        self.state.inactive();
        self.static_tracker.reset();
        self.pending_static = None;
    }

    /// Whether every probe started over lately, and their light still moves.
    pub(crate) fn starts_over(&self) -> bool {
        self.state.warming > 0 || self.state.unseen_refines > 0.0
    }

    /// Whether probes look for light that changed, and warm anew where it did.
    pub(crate) fn relights(&self) -> bool {
        self.static_tracker.relit_rounds > 0
    }

    /// Whether bounce light's probes are still settling.
    pub(crate) fn settling(&self) -> bool {
        self.state.settling()
    }

    /// Declares the probe update passes and transient buffers in `graph` before the view's draws.
    ///
    /// Expects the frame's traced-scene passes to have already run, supplying `emitter_tree`. Pass
    /// order: optional `clear_main`, optional `entering_main`, `schedule_main`, `probes_main`,
    /// `states_main`, `irradiance_main`, `distances_main`, and `control` readback.
    pub(crate) fn plan_before(
        graph: &mut Graph,
        state: FrameState,
        sky: impl Iterator<Item = ImageId> + Clone,
        skin: Option<BufferId>,
        emitter_tree: BufferId,
    ) -> Plan {
        let images = std::array::from_fn(|i| graph.target(state.first + i));
        let [irradiance, distances, states] = images;

        let max_pairs = u64::from(state.max_pairs);
        let rays_bytes = max_pairs * 2 * u64::from(RAYS + AIMED_RAYS) * 16;
        let nee_stride = NEE_RAYS * 2 + AIMED_RAYS + LAMPS_ROUND;
        let nee_bytes = max_pairs * 2 * u64::from(nee_stride) * 16;
        let selected_bytes = max_pairs * 16;
        let control_bytes = 16;

        let rays_buf = graph.buffer("bounce light rays", rays_bytes);
        let nee_buf = graph.buffer("bounce light nee", nee_bytes);
        let selected = graph.buffer("bounce light selected", selected_bytes);
        let control = graph.buffer(CONTROL, control_bytes);

        let clear = state.needs_clear.then(|| {
            graph
                .compute(label!("bounce light clear"))
                .overwrite(irradiance)
                .overwrite(distances)
                .overwrite(states)
                .add()
        });
        let entering = (state.cascade_mask != 0).then(|| {
            graph
                .compute(label!("bounce light entering"))
                .write(states)
                .add()
        });
        let schedule = graph
            .compute(label!("bounce light schedule"))
            .sample(states)
            .write_buffer(selected)
            .write_buffer(control)
            .add();
        let ways = graph
            .compute(label!("bounce light ways"))
            .sample(states)
            .read_buffer(selected)
            .read_buffer(control)
            .write_buffer(nee_buf)
            .add();
        let rays = graph.compute(label!("bounce light rays"));
        let mut rays = sky.clone().fold(rays, ComputePass::sample);
        if let Some(skin) = skin {
            rays = rays.read_buffer(skin);
        }
        let rays = rays
            .sample(irradiance)
            .sample(distances)
            .sample(states)
            .read_buffer(emitter_tree)
            .read_buffer(selected)
            .read_buffer(control)
            .write_buffer(rays_buf)
            .write_buffer(nee_buf)
            .add();
        let states_pass = graph
            .compute(label!("bounce light states"))
            .read_buffer(rays_buf)
            .read_buffer(control)
            .write_buffer(selected)
            .write(states)
            .add();
        let irradiance_pass = graph.compute(label!("bounce light irradiance"));
        let irradiance_pass = sky
            .fold(irradiance_pass, ComputePass::sample)
            .sample(distances)
            .read_buffer(rays_buf)
            .read_buffer(nee_buf)
            .read_buffer(selected)
            .read_buffer(control)
            .write(irradiance)
            .write(states)
            .add();
        let distances_pass = graph
            .compute(label!("bounce light distances"))
            .read_buffer(rays_buf)
            .read_buffer(selected)
            .read_buffer(control)
            .write(distances)
            .add();
        let read_control = graph.read_back(label!("read bounce light control"), control);

        Plan {
            emitter_tree,
            clear,
            entering,
            schedule,
            ways,
            rays,
            states: states_pass,
            irradiance: irradiance_pass,
            distances: distances_pass,
            read_control,
            rays_buf,
            nee_buf,
            selected,
            control,
            images,
            state,
        }
    }

    /// Records `plan`'s probe update passes into `frame`, tracing through `traced`.
    ///
    /// `lights_addr` is the frame's single shared GPU light-array address, forwarded into
    /// `frame_data` so probe rays never re-upload the light array. `emission_exposure` is the
    /// exposure an emission of 1 shows as 1 at. Once a still scene's probes hold [`MOST_HISTORY`]
    /// updates, probe ray-tracing and atlas-integration dispatches freeze (`pair_budget = 0`) until
    /// any scene, lighting, sky, origin, or cascade change wakes them.
    #[expect(
        clippy::too_many_arguments,
        reason = "each recording input is borrowed separately from the frame"
    )]
    pub(crate) fn record_before(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        traced: &TracedScene,
        meshes: &MeshPass,
        lights_addr: u64,
        emission_exposure: f32,
        static_inputs: StaticInputs<'_>,
        frame_data: impl Fn(u64, &dyn Fn(ImageId) -> u32) -> FrameData,
    ) -> Result<()> {
        let _zone = gg_core::zone!("bounce light record");
        let state = &plan.state;
        let [irradiance, distances, states] = plan.images;
        let emitter_count = traced.picked_emitters();
        let mut base_update = state.update;
        base_update.emission_exposure = emission_exposure;
        base_update.emitter_count = emitter_count;
        let missing_tlas = traced.uses_queries() && traced.tree_address() == 0;
        let static_eligible = !state.needs_clear
            && !state.resets_all
            && state.cascade_mask == 0
            && !self.state.settling()
            && state.update.bouncing != 0
            && !traced.is_partial()
            && !missing_tlas
            && meshes.streaming().is_empty()
            && static_inputs.draws.skins.is_empty()
            && !static_inputs.sky_prefiltered;
        let signature = scene_signature(
            meshes,
            static_inputs,
            emitter_count,
            state.seen.origin,
            emission_exposure,
            &mut self.draw_scratch,
        );
        let pairs = Pairs {
            active: self.state.active_pairs,
            warming: self.state.unsettled_entering,
            budget: base_update.pair_budget,
            burst: state.max_pairs,
            steady: base_update.steady_budget,
        };
        let scene = Scene {
            eligible: static_eligible,
            partial: traced.is_partial(),
            reset: state.resets_all || state.needs_clear,
            starting: state.resetting,
        };
        let mut pending = self.static_tracker.evaluate(signature, scene, pairs);
        base_update.history = pending.history;
        base_update.relit = pending.relit;
        if pending.relit & (RELIT_LOOKS | RELIT_WARMS) != 0 {
            base_update.pair_budget = pending.pair_budget;
            base_update.steady_budget = pending.pair_budget;
        }
        if pending.relit & RELIT_LOOKS != 0 {
            base_update.cursor = pending.found;
        } else if pending.relit & RELIT_FOLLOWS != 0 {
            pending.tracker.relit_cursor = base_update.cursor;
        } else if pending.relit == RELIT_WARMS && pending.tracker.relit_anew == 0 {
            base_update.cursor = pending.tracker.relit_cursor;
        }
        // Skip probe ray tracing and integration when frozen on static scenes or when TLAS
        // creation/rebuild deferred on OOM (`tree_address() == 0`), avoiding bogus or stale hits.
        if pending.frozen || missing_tlas {
            base_update.pair_budget = 0;
        }
        let pair_budget = base_update.pair_budget;
        pending.pair_budget = pair_budget;
        self.pending_static = Some(pending);
        let pipelines = self.pipelines();

        // 1. Optional clear of newly allocated probe atlases.
        if let Some(clear_pass) = plan.clear {
            let mut pass = frame.compute(clear_pass);
            let mut update = base_update;
            update.irradiance_storage = pass.storage(irradiance, 0);
            update.distances_storage = pass.storage(distances, 0);
            update.states_storage = pass.storage(states, 0);
            let push = ProbesPush {
                update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                cascade_mask: state.cascade_mask,
                ..ProbesPush::default()
            };
            pass.set_pipeline(&pipelines.probes.clear);
            pass.push_constants(bytemuck::bytes_of(&push));
            let groups = [0, 1].map(|a| SIZES[0][a].max(SIZES[1][a]).div_ceil(CLEAR_GROUP));
            pass.dispatch([groups[0], groups[1], 1]);
        }

        // 2. Optional entering reset for cascades that wrapped or reset.
        if let Some(entering_pass) = plan.entering {
            let mut pass = frame.compute(entering_pass);
            let mut update = base_update;
            update.states_storage = pass.storage(states, 0);
            let push = ProbesPush {
                update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                cascade_mask: state.cascade_mask,
                ..ProbesPush::default()
            };
            pass.set_pipeline(&pipelines.probes.entering);
            pass.push_constants(bytemuck::bytes_of(&push));
            let groups = (PROBES_PER_CASCADE * CASCADES as u32).div_ceil(ENTERING_GROUP);
            pass.dispatch([groups, 1, 1]);
        }

        // 3. Deterministic priority pair scheduler.
        {
            let mut pass = frame.compute(plan.schedule);
            let mut update = base_update;
            update.states_sampled = pass.sampled(states);
            let push = ProbesPush {
                update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                selected: pass.address(plan.selected),
                control: pass.address(plan.control),
                cascade_mask: state.cascade_mask,
                ..ProbesPush::default()
            };
            pass.set_pipeline(&pipelines.probes.schedule);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch([1, 1, 1]);
        }

        // 4. The aimed rays' ways, then ray tracing for selected pairs (skipped while frozen on static
        // scenes).
        {
            let mut pass = frame.compute(plan.ways);
            if pair_budget > 0 {
                let mut update = base_update;
                update.states_sampled = pass.sampled(states);
                // Of the frame, it reads only the lights.
                let shared = frame_data(lights_addr, &|_| 0);
                let push = ProbesPush {
                    update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                    nee: pass.address(plan.nee_buf),
                    selected: pass.address(plan.selected),
                    control: pass.address(plan.control),
                    frame: pass.upload(bytemuck::bytes_of(&shared))?.address(),
                    ..ProbesPush::default()
                };
                pass.set_pipeline(&pipelines.probes.ways);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([pair_budget * 2, 1, 1]);
            }
        }
        {
            let mut pass = frame.compute(plan.rays);
            if pair_budget > 0 {
                let mut update = base_update;
                update.irradiance_sampled = pass.sampled(irradiance);
                update.distances_sampled = pass.sampled(distances);
                update.states_sampled = pass.sampled(states);
                let shared = frame_data(lights_addr, &|image| pass.sampled(image));
                let trace = TraceData::scene(traced.data(&pass));
                let probes_push = ProbesPush {
                    update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                    rays: pass.address(plan.rays_buf),
                    nee: pass.address(plan.nee_buf),
                    selected: pass.address(plan.selected),
                    control: pass.address(plan.control),
                    cascade_mask: state.cascade_mask,
                    _pad: 0,
                    frame: 0,
                };
                let push = TracePush {
                    trace: pass.upload(bytemuck::bytes_of(&trace))?.address(),
                    frame: pass.upload(bytemuck::bytes_of(&shared))?.address(),
                    traced: traced.traced_address(),
                    sums: 0,
                    emitters: traced.emitters_address(),
                    tree: pass.address(plan.emitter_tree),
                    sky: 0,
                    coat: meshes.coat_address(),
                    emitter_count,
                    pass_param: 0,
                    probes: pass.upload(bytemuck::bytes_of(&probes_push))?.address(),
                };
                pass.set_pipeline(&pipelines.rays);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([pair_budget * 2, 1, 1]);
            }
        }

        // 5. Probe offset and active/OFF state update (runs BEFORE irradiance & distances).
        {
            let mut pass = frame.compute(plan.states);
            if pair_budget > 0 {
                let mut update = base_update;
                update.states_storage = pass.storage(states, 0);
                let push = ProbesPush {
                    update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                    rays: pass.address(plan.rays_buf),
                    nee: 0,
                    selected: pass.address(plan.selected),
                    control: pass.address(plan.control),
                    cascade_mask: state.cascade_mask,
                    _pad: 0,
                    frame: 0,
                };
                pass.set_pipeline(&pipelines.probes.states);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([pair_budget, 1, 1]);
            }
        }

        // 6. Irradiance integration (one workgroup per selected probe).
        {
            let mut pass = frame.compute(plan.irradiance);
            if pair_budget > 0 {
                let mut update = base_update;
                update.irradiance_storage = pass.storage(irradiance, 0);
                update.states_storage = pass.storage(states, 0);
                update.distances_sampled = pass.sampled(distances);
                let shared = frame_data(lights_addr, &|image| {
                    // It writes the probes' own images.
                    if plan.images.contains(&image) {
                        0
                    } else {
                        pass.sampled(image)
                    }
                });
                let shared = pass.upload(bytemuck::bytes_of(&shared))?.address();
                let push = ProbesPush {
                    update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                    rays: pass.address(plan.rays_buf),
                    nee: pass.address(plan.nee_buf),
                    selected: pass.address(plan.selected),
                    control: pass.address(plan.control),
                    cascade_mask: state.cascade_mask,
                    _pad: 0,
                    frame: shared,
                };
                pass.set_pipeline(&pipelines.probes.irradiance);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([pair_budget * 2, 1, 1]);
            }
        }

        // 7. Radial distance moment integration (one workgroup per selected pair).
        {
            let mut pass = frame.compute(plan.distances);
            if pair_budget > 0 {
                let mut update = base_update;
                update.distances_storage = pass.storage(distances, 0);
                let push = ProbesPush {
                    update: pass.upload(bytemuck::bytes_of(&update))?.address(),
                    rays: pass.address(plan.rays_buf),
                    nee: 0,
                    selected: pass.address(plan.selected),
                    control: pass.address(plan.control),
                    cascade_mask: state.cascade_mask,
                    _pad: 0,
                    frame: 0,
                };
                pass.set_pipeline(&pipelines.probes.distances);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([pair_budget, 1, 1]);
            }
        }

        frame.read_back(plan.read_control)
    }

    /// Declares the view focus histogram passes and readback in `graph` over `depth` (`size`).
    pub(crate) fn plan_focus(graph: &mut Graph, depth: ImageId, size: [u32; 2]) -> FocusPlan {
        let bins = graph.buffer("bounce light focus bins", FOCUS_BINS * 16);
        let focus = graph.buffer(FOCUS, 16);
        let clear = (graph.compute(label!("bounce light focus clear")))
            .write_buffer(bins)
            .add();
        let find = (graph.compute(label!("bounce light focus")))
            .sample(depth)
            .write_buffer(bins)
            .add();
        let band = (graph.compute(label!("bounce light focus band")))
            .read_buffer(bins)
            .write_buffer(focus)
            .add();
        let read = graph.read_back(label!("read bounce light focus"), focus);
        FocusPlan {
            depth,
            size,
            bins,
            focus,
            clear,
            find,
            band,
            read,
        }
    }

    /// Records `plan`'s focus passes for depth rendered by `world_from_clip`'s inverse from `eye`.
    pub(crate) fn record_focus(
        &self,
        frame: &mut Frame<'_>,
        plan: &FocusPlan,
        world_from_clip: Mat4,
        eye: Vec3,
    ) -> Result<()> {
        let _zone = gg_core::zone!("bounce light focus");
        let pipelines = &self.pipelines().probes;
        let push = |pass: &Compute<'_, '_>, depth, focus| FocusPush {
            world_from_clip,
            eye: eye.to_array(),
            depth,
            size: plan.size,
            bins: pass.address(plan.bins),
            focus,
            unused: [0; 2],
        };
        let mut pass = frame.compute(plan.clear);
        pass.set_pipeline(&pipelines.focus_clear);
        pass.push_constants(bytemuck::bytes_of(&push(&pass, 0, 0)));
        pass.dispatch([1, 1, 1]);
        drop(pass);
        let mut pass = frame.compute(plan.find);
        let depth = pass.sampled(plan.depth);
        pass.set_pipeline(&pipelines.focus_find);
        pass.push_constants(bytemuck::bytes_of(&push(&pass, depth, 0)));
        let [across, down] = plan.size.map(|side| side.div_ceil(STRIDE * GROUP));
        pass.dispatch([across, down, 1]);
        drop(pass);
        let mut pass = frame.compute(plan.band);
        let focus = pass.address(plan.focus);
        pass.set_pipeline(&pipelines.focus_band);
        pass.push_constants(bytemuck::bytes_of(&push(&pass, 0, focus)));
        pass.dispatch([1, 1, 1]);
        drop(pass);
        frame.read_back(plan.read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whole-cell snapping, floating-origin invariance, 1-cell slab move, and `±1` slot reuse.
    #[test]
    fn a_volume_holds_its_cascades_on_the_worlds_cells() {
        let light = BounceLight { spacing: 0.5 };
        let world_eyes = [
            DVec3::new(0.3, 1.7, -2.2),
            DVec3::new(1.0e6 + 0.3, 1025.0, -1.0e6 + 3.3),
        ];
        for world_eye in world_eyes {
            let reference = Volume::fit(light, DVec3::ZERO, world_eye, None, None, 1.0, None, 0);
            for origin in [
                DVec3::ZERO,
                world_eye - DVec3::new(0.7, 0.0, -3.1),
                world_eye,
            ] {
                let frame_eye = world_eye - origin;
                let volume = Volume::fit(light, origin, frame_eye, None, None, 1.0, None, 0);
                assert_eq!(volume.corners, reference.corners);
                let data = volume.data(origin, [1, 2, 3], true);
                assert_eq!(data.flags, PROBES_FLAG_HAS_SKY);
                for cascade in 0..CASCADES {
                    let spacing = f64::from(volume.spacing(cascade));
                    let corner = data.corners[cascade];
                    assert_eq!(f64::from(corner.w), spacing);
                    let first = origin
                        + DVec3::new(
                            f64::from(corner.x),
                            f64::from(corner.y),
                            f64::from(corner.z),
                        );
                    let cells = first / spacing - 0.5;
                    let off = (cells - cells.round()).abs().max_element();
                    assert!(
                        off < 1e-3,
                        "{world_eye} from {origin}: corner is {off} off a cell"
                    );
                    let eye_cell = (world_eye / spacing).floor();
                    let middle = cells.round() + DVec3::new(12.0, 6.0, 12.0);
                    assert_eq!(
                        eye_cell, middle,
                        "{world_eye} from {origin}, cascade {cascade}"
                    );
                }
                assert_eq!(data.irradiance, 1);
                assert_eq!(data.distances, 2);
                assert_eq!(data.states, 3);
            }
            // Focus-point centering snaps each cascade to the focus point's whole world cell.
            let focused = world_eye + DVec3::new(0.0, 0.0, -10.0);
            let anchored = Volume::fit(
                light,
                DVec3::ZERO,
                world_eye,
                Some(focused),
                Some(10.0),
                1.0,
                None,
                0,
            );
            for cascade in 0..CASCADES {
                let apart = f64::from(anchored.spacing(cascade));
                let expected_middle = (focused / apart).floor();
                let middle = (anchored.corners[cascade] + IVec3::new(12, 6, 12)).as_dvec3();
                assert_eq!(middle, expected_middle, "cascade {cascade}");
            }
            // A 1-cell move in cascade 0 moves only cascade 0 by 1 slab and advances its wrap by 1.
            let moved = Volume::fit(
                light,
                DVec3::ZERO,
                world_eye + DVec3::new(0.5, 0.0, 0.0),
                None,
                None,
                1.0,
                Some(&reference),
                0,
            );
            assert_eq!(
                moved.moved(&reference),
                [IVec3::X, IVec3::ZERO, IVec3::ZERO, IVec3::ZERO].map(Some)
            );
            let before = reference.data(DVec3::ZERO, [0; 3], false).wraps[0];
            let after = moved.data(DVec3::ZERO, [0; 3], false).wraps[0];
            assert_eq!((before[0] + 1) % 24, after[0]);
            assert_eq!(before[1], after[1]);
            assert_eq!(before[2], after[2]);
            assert_eq!(before[3], after[3]);
        }

        // Stepping `grown` by +1 or -1 reuses 3 of 4 cascade image slots.
        let fit = |dist, last: Option<&Volume>| {
            let unit = BounceLight { spacing: 1.0 };
            Volume::fit(
                unit,
                DVec3::ZERO,
                DVec3::ZERO,
                None,
                Some(dist),
                1.0,
                last,
                0,
            )
        };
        let base = fit(48.0, None);
        assert_eq!((base.grown, base.slots), (-1, [0, 1, 2, 3]));
        assert_eq!(base.spacing(0), 0.5);
        let up = fit(500.0, Some(&base));
        assert_eq!(up.grown, 0);
        assert_eq!(up.slots, [1, 2, 3, 0]);
        assert_eq!(
            up.moved(&base).map(|moved| moved.is_some()),
            [true, true, true, false]
        );
        let down = fit(10.0, Some(&up));
        assert_eq!(down.grown, -1);
        assert_eq!(down.slots, base.slots);
        assert_eq!(
            down.moved(&up).map(|moved| moved.is_some()),
            [false, true, true, true]
        );
    }

    /// Focus damping snaps on first read/cut, damps subsequent reads by 0.15, and octave
    /// hysteresis holds within `±0.75` and clamps transitions to `±1` step in `[-1, 14]`.
    #[test]
    fn focus_damping_and_octave_hysteresis_clamp_to_one_step() {
        let mut focus = Focus::default();
        let make_seen = |number, eye, cut| Seen {
            number,
            origin: DVec3::ZERO,
            eye,
            width: 1.0,
            cut,
            has_sky: true,
        };
        focus.saw(make_seen(1, DVec3::new(10.0, 0.0, 0.0), true), false);
        focus.saw(make_seen(2, DVec3::new(10.0, 0.0, 0.0), false), false);
        focus.saw(make_seen(3, DVec3::new(10.0, 0.0, 0.0), false), false);

        // First read after cut snaps immediately.
        focus.apply(1, [0.0, 0.0, -10.0, 32.0]);
        assert_eq!(focus.point, Some(DVec3::new(10.0, 0.0, -10.0)));
        assert_eq!(focus.damped_dist, Some(10.0));

        // Next read damps by 0.15 toward the new focus.
        focus.apply(2, [0.0, 0.0, -110.0, 32.0]);
        let expected_dist = 10.0 + (110.0 - 10.0) * FOCUS_DAMP;
        assert!((focus.damped_dist.expect("damped") - expected_dist).abs() < 1e-9);
        let expected_z = -10.0 + (-110.0 - -10.0) * FOCUS_DAMP;
        assert!((focus.point.expect("point").z - expected_z).abs() < 1e-9);

        // Sky-only and unknown frames leave focus untouched.
        focus.apply(3, [0.0, 0.0, 0.0, 0.0]);
        focus.apply(99, [1.0, 2.0, 3.0, 10.0]);
        assert!((focus.damped_dist.expect("damped") - expected_dist).abs() < 1e-9);

        // Floating-origin rebase shifts point and eyes without altering damped distance.
        focus.moved(Vec3::new(10.0, 0.0, 0.0));
        assert!((focus.point.expect("rebased").x - 0.0).abs() < 1e-9);
        assert!((focus.damped_dist.expect("invariant") - expected_dist).abs() < 1e-9);

        // Cut forgets focus and ignores pre-cut frame reads; post-cut frame snaps again.
        focus.cut();
        assert_eq!(focus.point, None);
        assert_eq!(focus.damped_dist, None);
        focus.apply(3, [0.0, 0.0, -5.0, 12.0]);
        assert_eq!(focus.point, None);
        focus.saw(make_seen(4, DVec3::ZERO, false), false);
        focus.apply(4, [0.0, 0.0, -5.0, 12.0]);
        assert_eq!(focus.damped_dist, Some(5.0));

        // Full reset (e.g. initial load completion) also clears focus and ignores pre-reset reads.
        focus.saw(make_seen(5, DVec3::ZERO, false), true);
        assert_eq!(focus.point, None);
        focus.apply(4, [0.0, 0.0, -9.0, 12.0]);
        assert_eq!(focus.point, None);
        focus.apply(5, [0.0, 0.0, -9.0, 12.0]);
        assert_eq!(focus.damped_dist, Some(9.0));

        // Octave hysteresis (`±0.75`) and `±1` clamp over `[-1, 14]` (`across = 96 * spacing`).
        let light = BounceLight { spacing: 1.0 };
        let fit = |dist: f64, last: Option<&Volume>| {
            Volume::fit(
                light,
                DVec3::ZERO,
                DVec3::ZERO,
                None,
                Some(dist),
                1.0,
                last,
                0,
            )
        };
        let mut vol = fit(96.0, None);
        assert_eq!(vol.grown, 0);
        // `log2(150/96) = 0.644 <= 0.75` holds 0.
        assert_eq!(fit(150.0, Some(&vol)).grown, 0);
        // `log2(60/96) = -0.678 >= -0.75` holds 0, and close views never shrink below `MIN_GROWN`.
        assert_eq!(fit(60.0, Some(&vol)).grown, 0);
        assert_eq!(fit(0.5, Some(&vol)).grown, MIN_GROWN);
        assert_eq!(fit(0.5, None).grown, MIN_GROWN);
        // Huge distance jump clamps to +1 per step.
        vol = fit(1.0e8, Some(&vol));
        assert_eq!(vol.grown, 1);
        // Returning inside `1.0 - 0.75 = 0.25` (`log2(120/96) = 0.322`) holds 1 (no oscillation).
        assert_eq!(fit(120.0, Some(&vol)).grown, 1);
        // Stepping repeatedly upward clamps at `MAX_GROWN = 14`.
        for _ in 0..30 {
            vol = fit(1.0e9, Some(&vol));
        }
        assert_eq!(vol.grown, MAX_GROWN);
        // Huge downward jump clamps to -1 per step, down to `MIN_GROWN`.
        let stepped_down = fit(0.01, Some(&vol));
        assert_eq!(stepped_down.grown, MAX_GROWN - 1);
        for _ in 0..30 {
            vol = fit(0.01, Some(&vol));
        }
        assert_eq!(vol.grown, MIN_GROWN);
    }

    /// A jump takes the focus along at once and drops reads from before it. One that leaves all but
    /// the coarsest cascade behind starts the probes over.
    #[test]
    fn a_jump_takes_the_focus_along() {
        let seen = |number| Seen {
            number,
            origin: DVec3::ZERO,
            eye: DVec3::new(10.0, 0.0, 0.0),
            width: 1.0,
            cut: false,
            has_sky: true,
        };
        let light = BounceLight { spacing: 1.0 };
        for (to, starts_over) in [(100.0, false), (110.0, true)] {
            let mut images = Images::default();
            images.focus.saw(seen(1), false);
            images.focus.saw(seen(2), false);
            images.focus.apply(1, [0.0, 0.0, -8.0, 32.0]);
            let volume = Volume::fit(light, DVec3::ZERO, seen(2).eye, None, None, 1.0, None, 0);
            assert_eq!(volume.spacing(2), 4.0, "24 probes across 96 units");
            images.last = Some(volume);
            images.jumped(DVec3::new(to, 0.0, 0.0));
            assert_eq!(images.cut_pending, starts_over, "to {to}");
            let point = (!starts_over).then_some(DVec3::new(to, 0.0, -8.0));
            assert_eq!(images.focus.point, point, "to {to}");
            images.focus.apply(2, [0.0, 0.0, -90.0, 32.0]);
            assert_eq!(images.focus.point, point, "a read from before {to}");
            images.jumped(DVec3::new(to + 1.0, 0.0, 0.0));
            assert!(images.cut_pending, "again with no frame since {to}");
        }
    }

    /// Pre-submit `prepare_frame` mutates nothing until `updated`, handles cuts across skipped
    /// frames, skips `entering_main` when stationary, and latches `initial_load_complete` once.
    #[test]
    fn pre_submit_prepare_does_not_mutate_until_updated() {
        let mut sched = SchedulerState::new(QUERIED_PAIRS);
        let mut images = Images {
            needs_clear: true,
            ..Images::default()
        };
        let light = BounceLight { spacing: 1.0 };
        let seen = |number, cut| Seen {
            number,
            origin: DVec3::ZERO,
            eye: DVec3::new(0.2, 1.5, 0.2),
            width: 1.0,
            cut,
            has_sky: true,
        };

        // Repeated pre-submit prepares (simulating skipped frames) leave all state untouched.
        let before_sched = sched;
        let state_a = sched.prepare_frame(&images, light, seen(1, false), 1, true, false);
        let state_b = sched.prepare_frame(&images, light, seen(1, false), 1, true, false);
        assert_eq!(sched, before_sched);
        assert!(images.needs_clear);
        assert!(images.last.is_none());
        assert!(!images.initial_load_complete);
        assert!(state_a.needs_clear);
        assert_eq!(state_a.update.pair_budget, MOST_PAIRS);
        let walked = SchedulerState::new(WALKED_PAIRS);
        let walked = walked.prepare_frame(&images, light, seen(1, false), 1, true, false);
        assert_eq!(walked.update.pair_budget, WALKED_PAIRS * RESET_MULTIPLIER);
        assert_eq!(state_a.update.bouncing, 0);
        assert_eq!(state_a.cascade_mask, 0b1111);
        assert_eq!(state_b.update.seed, state_a.update.seed);

        // Committing frame 1 (still partial/streaming) clears `needs_clear` but keeps initial load open.
        sched.updated(&mut images, &state_a, true, false, Readbacks::default());
        assert!(!images.needs_clear);
        assert!(!images.initial_load_complete);
        assert!(sched.settling());
        assert_eq!(state_a.corners()[0].w, 1.0);

        // Frame 2: stationary camera while still loading -> `entering_main` skipped (`cascade_mask == 0`).
        let state_2 = sched.prepare_frame(&images, light, seen(2, false), 1, true, false);
        assert!(!state_2.needs_clear);
        assert_eq!(state_2.cascade_mask, 0);
        // Multi-bounce waits for Tier-0 entering sweep (`raw_entering == 0`) to finish.
        assert_eq!(state_2.update.bouncing, 0);
        sched.updated(&mut images, &state_2, true, false, Readbacks::default());

        // Frame 3a: pre-gather looks ready, but gather discovers an unbuilt mesh (`partial_after == true`)
        // -> must NOT latch `initial_load_complete` yet. A partial-phase control readback shrinks
        // `active_pairs`; frame 3b's full reset must restore it so post-load cursor stride is
        // independent of how many partial frames ran.
        let state_3a = sched.prepare_frame(&images, light, seen(3, false), 1, false, true);
        assert!(state_3a.resets_all);
        assert_eq!(state_3a.cascade_mask, 0b1111);
        let partial_control = Readbacks {
            focus: None,
            control: Some((3, [512, 100, 1234, 100])),
        };
        sched.updated(&mut images, &state_3a, true, true, partial_control);
        assert!(!images.initial_load_complete);
        assert_eq!(sched.active_pairs, 1234);
        assert!(sched.settling());

        // Frame 3b: initial load actually completes (`!partial_after && streaming_empty_after`) ->
        // resets probes once + burst and latches `initial_load_complete`.
        let state_3 = sched.prepare_frame(&images, light, seen(4, false), 1, false, true);
        assert!(state_3.resets_all);
        assert_eq!(state_3.cascade_mask, 0b1111);
        assert_eq!(state_3.update.pair_budget, MOST_PAIRS);
        assert_eq!(state_3.next_cursor, state_a.next_cursor);
        sched.updated(&mut images, &state_3, false, true, Readbacks::default());
        assert_eq!(sched.active_pairs, TOTAL_PAIRS);
        assert!(images.initial_load_complete);

        // Mid-gameplay streaming later never triggers an initial-load reset.
        let state_4 = sched.prepare_frame(&images, light, seen(5, false), 1, false, false);
        assert!(!state_4.resets_all);
        assert_eq!(state_4.cascade_mask, 0);
        sched.updated(&mut images, &state_4, false, false, Readbacks::default());
        let state_5 = sched.prepare_frame(&images, light, seen(6, false), 1, false, true);
        assert!(!state_5.resets_all);
        assert_eq!(state_5.cascade_mask, 0);
        sched.updated(&mut images, &state_5, false, true, Readbacks::default());

        // Drain the burst's frames. The control read back then says that the probes are warm.
        let mut frame_num = 7;
        while sched.burst_frames > 0 {
            let st = sched.prepare_frame(&images, light, seen(frame_num, false), 1, false, true);
            // Stale readback from before frame 4 reset is ignored.
            let stale = Readbacks {
                focus: None,
                control: Some((3, [512, 0, 100, 0])),
            };
            sched.updated(&mut images, &st, false, true, stale);
            assert!(sched.settling());
            frame_num += 1;
        }
        let settle_state =
            sched.prepare_frame(&images, light, seen(frame_num, false), 1, false, true);
        // Burst remains active while unsettled entering/warming pairs are pending.
        assert_eq!(settle_state.update.pair_budget, MOST_PAIRS);
        assert_eq!(settle_state.probes.flags & PROBES_FLAG_MATURE_ONLY, 0);
        let settled_readback = Readbacks {
            focus: None,
            control: Some((frame_num - 2, [512, 0, 1000, 0])),
        };
        assert!(settle_state.resetting());
        assert_eq!(settle_state.update.steady_budget, MOST_PAIRS);
        sched.updated(&mut images, &settle_state, false, true, settled_readback);

        // Warm probes go on at a raised budget until each has had its updates. They count as settled
        // from the first of those that the view shows, which come at the lower budget.
        let mut refined = [0.0; 2];
        let steady_state = loop {
            let settling = sched.settling();
            let state =
                sched.prepare_frame(&images, light, seen(frame_num + 1, false), 1, false, true);
            assert!(!state.resetting());
            assert_eq!(state.update.steady_budget, state.update.pair_budget);
            if state.update.pair_budget == QUERIED_PAIRS {
                assert!(!settling);
                break state;
            }
            let budget = if settling {
                MOST_PAIRS
            } else {
                QUERIED_PAIRS * BURST_MULTIPLIER
            };
            assert_eq!(state.update.pair_budget, budget);
            refined[usize::from(!settling)] += updates(1000, budget);
            sched.updated(&mut images, &state, false, true, Readbacks::default());
            frame_num += 1;
        };
        assert_eq!(refined[0], UNSEEN_REFINES);
        let all = refined[0] + refined[1];
        assert!((REFINES..REFINES + 1.0).contains(&all), "{all} updates");
        assert_eq!(steady_state.update.bouncing, 1);
        assert_ne!(steady_state.probes.flags & PROBES_FLAG_MATURE_ONLY, 0);

        // A step to a farther view starts the new coarsest cascade over, and has what the last one kept
        // on in open air looked at again. A step to a nearer one starts the finest over.
        for (dist, grown, mask, marks) in [
            (1.0e4, 1, 0b1100, [0, 0, 2, 1]),
            (0.01, -1, 0b1001, [1, 0, 0, 0]),
        ] {
            images.focus.damped_dist = Some(dist);
            let stepped =
                sched.prepare_frame(&images, light, seen(frame_num + 1, false), 1, false, true);
            assert_eq!((stepped.volume.grown, stepped.cascade_mask), (grown, mask));
            assert_eq!(stepped.update.moved.map(|moved| moved[3]), marks);
        }
        images.focus.damped_dist = None;

        // A cut starts them over, so nothing's left to refine till they're warm again.
        (sched.refines, sched.unseen_refines) = (1.0, 1.0);
        // A cut latched via `Images::cut()` survives a skipped frame even if next frame has `cut: false`.
        // The octave survives it too, until the view's focus is read back.
        images.grown = -1;
        images.cut();
        assert!(images.cut_pending);
        let after_skip =
            sched.prepare_frame(&images, light, seen(frame_num + 1, false), 1, false, true);
        assert!(after_skip.resets_all);
        assert_eq!(after_skip.cascade_mask, 0b1111);
        assert_eq!(after_skip.volume.grown, -1);
        assert_eq!(after_skip.update.pair_budget, MOST_PAIRS);
        // Still latched before `updated`.
        assert!(images.cut_pending);
        sched.updated(&mut images, &after_skip, false, true, Readbacks::default());
        assert!(!images.cut_pending);
        assert!(sched.settling());
        assert_eq!((sched.refines, sched.unseen_refines), (0.0, 0.0));
    }

    /// A walk or a fast turn right after a cut ends the cut's reset, though probes scroll in all along.
    /// So its probes bounce light and warm, settled ones don't go on taking the reset's budget, and what
    /// the view averages can go on.
    #[test]
    fn a_view_that_moves_after_a_cut_ends_its_reset() {
        // The cells the view crosses in a frame. At half a cell, a scroll follows each before what it
        // brought in is read back as entered.
        for (cells, most_apart) in [(0.08, 15), (0.5, 2)] {
            let mut sched = SchedulerState::new(WALKED_PAIRS);
            let mut images = Images::default();
            let light = BounceLight { spacing: 1.0 };
            let (mut resetting, mut raised, mut bounceless) = (0, 0, 0);
            let mut scrolls = vec![1];
            for number in 1..=600 {
                let seen = Seen {
                    number,
                    origin: DVec3::ZERO,
                    eye: DVec3::X * (cells * number as f64),
                    width: 1.0,
                    cut: number == 1,
                    has_sky: true,
                };
                let state = sched.prepare_frame(&images, light, seen, 1, false, true);
                resetting += u32::from(state.resetting());
                raised += u32::from(state.update.steady_budget > WALKED_PAIRS);
                bounceless += u32::from(state.update.bouncing == 0);
                if state.cascade_mask != 0 {
                    scrolls.push(number);
                }
                // Of a room's 4,500 pairs on, those of a plane that scrolled in still warm, and in the
                // frame that brought them they enter.
                let control = number.checked_sub(2).map(|frame| {
                    let enters = scrolls.contains(&frame) || frame < 6;
                    (frame, [768, 288, 4500, if enters { 144 } else { 0 }])
                });
                let readbacks = Readbacks {
                    focus: None,
                    control,
                };
                sched.updated(&mut images, &state, false, true, readbacks);
            }
            let apart = scrolls.windows(2).skip(1).map(|two| two[1] - two[0]).max();
            assert!(
                apart.is_some_and(|apart| apart <= most_apart),
                "{apart:?} frames"
            );
            let budget = WALKED_PAIRS * RESET_MULTIPLIER;
            assert!(
                bounceless <= SWEEP_PAIRS.div_ceil(budget) + 1,
                "{bounceless} frames"
            );
            assert_eq!(resetting, RESET_PAIRS.div_ceil(budget) + 1);
            assert!(raised < 250, "{raised} frames of a raised budget");
        }
    }

    /// Frames that trace no probes, as where memory for the traced scene ran out, don't count toward a
    /// reset's end.
    #[test]
    fn a_reset_waits_for_frames_that_trace() {
        let mut sched = SchedulerState::new(QUERIED_PAIRS);
        let mut images = Images::default();
        let light = BounceLight { spacing: 1.0 };
        let mut resetting = 0;
        for number in 1..=200 {
            let seen = Seen {
                number,
                origin: DVec3::ZERO,
                eye: DVec3::ZERO,
                width: 1.0,
                cut: number == 1,
                has_sky: true,
            };
            let mut state = sched.prepare_frame(&images, light, seen, 1, false, true);
            if number <= 100 {
                assert!(state.resetting() && state.update.bouncing == 0);
                state.update.pair_budget = 0;
            }
            resetting += u32::from(state.resetting());
            sched.updated(&mut images, &state, false, true, Readbacks::default());
        }
        assert_eq!(resetting, 100 + RESET_PAIRS.div_ceil(MOST_PAIRS));
    }

    /// Probes that settled round a scene still loading settle again once it has loaded.
    ///
    /// The frame that gathers the last mesh leaves them settled, and the next one resets them.
    #[test]
    fn probes_stay_settling_until_the_loads_reset() {
        let mut sched = SchedulerState::new(WALKED_PAIRS);
        let mut images = Images {
            needs_clear: true,
            ..Images::default()
        };
        let light = BounceLight { spacing: 1.0 };
        let seen = |number| Seen {
            number,
            origin: DVec3::ZERO,
            eye: DVec3::ZERO,
            width: 1.0,
            cut: false,
            has_sky: false,
        };
        let settled = |number| Readbacks {
            focus: None,
            control: Some((number, [0, 0, 100, 0])),
        };
        // A mesh's hierarchy is still building when the probes round the others settle.
        let last = u64::from(BURST_FRAMES) + 3;
        for number in 1..=last {
            let state = sched.prepare_frame(&images, light, seen(number), 1, number > 1, true);
            sched.updated(&mut images, &state, true, true, settled(number));
            assert!(sched.settling());
        }
        assert_eq!((sched.unsettled_entering, sched.burst_frames), (0, 0));

        let gathers = sched.prepare_frame(&images, light, seen(last + 1), 1, true, true);
        assert!(!gathers.resets_all);
        sched.updated(&mut images, &gathers, false, true, settled(last + 1));
        assert!(sched.settling(), "settled a frame before the load's reset");

        let resets = sched.prepare_frame(&images, light, seen(last + 2), 1, false, true);
        assert!(resets.resets_all);
        sched.updated(&mut images, &resets, false, true, settled(last));
        assert!(sched.settling());
        assert!(images.initial_load_complete && !sched.reset_due);
    }

    /// A cut to a view whose scene still loads starts its probes over twice: at the cut, and once all
    /// of the scene is there. A cut within a scene that's there starts them over once.
    #[test]
    fn a_cut_to_a_scene_that_loads_resets_again_once_its_in() {
        let mut sched = SchedulerState::new(WALKED_PAIRS);
        let mut images = Images::default();
        let light = BounceLight { spacing: 1.0 };
        // Each frame's number, whether it cuts, and whether anything streams.
        let mut resets = |frames: &[(u64, bool, bool)]| {
            let reset = |&(number, cut, streams): &(u64, bool, bool)| {
                let seen = Seen {
                    number,
                    origin: DVec3::ZERO,
                    eye: DVec3::ZERO,
                    width: 1.0,
                    cut,
                    has_sky: false,
                };
                let state = sched.prepare_frame(&images, light, seen, 1, false, !streams);
                sched.updated(&mut images, &state, false, !streams, Readbacks::default());
                (state.resets_all, sched.settling())
            };
            frames.iter().map(reset).collect::<Vec<_>>()
        };
        let (again, goes_on) = ((true, true), (false, true));
        assert_eq!(
            resets(&[(1, true, false), (2, false, false)]),
            [again, goes_on]
        );
        assert_eq!(
            resets(&[(3, true, false), (4, false, false)]),
            [again, goes_on]
        );
        // What streams in play resets nothing.
        assert_eq!(resets(&[(5, false, true), (6, false, false)]), [goes_on; 2]);
        let loads = [
            (7, true, true),
            (8, false, true),
            (9, false, false),
            (10, false, false),
        ];
        assert_eq!(resets(&loads), [again, goes_on, again, goes_on]);
    }

    /// A lamp whose shadow's tiles come a frame late gives off what it did, and so does one dimmed by
    /// next to nothing. Other lamps, or the same in another order, don't.
    #[test]
    fn a_lamps_shadow_is_no_change_of_light() {
        let lamp = |x: f32, shadow_distance: f32| {
            GpuLight::new(&crate::RenderLight {
                kind: crate::RenderLightKind::Point,
                position: Vec3::new(x, 1.0, 0.0),
                direction: Vec3::NEG_Y,
                color: Vec3::ONE,
                range: None,
                shadow_distance: Some(shadow_distance),
                size: 0.0,
            })
        };
        let lights = fingerprint_lights(&[lamp(0.0, 0.0), lamp(1.0, 0.0)]);
        assert_eq!(
            lights,
            fingerprint_lights(&[lamp(0.0, 0.0), lamp(1.0, 8.0)])
        );
        for other in [
            &[lamp(1.0, 0.0), lamp(0.0, 0.0)][..],
            &[lamp(0.0, 0.0), lamp(2.0, 0.0)],
            &[lamp(0.0, 0.0)],
            &[],
        ] {
            assert_ne!(lights, fingerprint_lights(other));
        }
        let dimmed = |color: f32| {
            let light = crate::RenderLight {
                kind: crate::RenderLightKind::Directional,
                position: Vec3::ZERO,
                direction: Vec3::NEG_Y,
                color: Vec3::splat(color),
                range: None,
                shadow_distance: None,
                size: 0.0,
            };
            fingerprint_lights(&[GpuLight::new(&light)])
        };
        assert_eq!(dimmed(1.0), dimmed(0.999));
        assert_ne!(dimmed(1.0), dimmed(0.98));
    }

    /// Still scenes' probes keep more updates, and stop once their means are as long as they get;
    /// a change of the lights or the meshes makes them look for new light, for a few sweeps.
    #[test]
    fn a_still_scene_remembers_longer_then_freezes_and_wakes_on_change() {
        // Six frames to update every probe once, and two after a change.
        const PAIRS: Pairs = Pairs {
            active: 50,
            warming: 0,
            budget: 10,
            burst: 30,
            steady: 10,
        };
        const SWEEP: u32 = 6;
        const FOLLOW: u32 = RELIT_LOOKS | RELIT_FOLLOWS;
        let sig = |lights: u64, meshes: u64, scene: u64| SceneSignature {
            mesh_changes: meshes,
            surface_changes: 1,
            scene_changes: scene,
            draws_hash: [0, 0],
            lights_hash: [lights, lights],
            sun_bits: [0; 3],
            emitter_count: 0,
            origin_bits: [0, 0, 0],
            emission_bits: 0,
            sky: SkySignature::new(None, None),
        };
        let base = sig(42, 1, 1);
        let step = |tracker: &mut StaticTracker, eligible, signature| {
            let scene = Scene {
                eligible,
                ..Scene::default()
            };
            let pending = tracker.evaluate(signature, scene, PAIRS);
            *tracker = pending.tracker;
            pending
        };
        let mut tracker = StaticTracker::default();
        // Settling doesn't count as still, and a first frame's lights are no change.
        for _ in 0..3 {
            let settling = step(&mut tracker, false, base);
            assert_eq!((settling.frozen, settling.history), (false, LIVE_HISTORY));
            assert_eq!((tracker.quiet_frames, settling.relit), (0, 0));
        }
        let quiet = MOST_HISTORY * SWEEP;
        for frame in 1..=quiet {
            let still = step(&mut tracker, true, base);
            assert!(!still.frozen, "froze on still frame {frame}");
            let grown = LIVE_HISTORY + (frame - 1) / SWEEP;
            assert_eq!(
                still.history,
                grown.min(MOST_HISTORY),
                "on still frame {frame}"
            );
        }
        // A few probes that go on warming raise the budget, not what settled ones get of it.
        let few = Pairs {
            warming: 1,
            budget: PAIRS.burst,
            ..PAIRS
        };
        let still = Scene {
            eligible: true,
            ..Scene::default()
        };
        let mut early = tracker;
        early.quiet_frames = quiet - 1;
        assert!(!early.evaluate(base, still, few).frozen);
        assert!(step(&mut tracker, true, base).frozen);

        // Something that moves wakes them, and doesn't have them look for new light.
        let mut moved = tracker;
        let live = step(&mut moved, true, sig(42, 1, 2));
        assert_eq!((live.frozen, live.history), (false, LIVE_HISTORY));
        assert_eq!(live.relit, 0);

        // Lights do, in rounds that go on for as long as the lights change, and at the burst's budget
        // for the first few.
        let mut lit = tracker;
        let mut light = 43;
        // The last change comes as round `changes` ends, which counts as the first of as many more as one
        // change takes.
        let changes = 2 * RELIT_ROUNDS;
        for round in 0..changes + RELIT_ROUNDS - 1 {
            let burst = round < RELIT_ROUNDS;
            let looks = if burst { 0..2 } else { 0..5 };
            let budget = if burst { PAIRS.burst } else { PAIRS.budget };
            for frame in looks {
                light += u64::from(round < changes);
                let relit = step(&mut lit, true, sig(light, 1, 1));
                assert_eq!((relit.relit, relit.frozen), (FOLLOW, false));
                assert_eq!((relit.found, relit.pair_budget), (frame * budget, budget));
            }
            // Settled probes trace their last rays again, and take new ones in every other frame once
            // they've looked for more rounds than one change takes.
            for frame in 0..RELIT_LEAST {
                light += u64::from(round < changes);
                let relit = step(&mut lit, true, sig(light, 1, 1));
                let new_rays = round >= RELIT_ROUNDS && frame % 2 == 1;
                let again = if new_rays { 0 } else { RELIT_FOLLOWS };
                assert_eq!(
                    (relit.relit, relit.pair_budget),
                    (RELIT_WARMS | again, budget)
                );
            }
        }
        assert_eq!(step(&mut lit, true, sig(light, 1, 1)).relit, 0);
        // So they do under a lamp that blinks, though it's still for some rounds between.
        let mut blinks = tracker;
        let blinking = (0..600).map(|frame| 42 + frame / 30 % 2);
        let new_rays = blinking
            .filter(|&light| step(&mut blinks, true, sig(light, 1, 1)).relit == RELIT_WARMS)
            .count();
        assert!(new_rays > 100, "{new_rays} frames of new rays");

        // Probes still warming hold up the next round.
        let mut slow = tracker;
        for _ in 0..40 {
            let warming = Pairs {
                warming: 2,
                ..PAIRS
            };
            let pending = slow.evaluate(sig(43, 1, 1), Scene::default(), warming);
            slow = pending.tracker;
        }
        assert_eq!((slow.relit_rounds, slow.relit_finds), (RELIT_ROUNDS, false));

        // What surfaces are made of changes the light too. Only where the sun jumps do probes look by
        // new rays, in every round for that change and in none after.
        let painted = SceneSignature {
            surface_changes: 2,
            ..base
        };
        let shone = |sun: f32| SceneSignature {
            lights_hash: [u64::from(sun.to_bits()); 2],
            sun_bits: [0.0, sun, 0.0].map(f32::to_bits),
            ..base
        };
        let shines = tracker.evaluate(shone(1.0), still, PAIRS);
        assert_eq!(
            tracker.evaluate(painted, still, PAIRS).relit,
            FOLLOW,
            "a material"
        );
        assert_eq!(shines.relit, RELIT_LOOKS, "the sun came");
        let mut sunny = tracker;
        for (sun, relit) in [(1.0, RELIT_LOOKS), (1.1, FOLLOW)] {
            let mut looks = Vec::new();
            for _ in 0..RELIT_ROUNDS * (2 + RELIT_LEAST) {
                looks.push(step(&mut sunny, true, shone(sun)).relit);
            }
            looks.retain(|&look| look & RELIT_LOOKS != 0);
            assert_eq!(looks, [relit; 2 * RELIT_ROUNDS as usize], "a sun of {sun}");
            assert_eq!(step(&mut sunny, true, shone(sun)).relit, 0);
        }
        // One that changes by a fifth within a round jumps too, and not one that takes many.
        for (each, jumps) in [(0.06, true), (0.001, false)] {
            let mut sweeps = sunny;
            let suns = (1..100).map(|frame| 1.1 + each * frame as f32);
            let anew = suns.map(|sun| step(&mut sweeps, true, shone(sun)).relit);
            assert_eq!(anew.into_iter().any(|relit| relit == RELIT_LOOKS), jumps);
        }

        // Where meshes load, probes turned off look too: once all of them are traced, and those that a
        // cut reset are warm. The reset itself forgets what came before it.
        let scene = |partial, reset, starting| Scene {
            eligible: false,
            partial,
            reset,
            starting,
        };
        for (partial, meshes) in [(false, 2), (true, 1)] {
            let sig = sig(42, meshes, 1);
            let pending = tracker.evaluate(sig, scene(partial, false, false), PAIRS);
            let look = if partial {
                RELIT_WAITS
            } else {
                FOLLOW | RELIT_REBUILT
            };
            assert_eq!(pending.relit, look);
            let waiting = tracker.evaluate(sig, scene(partial, false, true), PAIRS);
            assert_eq!(waiting.relit, 0);
            let after = |reset| {
                let scene = scene(false, reset, reset);
                let reset = waiting.tracker.evaluate(sig, scene, PAIRS).tracker;
                reset.evaluate(sig, self::Scene::default(), PAIRS).relit
            };
            assert_eq!(
                [after(false), after(true)],
                [RELIT_LOOKS | RELIT_REBUILT, 0]
            );
        }

        // While meshes keep coming, even in every frame, each look ends all the same, and lets those that
        // scrolled in enter.
        for every in [1, 3] {
            let mut streams = tracker;
            let mut looks = Vec::new();
            for frame in 0..2 * (TOTAL_PAIRS.div_ceil(PAIRS.burst) + RELIT_LEAST) {
                let sig = sig(42, 2 + u64::from(frame / every), 1);
                looks.push(step(&mut streams, false, sig).relit);
            }
            looks.dedup_by_key(|look| *look & (RELIT_LOOKS | RELIT_REBUILT));
            let look = [FOLLOW | RELIT_REBUILT, RELIT_WARMS | RELIT_FOLLOWS];
            assert!(looks.starts_with(&[look, look].concat()), "{looks:?}");
        }

        // A view cut to other lights and meshes resets the probes in the frame that brings them, so
        // there's nothing to look for once they're warm, unless some of the meshes aren't traced yet.
        let cut = |partial| {
            let sig = sig(43, 2, 2);
            let reset = tracker.evaluate(sig, scene(partial, true, true), PAIRS);
            let warm = reset.tracker.evaluate(sig, self::Scene::default(), PAIRS);
            (reset.relit, warm.relit)
        };
        assert_eq!(
            [cut(false), cut(true)],
            [(0, 0), (0, RELIT_LOOKS | RELIT_REBUILT)]
        );

        tracker.reset();
        assert_eq!(tracker, StaticTracker::default());
    }
}
