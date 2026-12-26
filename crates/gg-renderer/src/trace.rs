//! The path tracer: light as it travels, as Cycles renders it, against which view shading is checked.
//!
//! [`ViewMode::PathTraced`] shows it. `shaders/trace.slang` says what it computes. Rays find their
//! hits in [`TracedScene`]. This module plans the paths' passes and keeps what they sum.
//!
//! - The emitters, every triangle of the traced scene's instances that gives off light, live in a
//!   table on [`TracedScene`]. A multi-workgroup chain of compute passes builds or refits a light
//!   tree over them in a graph buffer as they change.
//! - The sky's distribution, by which paths draw ways toward its light, is in a graph buffer that
//!   two passes make as the sky changes: its cells' weights, then their sums.
//! - Each pixel's light is summed, unexposed, over its paths in a graph buffer that frames keep by
//!   name (a block slot of 4,096 paths and a folded total slot, so long runs keep `f32` precision).
//!   A pixel takes the paths per frame nearest [`FRAME_TIME`] on the GPU, one at least ([`Pace`]),
//!   until the requested samples finish, or without a cap when `samples` is `None`.
//! - Tracing starts over as what it reads changes: the viewpoint or view size, the traced scene,
//!   the lights, the sky, exposure, bounces, uploads, or an untraced frame in between.
//! - A frame that omits an instance whose hierarchy or initial dynamic BLAS is still building or
//!   copying shows what it traced, but its paths don't count: the next frame starts over.
//!
//! [`ViewMode::PathTraced`]: crate::ViewMode::PathTraced

use std::ffi::CStr;
use std::mem::offset_of;
use std::sync::Arc;
use std::time::Duration;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, libm};
use gg_core::{Result, label};
use gg_gpu::{BufferId, ComputePass, ComputePipeline, Device, Frame, Graph, ImageId, PassId};

use crate::fog::Fog;
use crate::light::GpuLight;
use crate::mesh::{FrameData, MeshPass};
use crate::traced::{Gathered, SceneData, TracedPlan, TracedScene, plan_traced};

pub(crate) static QUERIED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trace.spv"));
pub(crate) static WALKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trace_walked.spv"));
#[cfg(target_os = "macos")]
static METAL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trace_metal.spv"));
/// The same three, of paths in fog alone.
pub(crate) static QUERIED_IN_AIR: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trace_in_air.spv"));
pub(crate) static WALKED_IN_AIR: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/trace_in_air_walked.spv"));
#[cfg(target_os = "macos")]
static METAL_IN_AIR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trace_in_air_metal.spv"));

/// The rays' shaders as `device` traces: through ray queries, by a Mac's hardware or by walks. The
/// last two have the same entry points.
pub(crate) fn spirv(device: &Device) -> &'static [u8] {
    #[cfg(target_os = "macos")]
    if device.metal_rays() {
        return METAL;
    }
    if device.ray_query() { QUERIED } else { WALKED }
}

/// Those of paths in fog, likewise.
fn spirv_in_air(device: &Device) -> &'static [u8] {
    #[cfg(target_os = "macos")]
    if device.metal_rays() {
        return METAL_IN_AIR;
    }
    if device.ray_query() {
        QUERIED_IN_AIR
    } else {
        WALKED_IN_AIR
    }
}

/// The bounces a view of [`ViewMode::PathTraced`](crate::ViewMode::PathTraced) takes unless told
/// otherwise: what's left past them is the light of 17 bounces and more.
pub const TRACED_BOUNCES: u32 = 16;

/// A workgroup's side, in pixels: `GROUP` in `shaders/trace.slang`.
const GROUP: u32 = 8;

/// The most cells across the sky's distribution's grid, and down: `SKY_WIDTH` in
/// `shaders/trace.slang`, and half of it.
const SKY_GRID: [u32; 2] = [1024, 512];

/// The bytes the sky's distribution takes at most.
///
/// Holds a word each for grid width and height, then prefix sums (one more than cells), as
/// `sky_main` in `shaders/trace.slang` writes them.
const SKY_BYTES: u64 = (3 + SKY_GRID[0] as u64 * SKY_GRID[1] as u64) * 4;

