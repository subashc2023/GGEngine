//! Bounce light: probes round what the view shows nearest that trace the world, whose light lit
//! shading takes from all around in place of the sky's.
//!
//! `shaders/bounce.slang` defines how shading reads the probes and how their atlases store them.
//! This module places the cascades, schedules probe updates, and plans and records the compute
//! passes before the view's each frame that takes bounce light:
//!
//! 1. **`bounce light clear`** (only when images were freshly allocated) zeroes all four probe
//!    atlases (`probes.slang`'s `clear_main`).
//! 2. **`bounce light entering`** (only when `cascade_mask != 0`) resets newly wrapped or reset
//!    cells in the states atlas (`probes.slang`'s `entering_main`).
//! 3. **`bounce light schedule`** deterministically selects up to `pair_budget` pairs into
//!    `selected`, those that warm and those that the view reads first, and writes stats into
//!    `control` (`probes.slang`'s `schedule_main`).
//! 4. **`bounce light ways`** picks the ways of [`AIMED_RAYS`] rays round the lamps that light a
//!    probe most (`probes.slang`'s `ways_main`).
//! 5. **`bounce light rays`** traces [`RAYS`] primary rays, those aimed, and [`NEE_RAYS`] emitter NEE
//!    rays per probe through [`TracedScene`] (`trace.slang`'s `probes_main` / `probes_walk_main`).
//! 6. **`bounce light states`** updates probe offsets and active/OFF states before blending and
//!    packs per-half flags into `selected.y` (`probes.slang`'s `states_main`).
//! 7. **`bounce light irradiance`** and **`bounce light distances`** blend rays for active probes
//!    into the irradiance atlas, and the distance atlas and that of the sky's shares
//!    (`probes.slang`'s `irradiance_main`, `distances_main`).
//!
//! The cascades anchor camera-forward using a damped near-median depth focus ([`Focus`]), which
//! **`bounce light focus`** computes in post passes (`shaders/focus.slang`) and reads back two
//! frames later. **`bounce light seen`** then marks the probes that the view's depth reads, for the
//! next frames to update more often (`probes.slang`'s `seen_main`).
//!
//! All pre-submit preparation is pure (`&self`, `&Images`); persistent pass and image state mutates
//! only in [`BounceLightPass::updated`] after `frame.submit()` succeeds.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::{DVec3, IVec3, Mat4, Vec3, Vec4, libm};
use gg_core::{Result, label};
use gg_gpu::{
    BufferId, Compute, ComputePass, ComputePipeline, Device, Frame, Graph, ImageId, MemoryBudget,
    PassId, StorageFormat, StorageImage, Target,
};

use crate::light::{GpuLight, HeldLights};
use crate::mesh::{FrameData, MeshPass};
use crate::sky::Source;
use crate::trace::{TraceData, TracePush, spirv};
use crate::traced::TracedScene;
use crate::{Atmosphere, Draws};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/probes.spv"));
static FOCUS_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/focus.spv"));

/// Light that bounces off the view's models into shade via cascades of irradiance probes.
///
/// Each probe holds the light reaching it from every way, from rays traced a few frames apart.
/// Lit shading takes it in place of the sky's light, diffused and reflected, so what's covered
/// loses the sky it can't see and gains the light round it. Only models bounce light or cover, as
/// they're posed: not sprites or games' shaders.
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
/// What's nearer than about a cell can fall between the probes. What's farther they see well enough.
pub(crate) const OCCLUSION_CELLS: f32 = 1.0;

/// The images bounce light keeps: irradiance, distances, states and the sky's shares.
pub(crate) const TARGETS: usize = 4;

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

/// Base pairs updated per frame through ray queries, and through walked hierarchies or a Mac's hardware.
const QUERIED_PAIRS: u32 = 512;
const WALKED_PAIRS: u32 = 256;

/// How many times the base budget a frame updates while probes that came in warm, and while they look for
/// light that changed. A walk through Sponza at 4.8 units a second needs it all: a tenth of the view's
/// bounce light is at least 12% off with it, and 29% with twice the base budget.
const BURST_MULTIPLIER: u32 = 3;
/// How many times the base budget a frame updates from a reset of every probe until they've settled:
/// they're warm, and those that the view reads have had `REFINED_AGE` updates (`shaders/probes.slang`).
/// The view shows no light worth keeping till then, so what matters is how few frames that takes.
const RESET_MULTIPLIER: u32 = 12;
/// The most frames past a reset's warming for the probes that the view reads to settle: one for each of the
/// 22 updates they have yet to take, and some more. A view that moves on keeps bringing in others.
const MOST_REFINES: u32 = 32;
/// The pairs that frames' budgets add up to by which every probe has entered after a reset: some enter
/// twice, and others scroll in meanwhile.
const SWEEP_PAIRS: u32 = 2 * TOTAL_PAIRS;
/// The pairs they add up to by which a reset's probes are warm, however many are on: past the sweep, the
/// 9 updates that take one from its first to `WARM_AGE` (`shaders/bounce.slang`).
const RESET_PAIRS: u32 = SWEEP_PAIRS + 9 * TOTAL_PAIRS;
/// The most pairs a frame updates: a cascade's.
const MOST_PAIRS: u32 = PAIRS;
/// The frames a raised budget lasts at least, after a cut, a finished load or an octave step.
const BURST_FRAMES: u32 = 6;
/// The frames past a reset's or a cut's budget for which what comes in with it may still raise the budget.
/// In Sponza, light settles some 50 frames after a cut back.
const LAST_FRAMES: u64 = 48;

/// The pairs of probes that may enter or warm while the rest count as settled: those that turn on in
/// open air once a ray finds something thin near them. Each warms unseen (`probe_maturity` in
/// `shaders/bounce.slang`).
const FEW_PAIRS: u32 = TOTAL_PAIRS / 256;
/// Of the pairs that the view reads, one in so many may be unsettled then.
const FEW_SEEN: u32 = 32;

/// The most updates a probe's running mean holds, while nothing changes: `MOST_HISTORY` in
/// `shaders/bounce.slang`. Its newest update then weighs 0.8% of it.
const MOST_HISTORY: u32 = 256;

/// The least updates a probe's running mean may hold in a world that changes: each new one then
/// weighs 2.5% (`NEWER` in `shaders/probes.slang`) and light that's gone fades in about 40.
const LIVE_HISTORY: u32 = 83;

/// The frames in which light that's gone fades from probes that the view reads, in a world that changes.
/// The more often they update, the more updates their means may hold for that, and the less they stray.
const LIVE_FRAMES: u32 = 400;

/// How often settled pairs update beside each other: those that the view reads, those that it doesn't, and
/// those turned off (`SEEN_RATE`, `UNSEEN_RATE` and `OFF_RATE` in `shaders/probes.slang`, times 4).
const SEEN_SHARE: u32 = 32;
const UNSEEN_SHARE: u32 = 4;
const OFF_SHARE: u32 = 1;

/// Rounds in which probes look for new light after the lights or the meshes change: the first finds
/// the lights' own, and the others what bounces of it. By a model of a white room, 4 leave it within 1% of
/// where a lamp that dims by 15% takes it, and 3% where that's 40%.
const RELIT_ROUNDS: u32 = 4;

/// The frames that probes found relit warm for at least, before how many still do is read back.
const RELIT_LEAST: u32 = 6;
/// And at most, in frames. Those round one that warms may start over by its noise, and it by theirs, for
/// good.
const RELIT_MOST: u32 = 32;

/// The radius, in [`BounceLight::spacing`]s, from which what comes, goes, leaves rest or comes to it has
/// probes look for what it changed ([`MeshPass::stirred`]): a door's. Smaller things block few of their
/// rays, and they find those by new ones.
const STIRS_LEAST: f32 = 1.0;

/// Such a look's rounds are paid back over [`STIRS_SHARE`] times as many frames. While fewer than
/// [`STIRS_OWED`] are owed it takes the burst's budget, and past twice as many it waits. So probes look at
/// once for a door, though it's opened and closed twice within 12 s in a hall, and in a third of the
/// frames for what stirs for good, as machines do.
const STIRS_SHARE: u32 = 3;
const STIRS_OWED: u32 = 720;

/// Bits of `ProbesUpdate::relit`: what probes do after the lights or the scene change, as
/// `shaders/bounce.slang` says.
const RELIT_LOOKS: u32 = 1;
const RELIT_WARMS: u32 = 2;
const RELIT_FOLLOWS: u32 = 4;
const RELIT_REBUILT: u32 = 8;
const RELIT_WAITS: u32 = 16;
const RELIT_RENEWS: u32 = 32;