/// A workgroup's side in `sky_weights_main` (`shaders/trace.slang`), in cells.
const SKY_GROUP: u32 = 8;

/// The most paths a pixel takes in a frame until a frame since tracing started over is timed.
///
/// So a view that keeps moving keeps its frame rate, and a view that just changed can't cost a
/// frame the many paths the view before it fit.
const FIRST: u32 = 4;

/// The GPU time a frame's paths are fitted to: a frame of 30 a second.
///
/// A longer time takes little more off an image's. Once the GPU is busy the whole frame, more
/// paths a frame only spread the frame's other passes over more of them.
const FRAME_TIME: Duration = Duration::from_millis(33);

/// The most paths a pixel takes in a frame. A GPU's time that reads too short frame after frame would
/// else ask for ever more, until a frame hangs the GPU.
const MOST_PATHS: u32 = 4096;

/// The most times the paths of the frame two before it that a frame takes.
///
/// So a GPU time read too short costs one frame of about this many times [`FRAME_TIME`].
const GROWTH: u32 = 4;

/// Paths remaining for each pixel before reaching `samples`, or `u32::MAX` when unbounded (`None`).
fn remaining_samples(samples: Option<u32>, taken: u32) -> u32 {
    samples.map_or(u32::MAX, |n| n.max(1)).saturating_sub(taken)
}

/// How many paths a pixel takes a frame: those that come nearest [`FRAME_TIME`] on the GPU.
///
/// A frame is fitted by the frame two before it, the last whose GPU time is known: it takes that
/// frame's paths times `FRAME_TIME` over its time, one at least.
///
/// - A scene whose paths are cheap isn't held to the frame rate. On an M5 Max, the welcome scene's
///   1,024 paths at 1280×720 took 5.5 s at 4 a frame, a frame each 21 ms. Fitted, they take 2.0 s.
/// - A scene whose paths are dear keeps its frames coming. Bistro's at 1280×720 came each 423 ms
///   at 4 paths a frame. At 1, they come each 110 ms, and the image takes a twentieth longer.
/// - The image doesn't depend on it. A pixel's paths are seeded by their numbers and summed in
///   order, however frames share them.
struct Pace {
    /// The paths a pixel took in each of the two frames before, the earlier first: 0 in a frame
    /// that traced none, or whose time isn't the one the next frame reads.
    took: [u32; 2],
    /// How many frames have traced since tracing started over, counted up to 255.
    since: u8,
    /// The paths a frame takes until one since tracing started over is timed: what the last
    /// frame timed fit, [`FIRST`] at most.
    first: u32,
}

impl Pace {
    fn new() -> Self {
        Self {
            took: [0; 2],
            since: 0,
            first: FIRST,
        }
    }

    /// Forgets the frames before: the frame before this one didn't trace, so the GPU time this
    /// one reads isn't theirs.
    fn forget(&mut self) {
        self.took = [0; 2];
    }

    /// Tracing starts over with the next frame.
    fn start_over(&mut self) {
        self.since = 0;
    }

    /// How many paths a pixel takes in the next frame, of the `left` it has yet to take.
    ///
    /// `time` is the GPU time of the frame two before, if known.
    fn next(&mut self, time: Option<Duration>, left: u32) -> u32 {
        let [took, _] = self.took;
        let fit = time.filter(|_| took > 0).map(|time| {
            // A time of zero fits paths without end, which the cast holds to a `u32`'s most.
            let fit = f64::from(took) * FRAME_TIME.as_secs_f64() / time.as_secs_f64();
            (fit.round() as u32).max(1)
        });
        if let Some(fit) = fit {
            self.first = fit.min(FIRST);
        }
        let paths = match fit {
            // Only a frame since tracing started over says how far past `FIRST` to go.
            Some(fit) if self.since >= 2 => fit.min(took.saturating_mul(GROWTH)),
            _ => self.first,
        };
        let paths = paths.min(left).min(MOST_PATHS);
        self.took = [self.took[1], paths];
        self.since = self.since.saturating_add(1);
        paths
    }
}

/// `Trace` in `shaders/trace.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct TraceData {
    world_from_clip: [f32; 16],
    scene: [u32; 2],
    instances: [u32; 2],
    size: [u32; 2],
    taken: u32,
    samples: u32,
    target: u32,
    bounces: u32,
    instance_count: u32,
    parts: [u32; 2],
    center: [f32; 3],
    rows: [[f32; 3]; 3],
    glass_as_cycles: u32,
    sky_turn: [f32; 2],
    cycles_layers: [u32; 2],
    metal: [u32; 2],
    lights_as_cycles: u32,
    /// To a multiple of `world_from_clip`'s alignment.
    unused: [u32; 3],
}

impl TraceData {
    /// Where rays find their hits, `found`, and nothing of a view, as bounce light's rays read it.
    pub(crate) fn scene(found: SceneData) -> Self {
        Self {
            world_from_clip: [0.0; 16],
            scene: found.scene,
            instances: found.instances,
            size: [0; 2],
            taken: 0,
            samples: 0,
            target: 0,
            bounces: 0,
            instance_count: found.instance_count,
            parts: found.parts,
            center: found.center,
            rows: found.rows,
            glass_as_cycles: 0,
            sky_turn: [1.0, 0.0],
            cycles_layers: [0; 2],
            metal: found.metal,
            lights_as_cycles: 0,
            unused: [0; 3],
        }
    }
}

const _: () = {
    assert!(size_of::<TraceData>() == 208);
    assert!(offset_of!(TraceData, world_from_clip) == 0);
    assert!(offset_of!(TraceData, scene) == 64);
    assert!(offset_of!(TraceData, instances) == 72);
    assert!(offset_of!(TraceData, size) == 80);
    assert!(offset_of!(TraceData, taken) == 88);
    assert!(offset_of!(TraceData, parts) == 108);
    assert!(offset_of!(TraceData, center) == 116);
    assert!(offset_of!(TraceData, rows) == 128);
    assert!(offset_of!(TraceData, glass_as_cycles) == 164);
    assert!(offset_of!(TraceData, sky_turn) == 168);
    assert!(offset_of!(TraceData, cycles_layers) == 176);
    assert!(offset_of!(TraceData, metal) == 184);
    assert!(offset_of!(TraceData, lights_as_cycles) == 192);
};

/// `TracePush` in `shaders/trace.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct TracePush {
    pub(crate) trace: u64,
    pub(crate) frame: u64,
    pub(crate) traced: u64,
    pub(crate) sums: u64,
    pub(crate) emitters: u64,
    pub(crate) tree: u64,
    pub(crate) sky: u64,
    pub(crate) coat: u64,
    pub(crate) emitter_count: u32,
    pub(crate) pass_param: u32,
    pub(crate) probes: u64,
}

const _: () = {
    assert!(size_of::<TracePush>() <= 128);
    assert!(size_of::<TracePush>() == 80);
    assert!(offset_of!(TracePush, trace) == 0);
    assert!(offset_of!(TracePush, frame) == 8);
    assert!(offset_of!(TracePush, traced) == 16);
    assert!(offset_of!(TracePush, sums) == 24);
    assert!(offset_of!(TracePush, emitters) == 32);
    assert!(offset_of!(TracePush, tree) == 40);
    assert!(offset_of!(TracePush, sky) == 48);
    assert!(offset_of!(TracePush, coat) == 56);
    assert!(offset_of!(TracePush, emitter_count) == 64);
    assert!(offset_of!(TracePush, pass_param) == 68);
    assert!(offset_of!(TracePush, probes) == 72);
};