/// The share of the sun's light that must come, go or turn within a round for probes to look for it by new
/// rays. Those that missed its patch before can't say what changed.
const SUN_JUMPS: f32 = 0.2;

/// The images' debug names.
pub(crate) const NAMES: [&str; TARGETS] = [
    "bounce light irradiance",
    "bounce light distances",
    "bounce light states",
    "bounce light sky",
];

/// Atlas dimensions in texels: irradiance over the guides (`768x4608`), distances (`768x4608`), states
/// over two texels a probe of what its last rays found, one of its turns and two of its walls
/// (`96x1728`), and how much
/// of the sky shows by direction (`384x2304`, in bytes).
pub(crate) const SIZES: [[u32; 2]; TARGETS] = [
    [
        96 * IRRADIANCE_TILE,
        2 * 72 * IRRADIANCE_TILE * CASCADES as u32,
    ],
    [48 * 16, 72 * 16 * CASCADES as u32],
    [96, 6 * 72 * CASCADES as u32],
    [48 * 8, 72 * 8 * CASCADES as u32],
];

/// Workgroup side in `probes.slang`'s `clear_main` (`[numthreads(8, 8, 1)]`).
const CLEAR_GROUP: u32 = 8;
/// Texels a side of a probe's irradiance and of its guide (`IRRADIANCE_TILE` in
/// `shaders/bounce.slang`).
const IRRADIANCE_TILE: u32 = 8;

/// Workgroup threads in `probes.slang`'s `entering_main` (`[numthreads(64, 1, 1)]`).
const ENTERING_GROUP: u32 = 64;

/// Words of the GPU's control counters, and indices into them
/// (`{ selected_pairs, unsettled_pairs, active_pairs, entering_pairs, seen_pairs, young_pairs, 0, 0 }`).
const CONTROL_WORDS: usize = 8;
const CONTROL_ENTERING_INDEX: usize = 1;
const CONTROL_ACTIVE_INDEX: usize = 2;
const CONTROL_RAW_ENTERING_INDEX: usize = 3;
const CONTROL_SEEN_INDEX: usize = 4;
const CONTROL_YOUNG_INDEX: usize = 5;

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

/// The pixels between the points of the view that mark the probes it reads, and the workgroup side of
/// `probes.slang`'s `seen_main`.
const SEEN_STRIDE: u32 = 8;
const SEEN_GROUP: u32 = 8;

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
    /// Deterministic RNG seed, 1 more in each frame that updates probes.
    pub(crate) seed: u32,
    /// Maximum pairs scheduled this frame.
    pub(crate) pair_budget: u32,
    /// While probes look for new light, how many frames before this one did so.
    pub(crate) looked: u32,
    /// [`history`](Self::history), of a probe that the view doesn't read.
    pub(crate) unseen_history: u32,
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
    /// How many updates a probe that the view reads remembers, at most [`MOST_HISTORY`].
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
    assert!(offset_of!(ProbesUpdate, looked) == 208);
    assert!(offset_of!(ProbesUpdate, unseen_history) == 212);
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
    /// Device address of the control counters buffer, of [`CONTROL_WORDS`].
    pub(crate) control: u64,
    /// Bitmask of cascades needing `entering_main`.
    pub(crate) cascade_mask: u32,
    /// Storage slot of the sky's shares, for the passes that write them.
    pub(crate) shares: u32,
    /// Device address of the frame's data, for the irradiance pass.
    pub(crate) frame: u64,
    /// Device address of [`ProbesView`], for the pass that marks what the view reads.
    pub(crate) view: u64,
}

const _: () = {
    assert!(size_of::<ProbesPush>() <= 128);
    assert!(size_of::<ProbesPush>() == 64);
    assert!(offset_of!(ProbesPush, update) == 0);
    assert!(offset_of!(ProbesPush, rays) == 8);
    assert!(offset_of!(ProbesPush, nee) == 16);
    assert!(offset_of!(ProbesPush, selected) == 24);
    assert!(offset_of!(ProbesPush, control) == 32);
    assert!(offset_of!(ProbesPush, cascade_mask) == 40);
    assert!(offset_of!(ProbesPush, shares) == 44);
};

/// `ProbesView` in `shaders/bounce.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct ProbesView {
    world_from_clip: Mat4,
    eye: [f32; 3],
    depth: u32,
    size: [u32; 2],
    unused: [u32; 2],
}

const _: () = {
    assert!(size_of::<ProbesView>() == 96);
    assert!(offset_of!(ProbesView, eye) == 64);
    assert!(offset_of!(ProbesView, depth) == 76);
    assert!(offset_of!(ProbesView, size) == 80);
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

    /// Whether it holds none of `last`'s probes but the coarsest cascade's. Those alone show a new place
    /// dark for some frames, and probes that all start over settle sooner.
    fn leaves(&self, last: &Volume) -> bool {
        self.moved(last)[CASCADES - 2]
            .is_none_or(|by| by.abs().cmpge(IVec3::from_array(PROBES)).any())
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
    /// Whether what lights the probes at a cut is so unlike the last frame's that they had better start
    /// over ([`BounceLightPass::lit_anew`]).
    pub(crate) elsewhere: bool,
    /// Horizontal view width one unit in front of the eye (`2 * tan(fov_x / 2)`).
    pub(crate) width: f64,
    /// Whether this frame cuts to another view.
    pub(crate) cut: bool,
    /// Whether a sky (atmosphere or image sky) lights the scene.
    pub(crate) has_sky: bool,
}

/// Completed GPU readbacks copied from [`Frame::buffer_read`] before `frame.submit()`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Readbacks {
    /// `(frame_number, [mean_x, mean_y, mean_z, point_count])` from [`FOCUS`].
    pub(crate) focus: Option<(u64, [f32; 4])>,
    /// `(frame_number, control counters)` from [`CONTROL`].
    pub(crate) control: Option<(u64, [u32; CONTROL_WORDS])>,
}

impl Readbacks {
    /// Parses completed [`FOCUS`] and [`CONTROL`] buffer readbacks from `frame`.
    pub(crate) fn from_frame(frame: &Frame<'_>) -> Self {
        Self {
            focus: parse_words(frame.buffer_read(FOCUS), f32::from_ne_bytes),
            control: parse_words(frame.buffer_read(CONTROL), u32::from_ne_bytes),
        }
    }
}

/// Parses a buffer readback into `N` words, each by `word`.
fn parse_words<T, const N: usize>(
    (frame, bytes): (u64, &[u8]),
    word: fn([u8; 4]) -> T,
) -> Option<(u64, [T; N])> {
    if frame == 0 {
        return None;
    }
    let words = bytes.as_chunks::<4>().0.first_chunk::<N>()?;
    Some((frame, words.map(word)))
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
    /// Whether they're a guess, which the first read after a cut replaces.
    guessed: bool,
}

impl Focus {
    /// Records that `seen.number` submitted from frame-space `seen.eye`, resetting on full probe resets
    /// so pre-reset focus reads cannot shift post-load cascade placement.
    fn saw(&mut self, seen: Seen, reset: bool) {
        if seen.cut || reset {
            self.since = seen.number;
        }
        if reset {
            self.point = None;
            self.damped_dist = None;
        }
        self.last_seen = self.last_seen.max(seen.number);
        self.eyes[(seen.number % 4) as usize] = (seen.number, seen.eye);
    }

    /// Drops reads from before a cut to frame-space `eye`, which looks along `ahead`, even where frames
    /// are skipped. Until the first read after it, the view is taken to look as far as the last one.
    fn cut(&mut self, eye: DVec3, ahead: DVec3) {
        self.since = self.last_seen.saturating_add(1);
        self.point = self.damped_dist.map(|dist| eye + ahead * dist);
        self.guessed = true;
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
            (Some(prev_point), Some(prev_dist)) if !self.guessed => {
                self.point = Some(prev_point.lerp(seen_point, FOCUS_DAMP));
                self.damped_dist = Some(prev_dist + (seen_dist - prev_dist) * FOCUS_DAMP);
            }
            _ => {
                self.point = Some(seen_point);
                self.damped_dist = Some(seen_dist);
                self.guessed = false;
            }
        }
    }
}

/// The most scenes whose probes are put by, and the most of the memory that the driver gives the process
/// for them, as one in so many bytes.
const MOST_PLACES: usize = 12;
const PLACES_SHARE: u64 = 32;

/// How many scenes' probes may be put by in what `memory` leaves: none past three quarters of it.
pub(crate) fn most_places(memory: MemoryBudget) -> usize {
    // All but the shares of the sky hold halves.
    let [halves @ .., bytes] = SIZES.map(|[x, y]| u64::from(x * y));
    let bytes = halves.iter().sum::<u64>() * 8 + bytes * 4;
    if memory.usage + bytes > memory.budget / 4 * 3 {
        return 0;
    }
    MOST_PLACES.min((memory.budget / PLACES_SHARE / bytes) as usize)
}