/// What a frame that traces reads besides its instances.
///
/// The tracer starts over or goes on by it.
pub(crate) struct Seen<'a> {
    pub(crate) number: u64,
    pub(crate) size: [u32; 2],
    /// Unjittered.
    pub(crate) clip_from_world: Mat4,
    /// The lights, as shaders read them.
    pub(crate) lights: &'a [GpuLight],
    /// The luminance a sky texel of 1 stands for, if there's a sky, and whether its light was
    /// prefiltered anew in this frame.
    pub(crate) sky: Option<f32>,
    pub(crate) prefiltered: bool,
    /// How far an image sky is turned, as [`SkyImage::rotation`](crate::SkyImage::rotation) says:
    /// 0 for the atmosphere.
    pub(crate) turn: f32,
    pub(crate) exposure: f32,
    /// The exposure an emission of 1 shows as 1 at.
    pub(crate) emission_exposure: f32,
    /// As [`MeshPass::surfaces_uploaded`] says.
    pub(crate) uploaded: bool,
    /// The paths a pixel takes in all: `Some(n)` stops at `n.max(1)`; `None` accumulates without a
    /// cap (up to `u32::MAX`).
    pub(crate) samples: Option<u32>,
    /// The most a path bounces ([`ViewMode::PathTraced`](crate::ViewMode::PathTraced)).
    pub(crate) bounces: u32,
    /// [`Renderer::trace_glass_as_cycles`](crate::Renderer::trace_glass_as_cycles).
    pub(crate) glass_as_cycles: bool,
    /// Where [`CyclesLayers`](crate::ggx_layers::CyclesLayers)' table is, or 0 to layer coats as the
    /// engine does.
    pub(crate) cycles_layers: u64,
    /// Whether any material has a clearcoat.
    pub(crate) coated: bool,
    /// Whether any material has a sheen or lets diffuse light through.
    pub(crate) cloth: bool,
    /// [`Renderer::trace_lights_as_cycles`](crate::Renderer::trace_lights_as_cycles).
    pub(crate) lights_as_cycles: bool,
    /// The fog, if it shows.
    pub(crate) fog: Option<Fog>,
    /// The GPU time of the frame two before, if known ([`Frame::gpu_time`]).
    pub(crate) gpu_time: Option<Duration>,
}

/// The tracer's passes in a frame's graph.
///
/// - The traced scene's passes: optional opacity bake, unified acceleration-structure build, and
///   the emitter light-tree passes ([`TracedPlan`]).
/// - The sky's two passes, which make its distribution, `sky`: cell weights, then their sums.
/// - The paths' pass, with view size, light accumulation buffer, and output colors.
/// - Where asked, the read of those colors back ([`Renderer::light_read`]).
///
/// [`Renderer::light_read`]: crate::Renderer::light_read
pub(crate) struct Plan {
    traced: TracedPlan,
    weighing: PassId,
    summing: PassId,
    sky: BufferId,
    pass: PassId,
    size: [u32; 2],
    sums: BufferId,
    shown: ImageId,
    read: Option<PassId>,
}

impl Plan {
    pub(crate) fn shown(&self) -> ImageId {
        self.shown
    }
}

/// The paths' entries in `shaders/trace.slang`, by ray queries and by walks, and their pipelines'
/// names: for a frame without clearcoats or lights of a size, with clearcoats, or coats layered as
/// Cycles does, then each again with lights of a size. The next is for a frame with a sheen or
/// something translucent, whatever else it has, and the last, the same entries compiled apart, for one
/// with fog.
const KERNELS: [(&str, &CStr, &CStr); 6] = [
    ("path trace", c"trace_main", c"walk_main"),
    (
        "path trace of coats",
        c"trace_coated_main",
        c"walk_coated_main",
    ),
    (
        "path trace of sized lights",
        c"trace_sized_main",
        c"walk_sized_main",
    ),
    (
        "path trace of coats and sized lights",
        c"trace_coated_sized_main",
        c"walk_coated_sized_main",
    ),
    (
        "path trace of cloth",
        c"trace_cloth_main",
        c"walk_cloth_main",
    ),
    ("path trace in fog", c"trace_cloth_main", c"walk_cloth_main"),
];

/// The one of [`KERNELS`] for a frame with fog.
const IN_AIR: usize = KERNELS.len() - 1;

/// Makes the pipeline of `KERNELS[kernel]`.
fn kernel(device: &Arc<Device>, uses_queries: bool, kernel: usize) -> Result<ComputePipeline> {
    let (name, queried, walked) = KERNELS[kernel];
    let entry = if uses_queries { queried } else { walked };
    let spirv = if kernel == IN_AIR {
        spirv_in_air(device)
    } else {
        spirv(device)
    };
    ComputePipeline::new(device, name, spirv, entry)
}

/// Accumulating path-tracing pass sharing geometry and tables from [`TracedScene`].
pub(crate) struct TracePass {
    device: Arc<Device>,
    uses_queries: bool,
    /// The paths' pipelines by [`KERNELS`], each past the first made as a frame first needs it.
    kernels: [Option<ComputePipeline>; KERNELS.len()],
    /// Which of them the frame being recorded traces by.
    kernel: usize,
    weighing: ComputePipeline,
    summing: ComputePipeline,
    /// What the last frame that traced read besides its instances.
    number: u64,
    size: [u32; 2],
    clip_from_world: Mat4,
    lights: Vec<u8>,
    sky: Option<f32>,
    turn: f32,
    exposure: f32,
    emission_exposure: f32,
    bounces: u32,
    glass_as_cycles: bool,
    cycles_layers: u64,
    lights_as_cycles: bool,
    fog: Option<Fog>,
    /// The paths each pixel took before the frame being recorded, and those it takes.
    taken: u32,
    taking: u32,
    /// Whether the frame being recorded leaves out an instance until its hierarchy is built or
    /// copied, so its paths don't count.
    waiting: bool,
    /// Whether the frame being recorded makes the sky's distribution.
    weighing_sky: bool,
    pace: Pace,
}

impl TracePass {
    /// Creates path-tracing pipelines for ray queries (`uses_queries`) or walked hierarchies.
    pub(crate) fn new(device: &Arc<Device>, uses_queries: bool) -> Result<Self> {
        let spirv = spirv(device);
        Ok(Self {
            device: Arc::clone(device),
            uses_queries,
            kernels: [
                Some(kernel(device, uses_queries, 0)?),
                None,
                None,
                None,
                None,
                None,
            ],
            kernel: 0,
            weighing: ComputePipeline::new(
                device,
                "path traced sky weights",
                spirv,
                c"sky_weights_main",
            )?,
            summing: ComputePipeline::new(device, "path traced sky", spirv, c"sky_main")?,
            number: 0,
            size: [0; 2],
            clip_from_world: Mat4::ZERO,
            lights: Vec::new(),
            sky: None,
            turn: 0.0,
            exposure: 0.0,
            emission_exposure: 0.0,
            bounces: 0,
            glass_as_cycles: false,
            cycles_layers: 0,
            lights_as_cycles: false,
            fog: None,
            taken: 0,
            taking: 0,
            waiting: false,
            weighing_sky: false,
            pace: Pace::new(),
        })
    }

    /// How many paths each pixel has taken, as of the last frame recorded.
    pub(crate) fn taken(&self) -> u32 {
        self.taken
    }