/// A scene's probes, put by as a cut swapped it for another, for a cut back to it.
struct Place {
    /// What stood there and not in the scene that came instead, as [`MeshPass::standing`] says.
    stood: Vec<u64>,
    images: [StorageImage; TARGETS],
    volume: Volume,
    seed: u32,
    active_pairs: u32,
    signature: SceneSignature,
    lights: HeldLights,
    /// How far the view looked ([`Focus::damped_dist`]).
    looked: Option<f64>,
    /// Whether they had yet to follow the scene's last change.
    behind: bool,
}

impl Place {
    /// Whether what `came` is what stood there, but for an eighth that may have moved meanwhile.
    fn is(&self, came: &[u64]) -> bool {
        let same = self.stood.len() - apart(&self.stood, came).len();
        8 * same >= 7 * self.stood.len().max(came.len())
    }
}

/// Those of `these` that aren't among `those`, both in order.
fn apart(these: &[u64], those: &[u64]) -> Vec<u64> {
    let mut those = those.iter().peekable();
    let gone = these.iter().filter(|this| {
        while those.next_if(|that| that < this).is_some() {}
        those.next_if_eq(this).is_none()
    });
    gone.copied().collect()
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
    /// Latched on [`Images::cut`] so a skipped frame right after a cut never drops it.
    cut_pending: bool,
    /// Latched on [`Images::elsewhere`], alike.
    elsewhere: bool,
    /// The greatest radius told [`Images::stirred`], alike.
    stirred: f32,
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
    /// The probes put by, those of the scene left longest ago first.
    places: Vec<Place>,
    /// [`MeshPass::meshes_gone`] as they were put by.
    meshes_gone: u64,
}