    /// Declares in `graph` the passes tracing a view of `size` pixels.
    ///
    /// Adds the traced-scene passes via [`plan_traced`], the sky distribution passes, the trace
    /// pass, and an optional readback pass. When `skin` is present, passes that read skinned
    /// vertices declare buffer reads on it.
    #[expect(
        clippy::too_many_arguments,
        reason = "each graph planning input is passed separately"
    )]
    pub(crate) fn plan(
        graph: &mut Graph,
        size: [u32; 2],
        sky: impl Iterator<Item = ImageId> + Clone,
        skin: Option<BufferId>,
        room: u32,
        baking: u64,
        uses_queries: bool,
        read: bool,
    ) -> Plan {
        let traced = plan_traced(graph, skin, room, baking, uses_queries, true);
        let shown = graph.hdr("path traced", size);
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        // Two `float4`s a pixel: the current `SUM_BLOCK` block sum and the folded total sum.
        let sums = graph.buffer("path traced light", pixels * 32);
        let weights = graph.buffer("path traced sky", SKY_BYTES);
        // Added every frame that traces, so the frames keep the sky's distribution: it is rebuilt
        // only as what it reads changes.
        let weighing = (sky.clone()).fold(
            graph.compute(label!("path traced sky weights")),
            ComputePass::sample,
        );
        let weighing = weighing.write_buffer(weights).add();
        let summing = (sky.clone()).fold(
            graph.compute(label!("path traced sky")),
            ComputePass::sample,
        );
        let summing = summing.write_buffer(weights).add();
        let mut pass = sky.fold(graph.compute(label!("path trace")), ComputePass::sample);
        if let Some(skin) = skin {
            pass = pass.read_buffer(skin);
        }
        let pass = pass
            .read_buffer(traced.emitter_tree().expect("path tracing plans emitters"))
            .read_buffer(weights)
            .write_buffer(sums)
            .overwrite(shown)
            .add();
        let read = read.then(|| graph.read_image(label!("read path traced"), shown));
        Plan {
            traced,
            weighing,
            summing,
            sky: weights,
            pass,
            size,
            sums,
            shown,
            read,
        }
    }

    /// Updates path accumulation and emitter-tree state from `gathered`, `traced`, and `seen`.
    ///
    /// Whatever `frame` made anew of `plan`'s buffers starts over, because it holds zeros. The first
    /// frame that traces a clearcoat, a light of a size, both, a sheen or fog makes its pipeline.
    ///
    /// # Errors
    ///
    /// - If the device can't make that pipeline.
    pub(crate) fn prepare(
        &mut self,
        frame: &Frame<'_>,
        plan: &Plan,
        gathered: Gathered,
        traced: &mut TracedScene,
        seen: &Seen<'_>,
    ) -> Result<()> {
        let coated = seen.coated || seen.cycles_layers != 0;
        let sized = seen.lights.iter().any(GpuLight::sized);
        self.kernel = if seen.fog.is_some() {
            IN_AIR
        } else if seen.cloth {
            IN_AIR - 1
        } else {
            usize::from(coated) + 2 * usize::from(sized)
        };
        let made = &mut self.kernels[self.kernel];
        if made.is_none() {
            *made = Some(kernel(&self.device, self.uses_queries, self.kernel)?);
        }
        let new_tree = plan.traced.has_new_tree(frame);
        let picked_changed =
            traced.prepare_emitters(seen.number, gathered, seen.uploaded, new_tree);
        let followed = seen.number == self.number + 1;
        if !followed {
            self.pace.forget();
        }
        // The sky's distribution reads its light, which a frame prefiltering anew changes, laid
        // over an image sky unturned. The frames keep it only while each frame traces.
        self.weighing_sky =
            !followed || seen.prefiltered || seen.sky != self.sky || frame.is_new(plan.sky);
        // A partial frame starts over too: one that went on would sum paths the next frame takes
        // again by the same seeds.
        let scene_changed = gathered.geometry_changed || gathered.table_changed;
        let restart = scene_changed
            || gathered.emitters_changed
            || gathered.partial
            || !followed
            || frame.is_new(plan.sums)
            || seen.size != self.size
            || seen.clip_from_world != self.clip_from_world
            || bytemuck::cast_slice::<_, u8>(seen.lights) != &self.lights[..]
            || seen.sky != self.sky
            || seen.turn != self.turn
            || seen.prefiltered
            || seen.exposure != self.exposure
            || seen.emission_exposure != self.emission_exposure
            || seen.bounces != self.bounces
            || seen.glass_as_cycles != self.glass_as_cycles
            || seen.cycles_layers != self.cycles_layers
            || seen.lights_as_cycles != self.lights_as_cycles
            || seen.fog != self.fog
            || seen.uploaded
            || picked_changed;
        if restart {
            self.taken = 0;
            self.pace.start_over();
            self.size = seen.size;
            self.clip_from_world = seen.clip_from_world;
            self.lights.clear();
            self.lights
                .extend_from_slice(bytemuck::cast_slice(seen.lights));
            self.sky = seen.sky;
            self.turn = seen.turn;
            self.exposure = seen.exposure;
            self.emission_exposure = seen.emission_exposure;
            self.bounces = seen.bounces;
            self.glass_as_cycles = seen.glass_as_cycles;
            self.cycles_layers = seen.cycles_layers;
            self.lights_as_cycles = seen.lights_as_cycles;
            self.fog = seen.fog;
        }
        self.number = seen.number;
        self.waiting = traced.is_partial();
        let left = remaining_samples(seen.samples, self.taken);
        self.taking = self.pace.next(seen.gpu_time, left);
        Ok(())
    }

    /// Records `plan`'s passes through `traced`, returning the readback frame number or 0.
    ///
    /// The opacity bake and the emitter tree passes read only the materials of the frame's data
    /// that `partial` uploaded, the bake `meshes` too. The sky's and the paths' read the frame's
    /// data that `frame_data` gives from the indices of the images each samples.
    #[expect(
        clippy::too_many_arguments,
        reason = "each recording input is borrowed separately from the frame"
    )]
    pub(crate) fn record(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        traced: &mut TracedScene,
        meshes: &MeshPass,
        skin_buffer: Option<BufferId>,
        partial: u64,
        frame_data: impl Fn(&dyn Fn(ImageId) -> u32) -> FrameData,
    ) -> Result<u64> {
        traced.record(
            frame,
            &plan.traced,
            meshes,
            skin_buffer,
            meshes.coat_address(),
            partial,
        )?;
        let mut push = TracePush {
            trace: 0,
            frame: 0,
            traced: traced.traced_address(),
            sums: 0,
            emitters: traced.emitters_address(),
            tree: 0,
            sky: 0,
            coat: meshes.coat_address(),
            emitter_count: traced.picked_emitters(),
            pass_param: 0,
            probes: 0,
        };
        // The weights of the grid's cells, a thread a cell of the largest grid, then their sums.
        let sky_passes = [
            (
                plan.weighing,
                &self.weighing,
                SKY_GRID.map(|side| side / SKY_GROUP),
            ),
            (plan.summing, &self.summing, [1, 1]),
        ];
        for (planned, pipeline, [across, down]) in sky_passes {
            let mut pass = frame.compute(planned);
            if self.weighing_sky {
                let shared = frame_data(&|image| pass.sampled(image));
                push.frame = pass.upload(bytemuck::bytes_of(&shared))?.address();
                push.sky = pass.address(plan.sky);
                pass.set_pipeline(pipeline);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([across, down, 1]);
            }
        }
        let mut pass = frame.compute(plan.pass);
        let shared = frame_data(&|image| pass.sampled(image));
        let found = traced.data(&pass);
        // If TLAS creation or rebuild deferred on OOM (`tree_address() == 0`), trace zero paths so
        // `trace_main` never queries a null or stale TLAS while still writing valid pixels into
        // transient `plan.shown` for tonemap and readback.
        let missing_tlas = traced.uses_queries() && traced.tree_address() == 0;
        if missing_tlas {
            self.taken = 0;
        }
        let samples = if missing_tlas { 0 } else { self.taking };
        let trace = TraceData {
            world_from_clip: self.clip_from_world.inverse().to_cols_array(),
            scene: found.scene,
            instances: found.instances,
            size: plan.size,
            taken: self.taken,
            samples,
            target: pass.storage(plan.shown, 0),
            bounces: self.bounces,
            instance_count: found.instance_count,
            parts: found.parts,
            center: found.center,
            rows: found.rows,
            glass_as_cycles: u32::from(self.glass_as_cycles),
            sky_turn: [libm::cosf(self.turn), libm::sinf(self.turn)],
            cycles_layers: bytemuck::cast(self.cycles_layers),
            metal: found.metal,
            lights_as_cycles: u32::from(self.lights_as_cycles),
            unused: [0; 3],
        };
        push.trace = pass.upload(bytemuck::bytes_of(&trace))?.address();
        push.frame = pass.upload(bytemuck::bytes_of(&shared))?.address();
        push.sums = pass.address(plan.sums);
        push.tree = pass.address(
            plan.traced
                .emitter_tree()
                .expect("path tracing plans emitters"),
        );
        push.sky = pass.address(plan.sky);
        let kernel = self.kernels[self.kernel].as_ref();
        pass.set_pipeline(kernel.expect("prepared"));
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
        drop(pass);
        self.waiting |= traced.is_partial() || missing_tlas;
        if !self.waiting {
            self.taken += samples;
        }
        let Some(read) = plan.read else {
            return Ok(0);
        };
        frame.read_image(read)?;
        Ok(frame.number())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pace, and the GPU times of the two frames before its next.
    struct Paced {
        pace: Pace,
        times: [Option<Duration>; 2],
    }

    impl Paced {
        fn new() -> Self {
            Self {
                pace: Pace::new(),
                times: [None; 2],
            }
        }

        /// The paths a pixel takes in each of the next `frames` frames. A frame's GPU time is
        /// `fixed` microseconds and `each` more a path.
        fn run(&mut self, frames: usize, fixed: u64, each: u64) -> Vec<u32> {
            let frame = |_| {
                let paths = self.pace.next(self.times[0], u32::MAX);
                let time = Duration::from_micros(fixed + each * u64::from(paths));
                self.times = [self.times[1], Some(time)];
                paths
            };
            (0..frames).map(frame).collect()
        }
    }

    #[test]
    fn cheap_paths_grow_to_fill_a_frames_time() {
        // 1 ms a frame and 0.1 ms a path: 320 paths fill the 33 ms.
        let mut paced = Paced::new();
        let paths = paced.run(16, 1_000, 100);
        assert_eq!(paths[..8], [4, 4, 16, 16, 64, 64, 256, 256]);
        assert!((318..=322).contains(&paths[15]), "{paths:?}");
        // Tracing that starts over takes few again, then grows from those.
        paced.pace.start_over();
        let paths = paced.run(4, 1_000, 100);
        assert_eq!(paths, [FIRST, FIRST, FIRST * GROWTH, FIRST * GROWTH]);
    }

    #[test]
    fn dear_paths_come_one_a_frame() {
        // 5 ms a frame and 72 ms a path: one path is over the 33 ms.
        let mut paced = Paced::new();
        assert_eq!(paced.run(6, 5_000, 72_000), [4, 4, 1, 1, 1, 1]);
        // Starting over takes what last fit, not `FIRST`.
        paced.pace.start_over();
        assert_eq!(paced.run(3, 5_000, 72_000), [1, 1, 1]);
        // Paths that got cheap grow again.
        assert_eq!(paced.run(5, 1_000, 100), [1, 1, 4, 4, 16]);
    }

    #[test]
    fn a_pace_takes_no_more_than_is_left_and_few_without_a_time() {
        let mut pace = Pace::new();
        assert_eq!(pace.next(None, 3), 3);
        assert_eq!(pace.next(None, 0), 0);
        // No GPU time, as on a GPU that writes no timestamps, leaves the first paths.
        assert_eq!([(); 4].map(|()| pace.next(None, 100)), [FIRST; 4]);
        // A time of zero grows them by `GROWTH`, no more.
        assert_eq!(pace.next(Some(Duration::ZERO), 100), FIRST * GROWTH);
        // Frames forgotten fit nothing: their times aren't the ones read.
        pace.forget();
        assert_eq!(pace.next(Some(Duration::ZERO), 100), FIRST);
    }

    #[test]
    fn remaining_samples_respects_bounds_and_never_overflows() {
        assert_eq!(remaining_samples(Some(0), 0), 1);
        assert_eq!(remaining_samples(Some(0), 1), 0);
        assert_eq!(remaining_samples(Some(16), 0), 16);
        assert_eq!(remaining_samples(Some(16), 10), 6);
        assert_eq!(remaining_samples(Some(16), 16), 0);
        assert_eq!(remaining_samples(Some(16), 20), 0);
        assert_eq!(remaining_samples(None, 0), u32::MAX);
        assert_eq!(remaining_samples(None, 1_024), u32::MAX - 1_024);
        assert_eq!(remaining_samples(None, u32::MAX - 2), 2);
        assert_eq!(remaining_samples(None, u32::MAX), 0);
        let mut pace = Pace::new();
        let taking = pace.next(None, remaining_samples(None, u32::MAX - 2));
        assert_eq!(taking, 2);
        assert_eq!((u32::MAX - 2).checked_add(taking), Some(u32::MAX));
    }
}