impl Images {
    /// Lazily stages the probe atlases on first active frame without touching committed state until
    /// `Frames::begin` succeeds.
    pub(crate) fn prepare(&mut self, device: &Arc<Device>) -> Result<()> {
        self.staged = None;
        if self.active.is_some() {
            return Ok(());
        }
        let [irradiance, distances, states, shares] = [0, 1, 2, 3].map(|i| {
            let format = if i < 3 {
                StorageFormat::Rgba16f
            } else {
                StorageFormat::Rgba8
            };
            StorageImage::with_format(device, SIZES[i], 1, format, NAMES[i])
        });
        self.staged = Some([irradiance?, distances?, states?, shares?]);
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

    /// Latches a cut to frame-space `eye`, which looks along `ahead`, so skipped frames keep it.
    ///
    /// Probes are the world's, not the view's. So where the world is the same one, those that the new view
    /// stands among go on, as if it had walked there.
    pub(crate) fn cut(&mut self, eye: DVec3, ahead: DVec3) {
        self.cut_pending = true;
        self.focus.cut(eye, ahead);
    }

    /// Whether a cut has yet to be drawn.
    pub(crate) fn cuts(&self) -> bool {
        self.cut_pending
    }

    /// Latches that the scene became another: most of what stood in it was swapped for something else.
    /// Its probes then start over, if a cut comes with it or has yet to settle.
    pub(crate) fn elsewhere(&mut self) {
        self.elsewhere = true;
    }

    /// Latches that a part of the scene of `radius` came, went, left where it held still or came to rest
    /// ([`MeshPass::stirred`]). The probes that go on then look whether they see through what's new.
    pub(crate) fn stirred(&mut self, radius: f32) {
        self.stirred = self.stirred.max(radius);
    }

    /// Moves the cascades along with the view as it jumps to frame-space `eye`, which looks along `ahead`.
    /// The probes that stay among them go on.
    ///
    /// Past the reach of all but the coarsest cascade it's a cut, at which all start over
    /// ([`Volume::leaves`]). So is a second jump with no frame submitted since the first, such as in a
    /// covered window, which would move the focus by the first's way twice.
    pub(crate) fn jumped(&mut self, eye: DVec3, ahead: DVec3) {
        let again = self.focus.since > self.focus.last_seen;
        let by = self.focus.jumped(eye);
        let left = self.last.is_some_and(|last| {
            let across =
                IVec3::from_array(PROBES).as_dvec3() * f64::from(last.spacing(CASCADES - 2));
            by.abs().cmpge(across).any()
        });
        if left || again {
            self.cut(eye, ahead);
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
        self.elsewhere = false;
        self.stirred = 0.0;
        self.initial_load_complete = false;
        self.focus = Focus::default();
        self.grown = 0;
        self.places.clear();
    }

    /// Lets go of the probes put by, as where memory has run out.
    pub(crate) fn forget_places(&mut self) {
        self.places.clear();
    }

    /// Whether there are probes that a scene swapped for another would leave.
    pub(crate) fn holds(&self) -> bool {
        self.active.is_some() && self.last.is_some()
    }

    /// Lets go of the probes put by once any mesh has gone, as counted in `meshes_gone`: a scene whose
    /// meshes went can't come back.
    pub(crate) fn meshes_gone(&mut self, meshes_gone: u64) {
        if std::mem::replace(&mut self.meshes_gone, meshes_gone) != meshes_gone {
            self.places.clear();
        }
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
    /// Whether it cuts and yet keeps the probes that the new view stands among.
    cut_among: bool,
    /// Whether a part of the scene as large as [`STIRS_LEAST`] came, went, left rest or came to it.
    stirred: bool,
    octave_stepped: bool,
    next_seed: u32,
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
    seed: u32,
    burst_frames: u32,
    unsettled_entering: u32,
    /// What's left of [`RESET_PAIRS`] while a reset's probes enter and warm, or 0. It ends sooner once a
    /// frame's control says that they're warm. But where the view moves, those that scroll in never let
    /// it.
    warming: u32,
    /// What's left of [`MOST_REFINES`] once a reset's probes are warm, or since a cut that kept them,
    /// while those that the view reads settle. A frame's control ends it as it says that they have.
    refines: u32,
    /// Whether that's since a cut that kept them, whose light shows from the first frame.
    kept: bool,
    /// Whether a reset's probes still enter, so none bounce light. It ends as `warming` does: by a
    /// frame's control, or after [`SWEEP_PAIRS`] in a view that turns too fast for one to say so.
    initial_sweep_pending: bool,
    /// The pairs with a probe that's on, and those of them that the view reads. A pair takes a whole place
    /// in a frame's budget.
    active_pairs: u32,
    seen_pairs: u32,
    /// The first frame whose control counts every pair that entered, and the first that counts what the
    /// view reads since the last reset or cut.
    control_since: u64,
    seen_since: u64,
    active: bool,
    partial: bool,
    /// Whether the load has finished since the frame was prepared, so the next frame resets every
    /// probe.
    reset_due: bool,
}

/// How many frames apart a frame's `steady` pairs have a settled pair that the view reads update, by the
/// scheduler's rates, 1 at least. Of `active` pairs it reads `seen`.
fn frames_apart(active: u32, seen: u32, steady: u32) -> u32 {
    let active = active.min(TOTAL_PAIRS);
    let seen = seen.min(active);
    let shares =
        seen * SEEN_SHARE + (active - seen) * UNSEEN_SHARE + (TOTAL_PAIRS - active) * OFF_SHARE;
    shares.div_ceil(steady.max(1) * SEEN_SHARE).max(1)
}

impl SchedulerState {
    fn new(base_pairs: u32) -> Self {
        Self {
            base_pairs,
            seed: 0,
            burst_frames: 0,
            unsettled_entering: 0,
            warming: 0,
            refines: 0,
            kept: false,
            initial_sweep_pending: false,
            active_pairs: TOTAL_PAIRS,
            seen_pairs: 0,
            control_since: 0,
            seen_since: 0,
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
        let load_just_completed = !images.initial_load_complete && loaded;
        let elsewhere = (seen.elsewhere || images.elsewhere)
            && (is_cut || self.warming > 0 || self.refines > 0);
        let last = images.last.filter(|last| {
            !elsewhere && !load_just_completed && !needs_clear && last.spacing == light.spacing
        });
        let fit = |last: Option<&Volume>| {
            let (point, dist) = match images.focus {
                _ if last.is_none() && (is_cut || elsewhere || load_just_completed) => (None, None),
                Focus {
                    point,
                    guessed: true,
                    ..
                } => (point, None),
                Focus {
                    point, damped_dist, ..
                } => (point, damped_dist),
            };
            let (origin, eye) = (seen.origin, seen.eye);
            Volume::fit(
                light,
                origin,
                eye,
                point,
                dist,
                seen.width,
                last,
                images.grown,
            )
        };
        let volume = fit(last.as_ref());
        let left = is_cut && last.is_some_and(|last| volume.leaves(&last));
        let (last, volume) = match left {
            true => (None, fit(None)),
            false => (last, volume),
        };
        // What a cut to another place lights by may all be new, and still load.
        let starts = (is_cut || elsewhere) && last.is_none();
        let initial_load_complete = images.initial_load_complete && (loaded || !starts);
        let next_initial_load_complete = initial_load_complete || load_just_completed;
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
        let cut_among = is_cut && !resets_all;
        let refining = resetting || self.refines > 0 || cut_among;
        let times = if refining {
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

        let mut probes = volume.data(seen.origin, [0; TARGETS], seen.has_sky);
        // Hide newly scrolled probes from view shading once those a full reset started over are warm.
        // While all start over, they show from age 1, so there's no blackout gap.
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
            looked: 0,
            unseen_history: LIVE_HISTORY,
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
            cut_among,
            stirred: images.stirred >= STIRS_LEAST * light.spacing,
            octave_stepped,
            next_seed,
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
        self.seed = state.next_seed;
        self.burst_frames = state.next_burst_frames;
        self.active = true;
        self.partial = partial_after;
        let was_warming = self.warming > 0;
        self.warming = self.warming.saturating_sub(state.update.pair_budget);
        self.initial_sweep_pending &= self.warming > RESET_PAIRS - SWEEP_PAIRS;
        if state.update.pair_budget > 0 {
            self.refines = self.refines.saturating_sub(1);
        }
        if state.resets_all || state.cascade_mask != 0 {
            self.control_since = state.seen.number;
            if state.resets_all || state.octave_stepped {
                self.unsettled_entering = TOTAL_PAIRS;
            }
            if state.resets_all {
                self.active_pairs = TOTAL_PAIRS;
                self.seen_since = state.seen.number;
            }
            if state.resets_all || state.needs_clear {
                self.initial_sweep_pending = true;
                self.warming = RESET_PAIRS;
                self.refines = 0;
                self.kept = false;
            }
        }
        if state.cut_among {
            // Its schedule goes by what the last view read.
            self.seen_since = state.seen.number + 1;
            self.kept = self.warming == 0 && (self.kept || self.refines == 0);
            self.refines = MOST_REFINES;
        }
        images.last = Some(state.volume);
        images.grown = state.volume.grown;
        images.needs_clear = false;
        images.cut_pending = false;
        images.elsewhere = false;
        images.stirred = 0.0;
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
            if frame >= self.seen_since {
                self.active_pairs = words[CONTROL_ACTIVE_INDEX];
                self.seen_pairs = words[CONTROL_SEEN_INDEX];
                if words[CONTROL_YOUNG_INDEX] <= self.seen_pairs / FEW_SEEN {
                    self.refines = 0;
                }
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
            self.refines = MOST_REFINES;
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
                || self.refines > 0 && !self.kept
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
    /// Marks the probes that the view reads in `states`, by `update`.
    seen: PassId,
    states: ImageId,
    update: ProbesUpdate,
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

    /// The bindless slot of the sky's shares, `FrameData::sky_shares`.
    pub(crate) fn sky_shares(&self, sampled: &dyn Fn(ImageId) -> u32) -> u32 {
        sampled(self.images[3])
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

/// Whether `a` and `b`, neither negative, are apart by more than [`SUN_JUMPS`] of the greater.
fn jumps(a: f32, b: f32) -> bool {
    (a - b).abs() > SUN_JUMPS * a.max(b)
}

impl SkySignature {
    /// Whether it's the sky of `other`, turned and dimmed by no more than [`SUN_JUMPS`].
    fn is_like(&self, other: &Self) -> bool {
        let [turn, luminance] = [
            [self.rotation_bits, other.rotation_bits],
            [self.luminance_bits, other.luminance_bits],
        ]
        .map(|bits| bits.map(f32::from_bits));
        let same = Self {
            rotation_bits: self.rotation_bits,
            luminance_bits: self.luminance_bits,
            ..*other
        };
        *self == same
            && (turn[0] - turn[1]).abs() <= SUN_JUMPS
            && !jumps(luminance[0], luminance[1])
    }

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
    surface_writes: u64,
    scene_changes: u64,
    draws_hash: [u64; 2],
    /// [`fingerprint_lights`] as they last changed, whatever the frame's origin is.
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
    lights_hash: [u64; 2],
    emitter_count: u32,
    origin: DVec3,
    emission_exposure: f32,
    draw_scratch: &mut Vec<u8>,
) -> SceneSignature {
    meshes.traced_draws(inputs.draws, draw_scratch);
    SceneSignature {
        mesh_changes: meshes.mesh_changes(),
        surface_changes: meshes.surface_changes(),
        surface_writes: meshes.surface_writes(),
        scene_changes: meshes.scene_changes(),
        draws_hash: fingerprint_bytes(draw_scratch),
        lights_hash,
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
    /// What was built anew that this round looks for.
    relit_rebuilt: Rebuilt,
    /// And the next one, for what was since this one began. Were it to begin again for each, none would
    /// end while a level streams in, and probes that scroll in wait for its end.
    relit_rebuilt_next: Rebuilt,
    /// Whether something stirred ([`STIRS_LEAST`]) that probes have yet to look for, and the frames that
    /// they owe for what they did ([`STIRS_OWED`]).
    stirs: bool,
    stirs_owed: u32,
    /// Of `relit_rounds`, those by new rays: after the sun jumped, or for what changed as probes warmed
    /// from a reset, by rays that found some of it.
    relit_anew: u32,
    /// How many pairs have looked for it, or for how many frames they warmed.
    relit_done: u32,
    /// For how many frames pairs have looked for it in this round.
    relit_looked: u32,
    /// Whether the round has begun again for a lamp that was switched. It does once, so that it ends where
    /// one is switched in every frame.
    relit_again: bool,
    /// Whether a lamp was switched while the round couldn't begin again, so it does as soon as it can.
    relit_switched: bool,
    /// How many rounds have ended since they began to look.
    ///
    /// Past [`RELIT_ROUNDS`] of them, settled probes take new rays in every other frame that others warm in,
    /// or a light that flickers or blinks for good would hold them to one update's. Else they only trace
    /// their last ones again, as while a lamp fades: where they take new ones, what the probes round them
    /// have just changed by is lost, by a model a quarter of a change in a white room.
    relit_lasts: u32,
    /// [`SceneSignature::sun_bits`] as this round began, or before what began the first.
    relit_sun: [u32; 3],
    /// Rounds for which they still do so at the burst's budget.
    relit_burst: u32,
    /// Whether that's for a lamp or for what stirred, which soon ends. Meshes may load for good.
    relit_brief: bool,
}

/// What probes that look for walls look for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Rebuilt {
    #[default]
    None,
    /// An instance that came, went, left rest or came to it. Those that are on look.
    Stirred,
    /// Meshes that came or went, of which there may be a level's. All of them look.
    Loaded,
}

/// What a frame's probes do about the past, evaluated during recording and committed after submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingStatic {
    tracker: StaticTracker,
    /// Whether probe updates stop: every probe's mean is as long as it gets.
    frozen: bool,
    /// `ProbesUpdate::history` and `ProbesUpdate::unseen_history`.
    history: u32,
    unseen_history: u32,
    /// `ProbesUpdate::relit`.
    relit: u32,
    /// `ProbesUpdate::looked`.
    looked: u32,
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
    /// Whether a lamp came, went or was switched.
    switched: bool,
    /// Whether it cuts to another view and keeps the probes.
    cut: bool,
    /// Whether a part of it came, went, left rest or came to it.
    stirred: bool,
}

/// What the probes' updates take, in pairs.
#[derive(Clone, Copy, Debug)]
struct Pairs {
    /// How many are active, and how many of them the view reads.
    active: u32,
    seen: u32,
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
            (tracker.relit_rebuilt_next, tracker.relit_switched) = (Rebuilt::None, false);
            tracker.relit_lasts = 0;
        }
        let done = match tracker.relit_finds {
            true if tracker.relit_rebuilt == Rebuilt::Loaded => tracker.relit_done >= TOTAL_PAIRS,
            true => tracker.relit_done >= pairs.active,
            // A few go on turning on.
            false => {
                tracker.relit_done >= RELIT_LEAST && pairs.warming <= pairs.burst / 16
                    || tracker.relit_done >= RELIT_MOST
            }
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
            tracker.relit_rebuilt = match tracker.relit_finds {
                true => std::mem::take(&mut tracker.relit_rebuilt_next),
                false => Rebuilt::None,
            };
            (tracker.relit_done, tracker.relit_looked) = (0, 0);
            tracker.relit_again &= !tracker.relit_finds;
        }
        // What changed as every probe starts over is nothing they held.
        let last = last.filter(|_| !scene.reset);
        let late = std::mem::take(&mut tracker.relit_switched);
        let relit = late || last.is_some_and(|last| !last.lit_as(&signature));
        // What a wall that has loaded hides, probes go on holding, as light through it.
        let loaded = scene.partial
            || scene.cut && scene.stirred
            || last.is_some_and(|last| !last.built_as(&signature));
        tracker.stirs = (tracker.stirs || scene.stirred) && !scene.reset;
        tracker.stirs_owed = tracker.stirs_owed.saturating_sub(1);
        let owed = tracker.stirs_owed;
        let built = if loaded {
            tracker.stirs = false;
            Rebuilt::Loaded
        } else if tracker.stirs && owed < 2 * STIRS_OWED {
            let budget = match owed < STIRS_OWED {
                true => pairs.burst,
                false => pairs.steady,
            };
            let round = pairs.active.div_ceil(budget.max(1)) + RELIT_LEAST;
            tracker.stirs = false;
            tracker.stirs_owed += STIRS_SHARE * RELIT_ROUNDS * round;
            Rebuilt::Stirred
        } else {
            Rebuilt::None
        };
        if relit || built != Rebuilt::None {
            let ongoing = tracker.relit_rounds > 0;
            if !ongoing {
                tracker.relit_sun = last.map_or(signature.sun_bits, |last| last.sun_bits);
            }
            // A round that looks for moved walls goes on to its end, and a frame at least follows it that
            // lets those that scrolled in enter.
            let waits = match tracker.relit_finds {
                true => tracker.relit_rebuilt != Rebuilt::None,
                false => tracker.relit_done == 0 && !scene.partial,
            };
            // Those looked at before a lamp was switched would wait for the next round.
            let again = (scene.switched || late) && ongoing && !tracker.relit_again;
            if ongoing && waits {
                tracker.relit_rebuilt_next = tracker.relit_rebuilt_next.max(built);
                tracker.relit_switched = again;
            } else if built != Rebuilt::None || !ongoing || again {
                tracker.relit_again = again;
                tracker.relit_finds = true;
                tracker.relit_rebuilt = std::mem::take(&mut tracker.relit_rebuilt_next).max(built);
                (tracker.relit_done, tracker.relit_looked) = (0, 0);
            }
            tracker.relit_rounds = RELIT_ROUNDS;
            if scene.starting || signature.sun_jumps(tracker.relit_sun) {
                tracker.relit_anew = RELIT_ROUNDS;
                tracker.relit_sun = signature.sun_bits;
            }
            // Lights that change every frame don't raise the probes' cost for good, nor what stirs.
            let bursts = match built {
                Rebuilt::Loaded => true,
                Rebuilt::Stirred => owed < STIRS_OWED,
                Rebuilt::None => !ongoing,
            };
            if bursts {
                tracker.relit_burst = RELIT_ROUNDS;
                tracker.relit_brief = built != Rebuilt::Loaded;
            }
        }
        let pair_budget = match tracker.relit_burst {
            0 => pairs.budget,
            _ => pairs.burst,
        };
        let looked = tracker.relit_looked;
        let relit = match tracker.relit_rounds {
            0 => 0,
            // What comes while meshes load, or while all probes warm after a cut, is looked for once
            // that's over. Till then, those that scroll in enter and warm.
            _ if scene.starting => 0,
            _ if scene.partial => RELIT_WAITS,
            _ if tracker.relit_finds => {
                tracker.relit_done += pair_budget;
                tracker.relit_looked += 1;
                let all = match tracker.relit_rebuilt {
                    Rebuilt::None => 0,
                    _ => RELIT_REBUILT,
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
                match (tracker.relit_anew > 0, new_rays) {
                    (true, _) => RELIT_WARMS,
                    // Those that have just traced their last ones again, so what they hold is of now.
                    (false, true) => RELIT_WARMS | RELIT_RENEWS,
                    (false, false) => RELIT_WARMS | RELIT_FOLLOWS,
                }
            }
        };
        // Those between two updates of a pair that the view reads, and of one that it doesn't. A few pairs
        // that warm raise the budget for themselves only.
        let apart = frames_apart(pairs.active, pairs.seen, pairs.steady);
        let unseen_apart = apart * (SEEN_SHARE / UNSEEN_SHARE);
        // A mean's newest update weighs 2 / (`history` - 3) of it.
        let live = (3 + 2 * LIVE_FRAMES / apart).clamp(LIVE_HISTORY, MOST_HISTORY);
        // Each probe updates once under the shorter history first, to forget what changed. Then its mean
        // grows by the updates it takes: weighed at once as if it held `MOST_HISTORY`, it would keep what it
        // held of a world that moved.
        let still = quiet_frames.saturating_sub(1);
        PendingStatic {
            tracker,
            // By then one that the view reads has had twice as many as its mean holds.
            frozen: quiet_frames > 2 * MOST_HISTORY * apart,
            history: (live + still / apart).min(MOST_HISTORY),
            unseen_history: (LIVE_HISTORY + still / unseen_apart).min(MOST_HISTORY),
            relit,
            looked,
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
    held_lights: HeldLights,
    draw_scratch: Vec<u8>,
    /// The last frame for which [`BounceLightPass::bursts`] holds.
    bursts: u64,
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
    seen: ComputePipeline,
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
            held_lights: HeldLights::default(),
            draw_scratch: Vec::new(),
            bursts: 0,
        }
    }

    pub(crate) fn has_pipelines(&self) -> bool {
        self.pipelines.is_some()
    }

    /// Makes the pipeline that traces the probes' rays.
    pub(crate) fn make_rays(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "bounce light rays", spirv(device), c"probes_main")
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
            seen: probes("bounce light seen", c"seen_main")?,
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

    /// Upper-bounds frame-arena bytes uploaded by [`record_before`](Self::record_before) and
    /// [`record_focus`](Self::record_focus).
    pub(crate) fn upload_bytes(lights: &[GpuLight]) -> u64 {
        let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
        HeldLights::upload_bytes(lights)
            + 9 * aligned(size_of::<ProbesUpdate>())
            + aligned(size_of::<ProbesPush>())
            + aligned(size_of::<ProbesView>())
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
        let resets = state.update.pair_budget > self.state.base_pairs * BURST_MULTIPLIER;
        let looks = self.static_tracker.relit_burst > 0 && self.static_tracker.relit_brief;
        let prev_seed = self.state.seed;
        self.state.updated(
            images,
            &state,
            partial_after,
            streaming_empty_after,
            readbacks,
        );
        if frozen {
            self.state.seed = prev_seed;
        }
        if resets {
            self.bursts = state.seen.number + LAST_FRAMES;
        } else if looks {
            self.bursts = self.bursts.max(state.seen.number + 1);
        }
    }

    /// Marks bounce light inactive when a frame renders without it.
    pub(crate) fn inactive(&mut self) {
        self.state.inactive();
        self.static_tracker.reset();
        self.pending_static = None;
        self.bursts = 0;
    }

    /// Whether the frame before frame `number` updated the many probes that one does after a reset or a
    /// cut ([`RESET_MULTIPLIER`]), soon followed one, or looked for what a lamp or a door changed. Its
    /// time then says little of those after.
    pub(crate) fn bursts(&self, number: u64) -> bool {
        number <= self.bursts
    }

    /// Moves the lamps it holds into the space of a frame whose origin is `by` past the last frame's.
    pub(crate) fn moved(&mut self, by: Vec3) {
        self.held_lights.moved(by);
    }

    /// Whether every probe started over lately, and their light still moves.
    pub(crate) fn starts_over(&self) -> bool {
        self.state.warming > 0 || (self.state.refines > 0 && !self.state.kept)
    }

    /// Puts by the probes of a scene that a cut swaps for another, and takes up those of the other if it was
    /// there before. `stood` and `stands` are what stood in the scene and what does now, as
    /// [`MeshPass::standing`] says, `(eye, ahead)` where in the frame's space the view now sees from and
    /// the way it looks, and `most` how many scenes' probes may be put by.
    ///
    /// So a view of one of a few rooms that take each other's place has its light as it was left.
    pub(crate) fn changes_scene(
        &mut self,
        images: &mut Images,
        meshes: &MeshPass,
        (stood, stands): (&[u64], &[u64]),
        (eye, ahead): (DVec3, DVec3),
        most: usize,
    ) {
        images.elsewhere = true;
        let (left, came) = (apart(stood, stands), apart(stands, stood));
        let back = (images.places.iter().position(|place| place.is(&came)))
            .map(|at| images.places.remove(at));
        // Probes that still warm hold little worth keeping, and those of a scene that still loads all start
        // over once it's there.
        if self.state.warming == 0
            && images.initial_load_complete
            && !images.needs_clear
            && !left.is_empty()
            && let Some(signature) = self.static_tracker.last_signature
            && let (Some(volume), Some(active)) = (images.last.take(), images.active.take())
        {
            images.places.push(Place {
                stood: left,
                images: active,
                volume,
                seed: self.state.seed,
                active_pairs: self.state.active_pairs,
                signature,
                lights: std::mem::take(&mut self.held_lights),
                looked: images.focus.damped_dist,
                behind: self.static_tracker.relit_rounds > 0,
            });
        }
        while images.places.len() > most {
            let oldest = images.places.remove(0);
            images.active.get_or_insert(oldest.images);
        }
        if let Some(place) = back {
            images.active = Some(place.images);
            images.last = Some(place.volume);
            images.grown = place.volume.grown;
            images.elsewhere = false;
            images.stirred = match place.behind || place.stood != came {
                true => f32::INFINITY,
                false => 0.0,
            };
            images.needs_clear = false;
            images.initial_load_complete = true;
            // The view that it left may have looked nearer or farther.
            images.focus.damped_dist = place.looked;
            images.focus.cut(eye, ahead);
            // Frames of the other scene that are still to be read back say nothing of these.
            let since = images.focus.last_seen + 1;
            self.state = SchedulerState {
                seed: place.seed,
                active_pairs: place.active_pairs,
                control_since: since,
                seen_since: since,
                active: true,
                ..SchedulerState::new(self.state.base_pairs)
            };
            self.static_tracker = StaticTracker {
                last_signature: Some(SceneSignature {
                    // Those that came and went since stand elsewhere.
                    mesh_changes: meshes.mesh_changes(),
                    ..place.signature
                }),
                ..StaticTracker::default()
            };
            self.held_lights = place.lights;
        }
    }

    /// Whether `inputs` light probes otherwise than the last frame's by so much that they had better start
    /// over at a cut: another sky, a sun off by [`SUN_JUMPS`], emission by as much, or other lamps.
    /// Smaller changes they follow as they do between cuts.
    ///
    /// So are other models drawn for the frame alone, if they're most of what's traced. The engine draws
    /// only blended ones so, whose order goes with the view.
    pub(crate) fn lit_anew(
        &self,
        meshes: &MeshPass,
        inputs: StaticInputs<'_>,
        emission_exposure: f32,
    ) -> bool {
        let Some(last) = self.static_tracker.last_signature else {
            return true;
        };
        let mut drawn = Vec::new();
        let most_drawn = 2 * meshes.traced_draws(inputs.draws, &mut drawn)
            >= meshes.traced_instance_bound(inputs.draws);
        let sun = inputs.lights.iter().map(GpuLight::sunlight).sum::<Vec3>();
        let sky = SkySignature::new(inputs.sky, inputs.atmosphere);
        (most_drawn && fingerprint_bytes(&drawn) != last.draws_hash)
            || last.sun_jumps(sun.to_array().map(f32::to_bits))
            || !last.sky.is_like(&sky)
            || (last.emission_bits != 0
                && jumps(f32::from_bits(last.emission_bits), emission_exposure))
            || !self.held_lights.hold_most(inputs.lights)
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
        let [irradiance, distances, states, shares] = images;

        let max_pairs = u64::from(state.max_pairs);
        let rays_bytes = max_pairs * 2 * u64::from(RAYS + AIMED_RAYS) * 16;
        let nee_stride = NEE_RAYS * 2 + AIMED_RAYS + LAMPS_ROUND;
        let nee_bytes = max_pairs * 2 * u64::from(nee_stride) * 16;
        let selected_bytes = max_pairs * 16;
        let control_bytes = CONTROL_WORDS as u64 * 4;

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
                .overwrite(shares)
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
            .read_buffer(control)
            .write_buffer(selected)
            .write(irradiance)
            .write(states)
            .add();
        let distances_pass = graph
            .compute(label!("bounce light distances"))
            .read_buffer(rays_buf)
            .read_buffer(selected)
            .read_buffer(control)
            .write(distances)
            .write(shares)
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
    /// `lights_addr` is the frame's shared GPU light-array address, forwarded into `frame_data` for probe
    /// rays unless a lamp wavers ([`HeldLights`]). `emission_exposure` is the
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
        let [irradiance, distances, states, shares] = plan.images;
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
        self.held_lights.step(static_inputs.lights);
        let lights = self.held_lights.taken();
        let lights_addr = match lights == static_inputs.lights {
            true => lights_addr,
            false => frame.upload(bytemuck::cast_slice(lights))?.address(),
        };
        let last = self.static_tracker.last_signature;
        let last = last.filter(|_| !self.held_lights.changed());
        let lights_hash = last.map_or_else(|| fingerprint_lights(lights), |last| last.lights_hash);
        let static_inputs = StaticInputs {
            lights,
            ..static_inputs
        };
        let signature = scene_signature(
            meshes,
            static_inputs,
            lights_hash,
            emitter_count,
            state.seen.origin,
            emission_exposure,
            &mut self.draw_scratch,
        );
        let pairs = Pairs {
            active: self.state.active_pairs,
            seen: self.state.seen_pairs,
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
            switched: self.held_lights.switched(),
            cut: state.cut_among,
            stirred: state.stirred,
        };
        let mut pending = self.static_tracker.evaluate(signature, scene, pairs);
        base_update.history = pending.history;
        base_update.unseen_history = pending.unseen_history;
        base_update.relit = pending.relit;
        base_update.looked = pending.looked;
        if pending.relit & (RELIT_LOOKS | RELIT_WARMS) != 0 {
            base_update.pair_budget = pending.pair_budget;
            base_update.steady_budget = pending.pair_budget;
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
                shares: pass.storage(shares, 0),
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
                    ..ProbesPush::default()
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
                    ..ProbesPush::default()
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
                    frame: shared,
                    ..ProbesPush::default()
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
                    shares: pass.storage(shares, 0),
                    ..ProbesPush::default()
                };
                pass.set_pipeline(&pipelines.probes.distances);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([pair_budget, 1, 1]);
            }
        }

        frame.read_back(plan.read_control)
    }

    /// Declares the view focus histogram passes and readback in `graph` over `depth` (`size`), and the pass
    /// that marks which of `plan`'s probes it reads.
    pub(crate) fn plan_focus(
        graph: &mut Graph,
        plan: &Plan,
        depth: ImageId,
        size: [u32; 2],
    ) -> FocusPlan {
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
        let states = plan.images[2];
        let seen = (graph.compute(label!("bounce light seen")))
            .sample(depth)
            .write(states)
            .add();
        FocusPlan {
            depth,
            size,
            bins,
            focus,
            clear,
            find,
            band,
            read,
            seen,
            states,
            update: plan.state.update,
        }
    }

    /// Records `plan`'s passes for depth rendered by `world_from_clip`'s inverse from `eye`.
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
        frame.read_back(plan.read)?;
        let mut pass = frame.compute(plan.seen);
        let mut update = plan.update;
        update.states_storage = pass.storage(plan.states, 0);
        let view = ProbesView {
            world_from_clip,
            eye: eye.to_array(),
            depth: pass.sampled(plan.depth),
            size: plan.size,
            unused: [0; 2],
        };
        let push = ProbesPush {
            update: pass.upload(bytemuck::bytes_of(&update))?.address(),
            view: pass.upload(bytemuck::bytes_of(&view))?.address(),
            ..ProbesPush::default()
        };
        pass.set_pipeline(&pipelines.seen);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([
            plan.size[0].div_ceil(SEEN_STRIDE * SEEN_GROUP),
            plan.size[1].div_ceil(SEEN_STRIDE * SEEN_GROUP),
            1,
        ]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame's control: how many pairs warm or enter, are on, enter, are read by the view and are young.
    fn control(
        unsettled: u32,
        active: u32,
        entering: u32,
        seen: u32,
        young: u32,
    ) -> [u32; CONTROL_WORDS] {
        [512, unsettled, active, entering, seen, young, 0, 0]
    }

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
                let data = volume.data(origin, [1, 2, 3, 4], true);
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
            let before = reference.data(DVec3::ZERO, [0; TARGETS], false).wraps[0];
            let after = moved.data(DVec3::ZERO, [0; TARGETS], false).wraps[0];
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
            elsewhere: false,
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

        // A cut guesses the focus as far as before and ignores pre-cut frame reads; the first
        // post-cut one snaps again.
        focus.cut(DVec3::ONE, DVec3::X);
        let guess = Some(DVec3::ONE + DVec3::X * expected_dist);
        assert_eq!((focus.point, focus.guessed), (guess, true));
        focus.apply(3, [0.0, 0.0, -5.0, 12.0]);
        assert_eq!(focus.point, guess);
        focus.saw(make_seen(4, DVec3::ZERO, true), false);
        assert_eq!(focus.point, guess);
        focus.apply(4, [0.0, 0.0, -5.0, 12.0]);
        assert_eq!((focus.damped_dist, focus.guessed), (Some(5.0), false));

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
            elsewhere: false,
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
            images.jumped(DVec3::new(to, 0.0, 0.0), DVec3::NEG_Z);
            assert_eq!(images.cut_pending, starts_over, "to {to}");
            let point = Some(DVec3::new(to, 0.0, -8.0));
            assert_eq!(images.focus.point, point, "to {to}");
            images.focus.apply(2, [0.0, 0.0, -90.0, 32.0]);
            assert_eq!(images.focus.point, point, "a read from before {to}");
            images.jumped(DVec3::new(to + 1.0, 0.0, 0.0), DVec3::NEG_Z);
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
            elsewhere: false,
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
        // `active_pairs`, which frame 3b's full reset must restore.
        let state_3a = sched.prepare_frame(&images, light, seen(3, false), 1, false, true);
        assert!(state_3a.resets_all);
        assert_eq!(state_3a.cascade_mask, 0b1111);
        let partial_control = Readbacks {
            focus: None,
            control: Some((3, control(100, 1234, 100, 0, 0))),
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
                control: Some((3, control(0, 100, 0, 0, 0))),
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
            control: Some((frame_num - 2, control(0, 1000, 0, 300, 300))),
        };
        assert!(settle_state.resetting());
        assert_eq!(settle_state.update.steady_budget, MOST_PAIRS);
        sched.updated(&mut images, &settle_state, false, true, settled_readback);

        // Warm probes go on at the reset's budget until those that the view reads have had their updates.
        for young in [300, 100, 0] {
            assert!(sched.settling() && sched.refines > 0);
            frame_num += 1;
            let state = sched.prepare_frame(&images, light, seen(frame_num, false), 1, false, true);
            assert!(!state.resetting());
            let budgets = (state.update.pair_budget, state.update.steady_budget);
            assert_eq!(budgets, (MOST_PAIRS, MOST_PAIRS));
            let readbacks = Readbacks {
                focus: None,
                control: Some((frame_num - 2, control(0, 1000, 0, 300, young))),
            };
            sched.updated(&mut images, &state, false, true, readbacks);
        }
        assert!(!sched.settling());
        let steady_state =
            sched.prepare_frame(&images, light, seen(frame_num + 1, false), 1, false, true);
        assert_eq!(steady_state.update.pair_budget, QUERIED_PAIRS);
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

        // A cut among them keeps them, with all the budget until what the new view reads has settled. What
        // the last view read doesn't say so.
        let cut = seen(frame_num + 1, true);
        let among = sched.prepare_frame(&images, light, cut, 1, false, true);
        assert!(among.cut_among && !among.stirred && !among.resetting());
        assert_eq!((among.cascade_mask, among.update.bouncing), (0, 1));
        // What comes or goes is looked for if it's as large as a door, though a frame is skipped after it.
        for (radius, stirred) in [(0.8, false), (1.1, true), (0.0, true)] {
            images.stirred(radius);
            let part = sched.prepare_frame(&images, light, cut, 1, false, true);
            assert!(part.cut_among && part.stirred == stirred, "{radius}");
        }
        let read = |frame, young| Readbacks {
            focus: None,
            control: Some((frame, control(0, 1000, 0, 300, young))),
        };
        sched.updated(&mut images, &among, false, true, read(frame_num - 1, 0));
        assert_eq!((sched.refines, sched.kept), (MOST_REFINES, true));
        assert!(!images.cut_pending && images.stirred == 0.0);
        let next = sched.prepare_frame(&images, light, seen(frame_num + 2, false), 1, false, true);
        assert_eq!(next.update.pair_budget, MOST_PAIRS);
        sched.updated(&mut images, &next, false, true, read(frame_num + 2, 0));
        assert_eq!(sched.refines, 0);

        // A cut past their reach starts them over, as does one to another world. Nothing's left to refine
        // till they're warm again.
        let far = Seen {
            eye: DVec3::X * 97.0,
            ..seen(frame_num + 3, true)
        };
        let far = sched.prepare_frame(&images, light, far, 1, false, true);
        assert!(far.resets_all);
        sched.refines = 1;
        // Both latched, they survive a skipped frame even if next frame has `cut: false`. The octave
        // survives it too, until the view's focus is read back.
        images.grown = -1;
        images.cut(DVec3::ZERO, DVec3::X);
        images.elsewhere();
        let after_skip =
            sched.prepare_frame(&images, light, seen(frame_num + 3, false), 1, false, true);
        assert!(after_skip.resets_all);
        assert_eq!(after_skip.cascade_mask, 0b1111);
        assert_eq!(after_skip.volume.grown, -1);
        assert_eq!(after_skip.update.pair_budget, MOST_PAIRS);
        // Still latched before `updated`.
        assert!(images.cut_pending && images.elsewhere);
        sched.updated(&mut images, &after_skip, false, true, Readbacks::default());
        assert!(!images.cut_pending && !images.elsewhere);
        assert!(sched.settling());
        assert_eq!(sched.refines, 0);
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
                    elsewhere: false,
                };
                let state = sched.prepare_frame(&images, light, seen, 1, false, true);
                resetting += u32::from(state.resetting());
                raised += u32::from(state.update.steady_budget > WALKED_PAIRS);
                bounceless += u32::from(state.update.bouncing == 0);
                if state.cascade_mask != 0 {
                    scrolls.push(number);
                }
                // Of a room's 4,500 pairs on, those of a plane that scrolled in still warm, and in the
                // frame that brought them they enter. The view reads some, which stay young.
                let read = number.checked_sub(2).map(|frame| {
                    let enters = scrolls.contains(&frame) || frame < 6;
                    (
                        frame,
                        control(288, 4500, if enters { 144 } else { 0 }, 400, 60),
                    )
                });
                let readbacks = Readbacks {
                    focus: None,
                    control: read,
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
            assert!(
                raised <= resetting + MOST_REFINES,
                "{raised} frames of a raised budget"
            );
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
                elsewhere: false,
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
            elsewhere: false,
        };
        let settled = |number| Readbacks {
            focus: None,
            control: Some((number, control(0, 100, 0, 50, 0))),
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

    /// A cut to a scene that still loads starts its probes over twice: at the cut, and once all of the
    /// scene is there. One to a scene that's there starts them over once, and one within a scene never.
    #[test]
    fn a_cut_to_a_scene_that_loads_resets_again_once_its_in() {
        let mut sched = SchedulerState::new(WALKED_PAIRS);
        let mut images = Images::default();
        let light = BounceLight { spacing: 1.0 };
        // Each frame's number, whether it cuts, and whether anything streams.
        let mut resets = |frames: &[(u64, bool, bool)]| {
            let reset = |&(number, cut, streams): &(u64, bool, bool)| {
                if cut && number != 11 {
                    images.elsewhere();
                }
                let seen = Seen {
                    number,
                    origin: DVec3::ZERO,
                    eye: DVec3::ZERO,
                    width: 1.0,
                    cut,
                    has_sky: false,
                    elsewhere: false,
                };
                let state = sched.prepare_frame(&images, light, seen, 1, false, !streams);
                sched.updated(&mut images, &state, false, !streams, Readbacks::default());
                (state.resets_all, sched.settling())
            };
            frames.iter().map(reset).collect::<Vec<_>>()
        };
        let (again, goes_on) = ((true, true), (false, true));
        // At a cut the scene is another one, but for the last.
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
        // Nor does what streams as the view cuts within a scene.
        assert_eq!(
            resets(&[(11, true, true), (12, false, true), (13, false, false)]),
            [goes_on; 3]
        );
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

    /// A sky is like one turned or dimmed a little, and unlike another image or one far brighter.
    #[test]
    fn a_sky_is_like_itself_a_little_later() {
        let sky = |texture: u32, rotation: f32, luminance: f32| SkySignature {
            kind: 1,
            texture,
            shown: 1,
            size: [64, 32],
            rotation_bits: rotation.to_bits(),
            luminance_bits: luminance.to_bits(),
            atmosphere_hash: [0; 2],
        };
        let now = sky(3, 0.0, 100.0);
        assert!(now.is_like(&now) && now.is_like(&sky(3, 0.1, 90.0)));
        for other in [sky(4, 0.0, 100.0), sky(3, 1.0, 100.0), sky(3, 0.0, 30.0)] {
            assert!(!now.is_like(&other) && !other.is_like(&now), "{other:?}");
        }
    }

    /// What two scenes don't share is told apart by what stands there, each as often as it stands.
    #[test]
    fn what_stands_in_one_scene_alone_is_told_apart() {
        assert_eq!(apart(&[1, 2, 2, 2, 5], &[0, 2, 2, 5, 9]), [1, 2]);
        assert_eq!(apart(&[0, 2, 2, 5, 9], &[1, 2, 2, 2, 5]), [0, 9]);
        assert_eq!(apart(&[], &[1]), [0u64; 0]);
        assert_eq!(apart(&[3, 4], &[]), [3, 4]);
    }

    /// Still scenes' probes keep more updates, and stop once their means are as long as they get;
    /// a change of the lights or the meshes makes them look for new light, for a few sweeps.
    #[test]
    fn a_still_scene_remembers_longer_then_freezes_and_wakes_on_change() {
        // Two frames to look at every active pair after a change.
        const PAIRS: Pairs = Pairs {
            active: 50,
            seen: 50,
            warming: 0,
            budget: 10,
            burst: 30,
            steady: 10,
        };
        // Frames between the updates of a pair that the view reads: most take those turned off.
        const APART: u32 = 49;
        assert_eq!(frames_apart(PAIRS.active, PAIRS.seen, PAIRS.steady), APART);
        // In a room of 5,430 active pairs, of which the view reads 386, and where it reads none.
        assert_eq!(
            [386, 0].map(|seen| frames_apart(5430, seen, WALKED_PAIRS)),
            [5, 4]
        );
        const FOLLOW: u32 = RELIT_LOOKS | RELIT_FOLLOWS;
        let sig = |lights: u64, meshes: u64, scene: u64| SceneSignature {
            mesh_changes: meshes,
            surface_changes: 1,
            surface_writes: 1,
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
        let quiet = 2 * MOST_HISTORY * APART;
        for frame in 1..=quiet {
            let still = step(&mut tracker, true, base);
            assert!(!still.frozen, "froze on still frame {frame}");
            let grown = [APART, 8 * APART].map(|apart| LIVE_HISTORY + (frame - 1) / apart);
            assert_eq!(
                [still.history, still.unseen_history],
                grown.map(|updates| updates.min(MOST_HISTORY)),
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
            for looked in looks {
                light += u64::from(round < changes);
                let relit = step(&mut lit, true, sig(light, 1, 1));
                assert_eq!((relit.relit, relit.frozen), (FOLLOW, false));
                assert_eq!((relit.looked, relit.pair_budget), (looked, budget));
            }
            // Settled probes trace their last rays again, and take new ones in every other frame once
            // they've looked for more rounds than one change takes.
            for frame in 0..RELIT_LEAST {
                light += u64::from(round < changes);
                let relit = step(&mut lit, true, sig(light, 1, 1));
                let new_rays = round >= RELIT_ROUNDS && frame % 2 == 1;
                let again = if new_rays {
                    RELIT_RENEWS
                } else {
                    RELIT_FOLLOWS
                };
                assert_eq!(
                    (relit.relit, relit.pair_budget),
                    (RELIT_WARMS | again, budget)
                );
            }
        }
        assert_eq!(step(&mut lit, true, sig(light, 1, 1)).relit, 0);
        // A lamp that's switched meanwhile begins the round's look again, once.
        let mut again = tracker;
        let switches = Scene {
            eligible: true,
            switched: true,
            ..Scene::default()
        };
        let looks = (0..7).map(|frame| {
            let scene = if frame == 0 { still } else { switches };
            let pending = again.evaluate(sig(50 + frame, 1, 1), scene, PAIRS);
            again = pending.tracker;
            (pending.relit & RELIT_LOOKS != 0, pending.looked)
        });
        let looks = looks.collect::<Vec<_>>();
        assert_eq!(looks[..3], [(true, 0), (true, 0), (true, 1)]);
        assert!(looks[3..].iter().all(|&(looks, _)| !looks), "{looks:?}");
        // In the frame that ends the look, it begins again in the next.
        let mut ends = tracker;
        let looks = [0, 1, 2, 2, 2, 2].into_iter().enumerate();
        let looks = looks.map(|(frame, changes)| {
            let scene = if frame == 2 { switches } else { still };
            let pending = ends.evaluate(sig(50 + changes, 1, 1), scene, PAIRS);
            ends = pending.tracker;
            pending.relit & RELIT_LOOKS != 0
        });
        let looks = looks.collect::<Vec<_>>();
        assert_eq!(looks, [true, true, false, true, true, false]);
        // So they do under a lamp that blinks, though it's still for some rounds between.
        let mut blinks = tracker;
        let blinking = (0..600).map(|frame| 42 + frame / 30 % 2);
        let new_rays = blinking
            .filter(|&light| step(&mut blinks, true, sig(light, 1, 1)).relit & RELIT_RENEWS != 0)
            .count();
        assert!(new_rays > 100, "{new_rays} frames of new rays");

        // Probes still warming hold up the next round, but not for good.
        let mut slow = tracker;
        for (frames, rounds) in [(2 + RELIT_MOST, RELIT_ROUNDS), (3, RELIT_ROUNDS - 1)] {
            for _ in 0..frames {
                let warming = Pairs {
                    warming: 2,
                    ..PAIRS
                };
                let pending = slow.evaluate(sig(43, 1, 1), Scene::default(), warming);
                slow = pending.tracker;
            }
            assert_eq!((slow.relit_rounds, slow.relit_finds), (rounds, false));
        }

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

        // A part of the scene that comes or goes with a cut has every probe look what it sees now.
        let swapped = Scene {
            cut: true,
            stirred: true,
            ..Scene::default()
        };
        let pending = tracker.evaluate(sig(42, 1, 2), swapped, PAIRS);
        assert_eq!(pending.relit, FOLLOW | RELIT_REBUILT);

        // One that does between cuts has those that are on look, in a round of its own that goes on to its
        // end. Another meanwhile has them look again. Where something does in every frame for good, they
        // look in a third of the frames at most, and at the base budget.
        let stirs = Scene {
            stirred: true,
            ..still
        };
        let mut door = tracker;
        let looks = (0..60).map(|frame| {
            let scene = if [0, 30].contains(&frame) {
                stirs
            } else {
                still
            };
            let pending = door.evaluate(sig(42, 1, 2 + frame / 30), scene, PAIRS);
            door = pending.tracker;
            assert!(pending.relit == 0 || pending.pair_budget == PAIRS.burst);
            assert!(pending.relit == 0 || door.relit_brief);
            pending.relit
        });
        let looks = looks.collect::<Vec<_>>();
        let rebuilt = (0..looks.len()).filter(|&frame| looks[frame] & RELIT_REBUILT != 0);
        assert_eq!(rebuilt.collect::<Vec<_>>(), [0, 1, 30, 31]);
        // A door opened and closed twice in a hall is looked for at once each time it sets off and rests.
        let hall = Pairs {
            active: 9000,
            budget: WALKED_PAIRS,
            burst: BURST_MULTIPLIER * WALKED_PAIRS,
            steady: WALKED_PAIRS,
            ..PAIRS
        };
        let mut door = tracker;
        for frame in 0..800 {
            let stirred = [0, 75].contains(&(frame % 200));
            let scene = Scene { stirred, ..still };
            let pending = door.evaluate(sig(42, 1, 2 + frame), scene, hall);
            door = pending.tracker;
            assert!(!door.stirs, "a look waits at frame {frame}");
        }
        let mut machine = tracker;
        let (mut looked, mut burst) = (0, 0);
        for frame in 0..4000 {
            let pending = machine.evaluate(sig(42, 1, 2 + frame), stirs, PAIRS);
            machine = pending.tracker;
            if frame >= 1000 {
                looked += u32::from(pending.relit != 0);
                burst += u32::from(pending.pair_budget == PAIRS.burst);
            }
        }
        assert!(
            (800..1100).contains(&looked) && burst == 0,
            "{looked} {burst}"
        );

        // Where meshes load, probes turned off look too: once all of them are traced, and those that a
        // cut reset are warm. The reset itself forgets what came before it.
        let scene = |partial, reset, starting| Scene {
            partial,
            reset,
            starting,
            ..Scene::default()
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
                assert!(!streams.relit_brief);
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
