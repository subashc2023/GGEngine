//! The path tracer: light as it travels, as Cycles renders it, which the view's shading is checked
//! against.
//!
//! [`ViewMode::PathTraced`] shows it. `shaders/trace.slang` says what it computes. This module
//! keeps what it traces and plans its passes.
//!
//! Rays find what they hit one of two ways ([`Tracing`]), by the device:
//!
//! | | Ray queries | Without them |
//! |---|---|---|
//! | A model mesh's level 0 | A BLAS, reading its packed vertices in place | A hierarchy of boxes gg-bvh builds over its triangles, from its [`Source`], with the triangles' corners in its leaves' order |
//! | The instances | A TLAS | [`Instance`]s, and gg-bvh's [`Scene`](gg_bvh::Scene): a hierarchy over the instances' parts |
//!
//! Either way:
//!
//! - The first frame that traces a mesh builds its BLAS or hierarchy: the raster's own triangles
//!   up close. It is kept until the mesh goes or its buffers change.
//! - The instances are the model instances, the scene's and the frame's draws', each exact copy of
//!   one left out. Beside them sits a table of what hits on each read. Both are written, and the
//!   TLAS or the scene's hierarchy built, as they change.
//! - Rays test what they find of an instance whose material masks or lets light through
//!   (`TracedInstance::tested`), and take the rest as found. Through ray queries, a mesh's BLAS
//!   meets each triangle once while an instance of it is tested, as shadow rays passing glass and
//!   blends need.
//! - Through ray queries on a device with micromaps, a mesh traced under a masked material also
//!   has a BLAS over opacity micromaps, by which rays skip the alpha test where its answer is
//!   certain, as [`Micromaps`] says.
//! - The emitters, every triangle of the instances that give off light, are in a table written as
//!   they change. A pass of their own builds a tree over them in a graph buffer, which paths pick
//!   them by, as they change. As only what they read changes, it refits the tree, and builds it
//!   anew once that stops.
//! - The sky's distribution, by which paths draw ways toward its light, is in a graph buffer that
//!   two passes of their own make as the sky changes: its cells' weights, then their sums.
//! - Each pixel's light is summed, unexposed, over its paths in a graph buffer that frames keep by
//!   name. A pixel takes the paths a frame that come nearest [`FRAME_TIME`] on the GPU, one at
//!   least ([`Pace`]), until the samples asked for. After that, the image holds.
//! - Tracing starts over as what it reads changes: the viewpoint or the view's size, the
//!   instances, the lights, the sky, the exposure, the bounces, a mesh, texture or material
//!   coming, changing or going, or a frame that didn't trace.
//! - A frame that leaves out an instance whose hierarchy has yet to build or copy shows what it
//!   traced, but its paths don't count: the next frame starts over. So an image counted whole has
//!   every instance.
//!
//! The instances are gathered again in each frame that traces. That costs the CPU what the scene
//! and the frame's draws hold. It's a reference mode, and a frame that doesn't trace costs nothing.
//!
//! [`ViewMode::PathTraced`]: crate::ViewMode::PathTraced
//! [`Tracing`]: crate::Tracing

use std::collections::{HashMap, HashSet};
use std::mem::offset_of;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytemuck::{NoUninit, Pod, Zeroable};
use gg_bvh::{Placed, Scene as Parts, Top};
use gg_core::math::{DMat4, DVec3, Mat4, Vec3, libm};
use gg_core::{Result, label};
use gg_gpu::{
    Blas, BufferId, ComputePass, ComputePipeline, Device, Frame, GpuBuffer, Graph, ImageId,
    Opacity, PassId, Tlas, TlasInstance, Triangles,
};
use tracing::debug;

use crate::mesh::{FrameData, MeshPass, TracedInstance, TracedMesh};
use crate::packed::HEADER_VERTICES;
use crate::{Draws, PackedVertex, codes, halves};

pub(crate) static QUERIED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trace.spv"));
pub(crate) static WALKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/trace_walked.spv"));
static OPACITY_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/opacity.spv"));

/// The opacity micromaps' subdivision level, at most: 4^5 micro-triangles a triangle, its
/// [`Opacity`] 268 bytes. On Bistro, the alpha tests' candidates on known micro-triangles were half
/// at level 5, a fifth to a third at 4, and 59% at 6. `MOST_LEVEL` in `shaders/opacity.slang`.
const MICROMAP_LEVEL: u32 = 5;

/// The most bytes of micromaps' [`Opacity`] a frame bakes past its first mesh's: the rest wait.
const MOST_BAKED: u64 = 64 << 20;

/// The most workgroups across a dispatch of `opacity_main` (`shaders/opacity.slang`) takes, Vulkan's
/// least `maxComputeWorkGroupCount`; the rest go down.
const MOST_GROUPS: u32 = 65_535;

/// A workgroup's side, in pixels: `GROUP` in `shaders/trace.slang`.
const GROUP: u32 = 8;

/// The bytes the emitters' tree takes for each emitter it has room for, at most: two nodes of 48, a
/// key of 8 and three words, as `parts_of` in `shaders/emitter_tree.slang` lays them out.
const TREE_BYTES: u64 = 116;

/// The most cells across the sky's distribution's grid, and down: `SKY_WIDTH` in
/// `shaders/trace.slang`, and half of it.
const SKY_GRID: [u32; 2] = [1024, 512];

/// The bytes the sky's distribution takes at most: a word each for its grid's cells across and
/// down, then its sums, one more than its cells, as `sky_main` in `shaders/trace.slang` writes
/// them.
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

/// The most times the paths of the frame two before it that a frame takes.
///
/// So a GPU time read too short costs one frame of about this many times [`FRAME_TIME`].
const GROWTH: u32 = 4;

/// How long a frame goes on starting builds of meshes' hierarchies, on the render thread.
///
/// A scene's meshes are first traced over as many frames as that takes, so the frames keep coming:
/// `gg run` ends a game whose frames stop for 10 s. One build may take longer.
const BUILD_TIME: Duration = Duration::from_millis(50);

/// The most parts a scene opens one instance into.
///
/// Past a few tens, more take nothing off a walk: on Sponza and Bistro, 16 a mesh and 256 walk
/// within a twentieth of each other.
const TOP_PARTS: usize = 32;

/// The most parts a scene of `instances` opens them into.
///
/// Sponza's 103 instances, a mesh a material, each as wide as the building, walk fastest opened
/// into about 1,000 parts: a third fewer steps than unopened. Bistro's 2,906 walk a tenth fewer
/// steps in twice as many parts, and its frames take longer again in eight times as many.
fn most_parts(instances: usize) -> usize {
    (instances * 2).max(1024)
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
        let paths = paths.min(left);
        self.took = [self.took[1], paths];
        self.since = self.since.saturating_add(1);
        paths
    }
}

/// What hits on an instance read: `Traced` in `shaders/trace.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct Traced {
    vertices: [u32; 2],
    indices: [u32; 2],
    material: u32,
    /// Its first triangle's index among the emitters, or [`NO_EMITTERS`].
    emitters: u32,
    tint: [f32; 4],
    emissive: [f32; 3],
    /// As its TLAS instance's transform, so a hit reads the same however rays found it.
    world_from_unorm: [[f32; 4]; 3],
    /// [`Traced::BOTH_FACES`].
    flags: u32,
}

const _: () = {
    assert!(size_of::<Traced>() == 104);
    assert!(offset_of!(Traced, vertices) == 0);
    assert!(offset_of!(Traced, indices) == 8);
    assert!(offset_of!(Traced, material) == 16);
    assert!(offset_of!(Traced, emitters) == 20);
    assert!(offset_of!(Traced, tint) == 24);
    assert!(offset_of!(Traced, emissive) == 40);
    assert!(offset_of!(Traced, world_from_unorm) == 52);
    assert!(offset_of!(Traced, flags) == 100);
};

impl Traced {
    /// In [`Traced::flags`]: rays find the instance's back faces too. `TRACED_BOTH_FACES` in
    /// `shaders/trace.slang`.
    const BOTH_FACES: u32 = 1;

    /// What hits on `found`, of `mesh`, read, but its emitters, which [`emitting`] gives.
    fn new(found: &TracedInstance, mesh: &TracedMesh<'_>) -> Self {
        Self {
            vertices: halves(mesh.vertices.address()),
            indices: halves(mesh.indices.address() + u64::from(mesh.first_index) * 4),
            material: found.material,
            emitters: NO_EMITTERS,
            tint: found.tint.to_array(),
            emissive: found.emissive.to_array(),
            world_from_unorm: rows(found.transform * mesh_from_unorm(mesh.positions)),
            flags: if found.both_faces {
                Self::BOTH_FACES
            } else {
                0
            },
        }
    }
}

/// [`Traced::emitters`] of an instance that gives off no light.
const NO_EMITTERS: u32 = u32::MAX;

/// [`Traced::emitters`] of `found`, of `triangles` triangles, in row `row` of the table. If it
/// gives off light, its triangles are pushed onto `emitters`.
fn emitting(found: &TracedInstance, row: u32, triangles: u32, emitters: &mut Vec<[u32; 2]>) -> u32 {
    if !found.glows {
        return NO_EMITTERS;
    }
    let first = emitters.len() as u32;
    emitters.extend((0..triangles).map(|triangle| [row, triangle]));
    first
}

/// A [`TracedInstance`]'s fields, its transform as bits: equal only for exact copies.
type Bits = (u32, u32, [bool; 3], [u32; 16], [u32; 7]);

fn bits(found: &TracedInstance) -> Bits {
    let flags = [found.both_faces, found.tested, found.glows];
    let transform = found.transform.to_cols_array().map(f32::to_bits);
    let [r, g, b, a] = found.tint.to_array().map(f32::to_bits);
    let [x, y, z] = found.emissive.to_array().map(f32::to_bits);
    (
        found.mesh,
        found.material,
        flags,
        transform,
        [r, g, b, a, x, y, z],
    )
}

/// An instance as a walk finds it: `Instance` in `shaders/trace.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Instance {
    counts_from_world: [[f32; 4]; 3],
    nodes: [u32; 2],
    triangles: [u32; 2],
}

const _: () = {
    assert!(size_of::<Instance>() == 64);
    assert!(offset_of!(Instance, counts_from_world) == 0);
    assert!(offset_of!(Instance, nodes) == 48);
    assert!(offset_of!(Instance, triangles) == 56);
};

impl Instance {
    /// In an instance's [`Placed::bits`]: rays find its back faces too. In a part's first word,
    /// it's `BOTH_FACES` in `shaders/trace.slang`.
    const BOTH_FACES: u32 = 1;
    /// In an instance's [`Placed::bits`]: rays test what they find of it, as its material masks or
    /// lets light through. In a part's first word, it's `TESTED` in `shaders/trace.slang`.
    const TESTED: u32 = 2;
}

/// `Trace` in `shaders/trace.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct TraceData {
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
}

const _: () = {
    assert!(size_of::<TraceData>() == 176);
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
};

/// `TracePush` in `shaders/trace.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct TracePush {
    trace: u64,
    frame: u64,
    traced: u64,
    sums: u64,
    emitters: u64,
    tree: u64,
    sky: u64,
    coat: u64,
    emitter_count: u32,
    refitting: u32,
}

const _: () = {
    assert!(size_of::<TracePush>() <= 128);
    assert!(size_of::<TracePush>() == 72);
    assert!(offset_of!(TracePush, trace) == 0);
    assert!(offset_of!(TracePush, frame) == 8);
    assert!(offset_of!(TracePush, traced) == 16);
    assert!(offset_of!(TracePush, sums) == 24);
    assert!(offset_of!(TracePush, emitters) == 32);
    assert!(offset_of!(TracePush, tree) == 40);
    assert!(offset_of!(TracePush, sky) == 48);
    assert!(offset_of!(TracePush, coat) == 56);
    assert!(offset_of!(TracePush, emitter_count) == 64);
    assert!(offset_of!(TracePush, refitting) == 68);
};

/// `OpacityPush` in `shaders/opacity.slang`, field for field, then to its alignment.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct OpacityPush {
    vertices: u64,
    indices: u64,
    frame: u64,
    opacity: u64,
    records: u32,
    indexed: u32,
    material: u32,
    triangles: u32,
    level: u32,
    padding: u32,
}

const _: () = {
    assert!(size_of::<OpacityPush>() <= 128);
    assert!(size_of::<OpacityPush>() == 56);
    assert!(offset_of!(OpacityPush, vertices) == 0);
    assert!(offset_of!(OpacityPush, indices) == 8);
    assert!(offset_of!(OpacityPush, frame) == 16);
    assert!(offset_of!(OpacityPush, opacity) == 24);
    assert!(offset_of!(OpacityPush, records) == 32);
    assert!(offset_of!(OpacityPush, level) == 48);
    assert!(offset_of!(OpacityPush, padding) == 52);
};

/// Where the device has micromaps: BLASes over opacity micromaps for the meshes of instances whose
/// test is their material's mask alone, by which rays skip the test where its answer is certain.
/// `shaders/opacity.slang` says how they're baked.
///
/// - A frame that traces such an instance queues its mesh and material, if it uploaded nothing.
/// - The next bakes up to [`MOST_BAKED`] of them, and builds a micromap and BLAS of each.
/// - The one after traces the new BLASes, which start tracing over.
///
/// Any upload that changed what's drawn, in a frame that traced or not, drops them all, queued and
/// planned too: the meshes, textures or materials they read may have changed.
struct Micromaps {
    pipeline: ComputePipeline,
    /// [`MICROMAP_LEVEL`], or the device's most if less.
    level: u32,
    /// The meshes' [`changes`](MeshPass::changes) the rest were found at.
    changes: u64,
    /// By mesh and material: the address of the vertices baked, and the BLAS.
    built: HashMap<(u32, u32), (u64, Blas)>,
    /// By mesh and material: found since the last frame planned its bakes, in order.
    queued: Vec<(u32, u32)>,
    /// What the next frame bakes, as the last frame that traced planned it; and the frame being
    /// recorded.
    planned: Vec<Bake>,
    baking: Vec<Bake>,
}

/// A mesh and material a frame bakes: the mesh's triangles, and where their [`Opacity`] starts in
/// the frame's buffer.
#[derive(Clone, Copy)]
struct Bake {
    mesh: u32,
    material: u32,
    triangles: u32,
    offset: u64,
}

impl Micromaps {
    fn new(device: &Arc<Device>) -> Result<Self> {
        Ok(Self {
            pipeline: ComputePipeline::new(
                device,
                "path traced opacity",
                OPACITY_SPIRV,
                c"opacity_main",
            )?,
            level: MICROMAP_LEVEL.min(device.most_micromap_level()),
            changes: 0,
            built: HashMap::new(),
            queued: Vec::new(),
            planned: Vec::new(),
            baking: Vec::new(),
        })
    }
}

/// What a frame that traces reads besides its instances.
///
/// The tracer starts over or goes on by it.
pub(crate) struct Seen<'a> {
    pub(crate) number: u64,
    pub(crate) size: [u32; 2],
    /// Unjittered.
    pub(crate) clip_from_world: Mat4,
    /// The lights, as shaders read them.
    pub(crate) lights: &'a [u8],
    /// The luminance a sky texel of 1 stands for, if there's a sky, and whether its light was
    /// prefiltered anew in this frame.
    pub(crate) sky: Option<f32>,
    pub(crate) prefiltered: bool,
    /// How far an image sky is turned, as [`SkyImage::rotation`](crate::SkyImage::rotation) says:
    /// 0 for the atmosphere.
    pub(crate) turn: f32,
    pub(crate) exposure: f32,
    /// As [`MeshPass::uploaded`] says.
    pub(crate) uploaded: bool,
    /// The paths a pixel takes in all: at least one.
    pub(crate) samples: u32,
    /// The most a path bounces ([`ViewMode::PathTraced`](crate::ViewMode::PathTraced)).
    pub(crate) bounces: u32,
    /// [`Renderer::trace_glass_as_cycles`](crate::Renderer::trace_glass_as_cycles).
    pub(crate) glass_as_cycles: bool,
    /// The GPU time of the frame two before, if known ([`Frame::gpu_time`]).
    pub(crate) gpu_time: Option<Duration>,
}

/// The tracer's passes in a frame's graph.
///
/// - Where it bakes micromaps, the bake's, writing their [`Opacity`], and the build's, building
///   BLASes over them.
/// - The emitters', which builds their `tree`.
/// - The sky's two, which make its distribution, `sky`: the weights of its cells, then their sums.
/// - The paths', with the view's size, the light it sums into, and the colors it writes. The view
///   shows those colors.
/// - Where asked, the read of those colors back ([`Renderer::light_read`]).
///
/// [`Renderer::light_read`]: crate::Renderer::light_read
pub(crate) struct Plan {
    micromaps: Option<(PassId, PassId, BufferId)>,
    emitting: PassId,
    tree: BufferId,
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

/// A model mesh's level 0 as its hierarchy is built from.
///
/// Where the renderer traces without ray queries, the mesh pass keeps one for each unskinned model
/// mesh, from when the mesh streams until its first trace: 6 bytes a vertex and 12 a triangle.
pub(crate) struct Source {
    /// Each vertex's position, in counts.
    positions: Vec<[u16; 3]>,
    /// Level 0's indices.
    indices: Vec<u32>,
}

impl Source {
    /// Of the first `count` vertices of `vertices`, a model mesh's buffer with its header first,
    /// and of `indices`, its level 0's.
    ///
    /// # Panics
    ///
    /// If `vertices` holds fewer vertices.
    pub(crate) fn new(vertices: &[u8], count: u32, indices: &[u32]) -> Self {
        let stride = size_of::<PackedVertex>();
        let packed = &vertices[HEADER_VERTICES * stride..][..count as usize * stride];
        let (packed, _) = packed.as_chunks::<{ size_of::<PackedVertex>() }>();
        // A vertex's position is its first three 16-bit counts, as the GPU reads them.
        let position = |vertex: &[u8; size_of::<PackedVertex>()]| {
            [0, 2, 4].map(|at| u16::from_le_bytes([vertex[at], vertex[at + 1]]))
        };
        Self {
            positions: packed.iter().map(position).collect(),
            indices: indices.to_vec(),
        }
    }
}

/// A mesh's hierarchy on the GPU.
struct Hierarchy {
    /// The address of the vertices it was built from.
    built_from: u64,
    /// `Node`s and `MeshTriangle`s in `shaders/trace.slang`.
    nodes: GpuBuffer,
    triangles: GpuBuffer,
    /// What frames have yet to copy into them.
    copying: Option<gg_bvh::Mesh>,
    /// What a scene opens its instances by.
    top: Top,
}

impl Hierarchy {
    /// Builds the hierarchy over `source`, of mesh `index`, whose vertices are at `built_from`.
    fn new(device: &Arc<Device>, index: u32, built_from: u64, source: &Source) -> Result<Self> {
        let began = Instant::now();
        let mesh = gg_bvh::triangles(&source.positions, &source.indices);
        let bytes = |slice: &[u8]| slice.len() as u64;
        let nodes = bytes(bytemuck::cast_slice(&mesh.nodes));
        let triangles = bytes(bytemuck::cast_slice(&mesh.triangles));
        debug!(
            code = codes::RENDERER_MESH_HIERARCHY.as_str(),
            mesh = index,
            triangles = mesh.triangles.len(),
            bytes = nodes + triangles,
            ms = gg_core::log::millis(began.elapsed()),
            "Mesh's hierarchy built"
        );
        Ok(Self {
            built_from,
            nodes: GpuBuffer::new(device, nodes, "traced mesh's nodes")?,
            triangles: GpuBuffer::new(device, triangles, "traced mesh's triangles")?,
            top: mesh.top(TOP_PARTS),
            copying: Some(mesh),
        })
    }

    /// Copies what's left of it to the GPU, and returns whether the frame's shaders may read it.
    ///
    /// Through a transfer queue, that's a frame or more after the copies.
    fn ready(&mut self, frame: &mut Frame<'_>) -> Result<bool> {
        // Kept until every part is copied, so a copy that fails is tried again.
        if let Some(mesh) = &self.copying {
            let parts: [(&mut GpuBuffer, &[u8]); 2] = [
                (&mut self.nodes, bytemuck::cast_slice(&mesh.nodes)),
                (&mut self.triangles, bytemuck::cast_slice(&mesh.triangles)),
            ];
            for (buffer, bytes) in parts {
                while buffer.streamed() < bytes.len() as u64 {
                    frame.stream_buffer(buffer, bytes, u64::MAX)?;
                }
            }
            self.copying = None;
        }
        Ok(frame.finish_buffer(&mut self.nodes)? && frame.finish_buffer(&mut self.triangles)?)
    }
}

/// What rays find hits in through ray queries.
struct Queried {
    tlas: Tlas,
    /// By mesh handle: the address of the vertices it was built from, whether it's opaque, and
    /// its BLAS.
    blases: Vec<Option<(u64, bool, Blas)>>,
    /// By mesh handle: whether rays test what they find of an instance of it, this frame.
    tested: Vec<bool>,
    micromaps: Option<Micromaps>,
    /// The TLAS's instances as last written, and the next frame's.
    instances: Vec<TlasInstance>,
    next: Vec<TlasInstance>,
    /// Their table, and how many rows it holds.
    table: Option<(GpuBuffer, usize)>,
}

impl Queried {
    /// Puts the frame's instances into `next`, what hits on each read into `traced`, and their
    /// emitters into `emitters`.
    ///
    /// - Builds the BLASes of meshes newly drawn, and again of those whose instances' testing
    ///   changed.
    /// - Takes, drops and queues micromaps as [`Micromaps`] says, the frame having `uploaded` as
    ///   [`MeshPass::uploaded`] says, and plans the next frame's bakes.
    fn gather(
        &mut self,
        frame: &mut Frame<'_>,
        meshes: &MeshPass,
        uploaded: bool,
        found: &[TracedInstance],
        traced: &mut Vec<Traced>,
        emitters: &mut Vec<[u32; 2]>,
    ) -> Result<()> {
        // A mesh gone or streamed anew has another BLAS made when next traced.
        for (index, held) in self.blases.iter_mut().enumerate() {
            let address = meshes
                .traced_mesh(index as u32)
                .map(|mesh| mesh.vertices.address());
            if held
                .as_ref()
                .is_some_and(|&(built, _, _)| Some(built) != address)
            {
                *held = None;
            }
        }
        if let Some(micromaps) = &mut self.micromaps {
            std::mem::swap(&mut micromaps.baking, &mut micromaps.planned);
            micromaps.planned.clear();
            if micromaps.changes != meshes.changes() {
                micromaps.changes = meshes.changes();
                micromaps.built.clear();
                micromaps.queued.clear();
                micromaps.baking.clear();
            }
        }
        self.tested.clear();
        for found in found.iter().filter(|found| found.tested) {
            let index = found.mesh as usize;
            if self.tested.len() <= index {
                self.tested.resize(index + 1, false);
            }
            self.tested[index] = true;
        }
        self.next.clear();
        for found in found {
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            if mesh.triangles == 0 || mesh.positions.count == 0 {
                continue;
            }
            let index = found.mesh as usize;
            if self.blases.len() <= index {
                self.blases.resize_with(index + 1, || None);
            }
            // A mesh is opaque unless rays test an instance of it, whose triangles they then meet
            // each once (`NO_DUPLICATE_ANY_HIT`). Opaque, Bistro's paths took 2.5% less time.
            let opaque = !self.tested.get(index).is_some_and(|&tested| tested);
            let held = self.blases[index].as_ref();
            if held.is_none_or(|&(_, built_opaque, _)| built_opaque != opaque) {
                let blas = frame.build_blas(&triangles_of(&mesh, opaque), "traced mesh")?;
                self.blases[index] = Some((mesh.vertices.address(), opaque, blas));
            }
            let (_, _, plain) = self.blases[index].as_ref().expect("just built");
            let mut blas = plain;
            // A micromap is baked for its material's alpha alone: an instance whose tint changes its
            // alpha is tested by its own, in full.
            let micromapped = found.masked && found.tint.w == 1.0;
            if let (Some(micromaps), true) = (&mut self.micromaps, micromapped) {
                let key = (found.mesh, found.material);
                match micromaps.built.get(&key) {
                    Some((baked, over)) if *baked == mesh.vertices.address() => blas = over,
                    _ => {
                        let planned = |bake: &Bake| (bake.mesh, bake.material) == key;
                        let waiting =
                            micromaps.queued.contains(&key) || micromaps.baking.iter().any(planned);
                        if !uploaded && !waiting {
                            micromaps.queued.push(key);
                        }
                    }
                }
            }
            let row = traced.len() as u32;
            let faces = if found.both_faces {
                TlasInstance::BOTH_FACES
            } else {
                0
            };
            // Rays test what they find of a tested instance (`covers`, `passed`). They take the rest
            // as found, even where another instance made their mesh's BLAS non-opaque.
            let opaque = if found.tested {
                0
            } else {
                TlasInstance::OPAQUE
            };
            let hits = Traced {
                emitters: emitting(found, row, mesh.triangles, emitters),
                ..Traced::new(found, &mesh)
            };
            // Its BLAS holds the counts read as UNORM (`Triangles`).
            self.next.push(TlasInstance {
                transform: hits.world_from_unorm,
                index_and_mask: row | 0xFF << 24,
                offset_and_flags: faces | opaque,
                blas: blas.address(),
            });
            traced.push(hits);
        }
        if let Some(micromaps) = &mut self.micromaps {
            plan_bakes(micromaps, meshes);
        }
        Ok(())
    }

    fn changed(&self) -> bool {
        bytemuck::cast_slice::<_, u8>(&self.next) != bytemuck::cast_slice::<_, u8>(&self.instances)
            || self.table.is_none()
    }

    /// Takes the instances gathered, writes them into their table, and builds the TLAS over them.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        std::mem::swap(&mut self.instances, &mut self.next);
        let table = &mut self.table;
        let instances = write_table(device, frame, table, &self.instances, "traced instances")?;
        frame.build_tlas(&mut self.tlas, instances, 0, self.instances.len() as u32)
    }
}

/// What rays find hits in by walking hierarchies.
struct Walked {
    /// By mesh handle.
    hierarchies: Vec<Option<Hierarchy>>,
    /// The instances as last written, and the next frame's.
    instances: Vec<Instance>,
    next: Vec<Instance>,
    /// Each of the next frame's instances' mesh, [`Placed::bits`] and transform from its mesh's
    /// counts to the world.
    placed: Vec<(u32, u32, DMat4)>,
    /// The hierarchy over the instances as last written.
    scene: Parts,
    /// The instances' table, the scene's nodes' and its parts', and how many rows each holds.
    instance_table: Option<(GpuBuffer, usize)>,
    node_table: Option<(GpuBuffer, usize)>,
    part_table: Option<(GpuBuffer, usize)>,
}

impl Walked {
    /// Puts the frame's instances into `next`, what hits on each read into `traced`, and their
    /// emitters into `emitters`.
    ///
    /// Builds the hierarchies of meshes newly drawn, for up to [`BUILD_TIME`], taking their sources
    /// from `meshes`. An instance is left out until its mesh's hierarchy is built and frames have
    /// copied it, and while its transform or its inverse isn't finite, like a TLAS leaves it out.
    ///
    /// Returns whether it left out an instance until its hierarchy is built or copied.
    fn gather(
        &mut self,
        device: &Arc<Device>,
        frame: &mut Frame<'_>,
        meshes: &mut MeshPass,
        found: &[TracedInstance],
        traced: &mut Vec<Traced>,
        emitters: &mut Vec<[u32; 2]>,
    ) -> Result<bool> {
        // A mesh gone or streamed anew has another hierarchy built when next traced.
        for (index, held) in self.hierarchies.iter_mut().enumerate() {
            let address = meshes
                .traced_mesh(index as u32)
                .map(|mesh| mesh.vertices.address());
            if held
                .as_ref()
                .is_some_and(|built| Some(built.built_from) != address)
            {
                *held = None;
            }
        }
        self.next.clear();
        self.placed.clear();
        let began = Instant::now();
        let mut built_one = false;
        let mut waiting = false;
        for found in found {
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            if mesh.triangles == 0 || mesh.positions.count == 0 {
                continue;
            }
            let positions = mesh.positions;
            let vertices = mesh.vertices.address();
            let triangles = mesh.triangles;
            // Made while the mesh borrows `meshes`: taking its source below borrows it mutably.
            let hits = Traced::new(found, &mesh);
            let index = found.mesh as usize;
            if self.hierarchies.len() <= index {
                self.hierarchies.resize_with(index + 1, || None);
            }
            if self.hierarchies[index].is_none() {
                // Later frames build the rest. A frame builds one whatever the time, so that
                // gathering a large scene's instances never holds every build off.
                if built_one && began.elapsed() >= BUILD_TIME {
                    waiting = true;
                    continue;
                }
                // A mesh keeps its source from when it streams, so only one whose hierarchy
                // failed to build has none.
                let Some(source) = meshes.take_traced_source(found.mesh) else {
                    continue;
                };
                let built = Hierarchy::new(device, found.mesh, vertices, &source)?;
                self.hierarchies[index] = Some(built);
                built_one = true;
            }
            let hierarchy = self.hierarchies[index].as_mut().expect("just built");
            if !hierarchy.ready(frame)? {
                waiting = true;
                continue;
            }
            // In doubles: the inverse of a float's transform far from the origin loses the
            // counts' last places.
            let world_from_counts = found.transform.as_dmat4()
                * DMat4::from_translation(positions.offset.as_dvec3())
                * DMat4::from_scale(DVec3::splat(f64::from(positions.step)));
            let counts_from_world = world_from_counts.inverse();
            if !(counts_from_world.is_finite() && hierarchy.top.finite(&world_from_counts)) {
                continue;
            }
            let faces = if found.both_faces {
                Instance::BOTH_FACES
            } else {
                0
            };
            let tested = if found.tested { Instance::TESTED } else { 0 };
            self.placed
                .push((found.mesh, faces | tested, world_from_counts));
            self.next.push(Instance {
                counts_from_world: rows(counts_from_world.as_mat4()),
                nodes: halves(hierarchy.nodes.address()),
                triangles: halves(hierarchy.triangles.address()),
            });
            let row = traced.len() as u32;
            traced.push(Traced {
                emitters: emitting(found, row, triangles, emitters),
                ..hits
            });
        }
        Ok(waiting)
    }

    fn changed(&self) -> bool {
        bytemuck::cast_slice::<_, u8>(&self.next) != bytemuck::cast_slice::<_, u8>(&self.instances)
            || self.instance_table.is_none()
    }

    /// Takes the instances gathered, builds the scene's hierarchy over them, and writes both into
    /// their tables.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        std::mem::swap(&mut self.instances, &mut self.next);
        let placed: Vec<Placed<'_>> = (self.placed.iter())
            .map(|&(mesh, bits, world_from_counts)| {
                let hierarchy = self.hierarchies[mesh as usize].as_ref();
                Placed {
                    top: &hierarchy.expect("gathered with its hierarchy").top,
                    world_from_counts,
                    bits,
                }
            })
            .collect();
        gg_bvh::scene(&placed, most_parts(placed.len()), &mut self.scene);
        let table = &mut self.instance_table;
        write_table(device, frame, table, &self.instances, "traced instances")?;
        let table = &mut self.node_table;
        write_table(
            device,
            frame,
            table,
            &self.scene.nodes,
            "traced scene's nodes",
        )?;
        let table = &mut self.part_table;
        write_table(
            device,
            frame,
            table,
            &self.scene.parts,
            "traced scene's parts",
        )?;
        Ok(())
    }
}

/// From a mesh's counts read as UNORM, as a BLAS holds them, to the mesh's space, as `unpack` in
/// `shaders/shading.slang` takes them.
fn mesh_from_unorm(positions: crate::mesh::Positions) -> Mat4 {
    Mat4::from_translation(positions.offset)
        * Mat4::from_scale(Vec3::splat(positions.step * 65535.0))
}

/// `transform`'s first three rows: a 3x4, row-major.
fn rows(transform: Mat4) -> [[f32; 4]; 3] {
    let [x, y, z, w] = transform.to_cols_array_2d();
    [0, 1, 2].map(|row| [x[row], y[row], z[row], w[row]])
}

/// What `mesh`'s BLAS is built from: its level 0's triangles, `opaque` or each a candidate seen
/// once a ray, as shaders testing them need.
fn triangles_of<'a>(mesh: &TracedMesh<'a>, opaque: bool) -> Triangles<'a> {
    let stride = size_of::<PackedVertex>() as u64;
    Triangles {
        vertices: mesh.vertices,
        first_vertex: HEADER_VERTICES as u64 * stride,
        vertex_stride: stride,
        vertex_count: mesh.positions.count,
        indices: mesh.indices,
        first_index: u64::from(mesh.first_index) * 4,
        triangles: mesh.triangles,
        opaque,
    }
}

/// Plans the next frame's bakes from `micromaps`' queue: in order, as many of `meshes` as fit
/// [`MOST_BAKED`], one at least, each from a multiple of 256 bytes. A mesh gone leaves the queue.
fn plan_bakes(micromaps: &mut Micromaps, meshes: &MeshPass) {
    let mut end = 0;
    let mut taken = 0;
    for &(mesh, material) in &micromaps.queued {
        if let Some(traced) = meshes.traced_mesh(mesh) {
            let bytes = Opacity::bytes(traced.triangles, micromaps.level).next_multiple_of(256);
            if end > 0 && end + bytes > MOST_BAKED {
                break;
            }
            micromaps.planned.push(Bake {
                mesh,
                material,
                triangles: traced.triangles,
                offset: end,
            });
            end += bytes;
        }
        taken += 1;
    }
    micromaps.queued.drain(..taken);
}

/// Records the bake's pass, `baking`, which writes the [`Opacity`] of what `micromaps` bakes into
/// `opacity`, and the build's, `building`, which builds a micromap and BLAS over each. The bake
/// reads `meshes` and the materials of the frame data at `partial`.
fn bake(
    micromaps: &mut Micromaps,
    frame: &mut Frame<'_>,
    meshes: &MeshPass,
    baking: PassId,
    building: PassId,
    opacity: BufferId,
    partial: u64,
) -> Result<()> {
    // The frame that queued them, and this one, uploaded nothing, or this one would bake nothing.
    let traced = |bake: &Bake| {
        (meshes.traced_mesh(bake.mesh))
            .filter(|mesh| mesh.triangles == bake.triangles)
            .expect("a mesh baked is as it was queued")
    };
    let level = micromaps.level;
    let mut pass = frame.compute(baking);
    pass.set_pipeline(&micromaps.pipeline);
    let start = pass.address(opacity);
    for bake in &micromaps.baking {
        let mesh = traced(bake);
        let push = OpacityPush {
            vertices: mesh.vertices.address(),
            indices: mesh.indices.address() + u64::from(mesh.first_index) * 4,
            frame: partial,
            opacity: start + bake.offset,
            records: (Opacity::triangles_at(mesh.triangles, level) / 4) as u32,
            indexed: (Opacity::indices_at(mesh.triangles, level) / 4) as u32,
            material: bake.material,
            triangles: mesh.triangles,
            level,
            padding: 0,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        let groups = mesh.triangles.min(MOST_GROUPS);
        pass.dispatch([groups, mesh.triangles.div_ceil(MOST_GROUPS), 1]);
    }
    drop(pass);
    let mut build = frame.build(building);
    for bake in micromaps.baking.drain(..) {
        let mesh = traced(&bake);
        let over = Opacity {
            buffer: opacity,
            offset: bake.offset,
            triangles: mesh.triangles,
            level,
        };
        let blas = build.blas(&triangles_of(&mesh, false), &over, "traced masked mesh")?;
        let key = (bake.mesh, bake.material);
        micromaps.built.insert(key, (mesh.vertices.address(), blas));
    }
    Ok(())
}

/// Writes `rows` into `table`, and returns its buffer.
///
/// The table is made anew as the rows outgrow it. It holds a row however few there are, zeroed,
/// because builds and shaders take only buffers frames have written.
fn write_table<'a, T: Pod>(
    device: &Arc<Device>,
    frame: &mut Frame<'_>,
    table: &'a mut Option<(GpuBuffer, usize)>,
    rows: &[T],
    name: &str,
) -> Result<&'a GpuBuffer> {
    let count = rows.len().max(1);
    if table.as_ref().is_none_or(|&(_, room)| room < count) {
        let room = count.next_power_of_two();
        let buffer = GpuBuffer::new(device, (room * size_of::<T>()) as u64, name)?;
        *table = Some((buffer, room));
    }
    let (buffer, _) = table.as_mut().expect("just made");
    if rows.is_empty() {
        frame.write_buffer(buffer, 0, bytemuck::bytes_of(&T::zeroed()))?;
    } else {
        frame.write_buffer(buffer, 0, bytemuck::cast_slice(rows))?;
    }
    Ok(buffer)
}

/// What rays find hits in, by whether the device has ray queries.
enum Scene {
    Queried(Queried),
    Walked(Walked),
}

pub(crate) struct TracePass {
    device: Arc<Device>,
    pipeline: ComputePipeline,
    emitting: ComputePipeline,
    weighing: ComputePipeline,
    summing: ComputePipeline,
    scene: Scene,
    /// The instances the frame traces, and their [`Bits`], kept so frames don't allocate.
    found: Vec<TracedInstance>,
    kept: HashSet<Bits>,
    /// What hits on each instance read, as last written, and the next frame's.
    traced: Vec<Traced>,
    next_traced: Vec<Traced>,
    /// Their table, and how many rows it holds.
    traced_table: Option<(GpuBuffer, usize)>,
    /// Each emitter's instance, by its row in the tables, and its triangle in the instance's mesh,
    /// as last written, and the next frame's.
    emitters: Vec<[u32; 2]>,
    next_emitters: Vec<[u32; 2]>,
    /// Their table, and how many rows it holds.
    emitter_table: Option<(GpuBuffer, usize)>,
    /// The emitters the next frame plans their tree's room for: the last frame's, at least one, to
    /// the next power of two.
    room: u32,
    /// How many emitters paths pick from in the frame being recorded: 0 where its tree was planned
    /// with too little room for them, until the next frame's.
    picked: u32,
    /// Whether the frame being recorded builds their tree anew, or refits it: keeps its order and
    /// hierarchy, for the same emitters.
    building: bool,
    refitting: bool,
    /// What the last frame that traced read besides its instances.
    number: u64,
    size: [u32; 2],
    clip_from_world: Mat4,
    lights: Vec<u8>,
    sky: Option<f32>,
    turn: f32,
    exposure: f32,
    bounces: u32,
    glass_as_cycles: bool,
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
    /// A tracer through the device's ray queries, or one that walks hierarchies on a device
    /// without them.
    ///
    /// The second needs each traced mesh's [`Source`], which only a mesh pass told to keeps
    /// ([`MeshPass::new`]).
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let (scene, spirv, entry) = if device.ray_query() {
            let queried = Queried {
                tlas: Tlas::new(device, "traced instances")?,
                blases: Vec::new(),
                tested: Vec::new(),
                micromaps: device
                    .micromaps()
                    .then(|| Micromaps::new(device))
                    .transpose()?,
                instances: Vec::new(),
                next: Vec::new(),
                table: None,
            };
            (Scene::Queried(queried), QUERIED, c"trace_main")
        } else {
            let walked = Walked {
                hierarchies: Vec::new(),
                instances: Vec::new(),
                next: Vec::new(),
                placed: Vec::new(),
                scene: Parts::default(),
                instance_table: None,
                node_table: None,
                part_table: None,
            };
            (Scene::Walked(walked), WALKED, c"walk_main")
        };
        Ok(Self {
            device: device.clone(),
            pipeline: ComputePipeline::new(device, "path trace", spirv, entry)?,
            emitting: ComputePipeline::new(
                device,
                "path traced emitters",
                spirv,
                c"emitters_main",
            )?,
            weighing: ComputePipeline::new(
                device,
                "path traced sky weights",
                spirv,
                c"sky_weights_main",
            )?,
            summing: ComputePipeline::new(device, "path traced sky", spirv, c"sky_main")?,
            scene,
            found: Vec::new(),
            kept: HashSet::new(),
            traced: Vec::new(),
            next_traced: Vec::new(),
            traced_table: None,
            emitters: Vec::new(),
            next_emitters: Vec::new(),
            emitter_table: None,
            room: 1,
            picked: 0,
            building: false,
            refitting: false,
            number: 0,
            size: [0; 2],
            clip_from_world: Mat4::ZERO,
            lights: Vec::new(),
            sky: None,
            turn: 0.0,
            exposure: 0.0,
            bounces: 0,
            glass_as_cycles: false,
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

    /// The emitters the next frame plans their tree's room for, as [`plan`](Self::plan) takes them.
    pub(crate) fn room(&self) -> u32 {
        self.room
    }

    /// The bytes of micromaps' [`Opacity`] the next frame bakes, as [`plan`](Self::plan) takes
    /// them: 0 for none.
    pub(crate) fn baking(&self) -> u64 {
        let Scene::Queried(Queried {
            micromaps: Some(micromaps),
            ..
        }) = &self.scene
        else {
            return 0;
        };
        (micromaps.planned.last()).map_or(0, |bake| {
            bake.offset + Opacity::bytes(bake.triangles, micromaps.level)
        })
    }

    /// Declares in `graph` the passes tracing the view, of `size` pixels: the bake's and the
    /// build's, of `baking` bytes of micromaps' opacity, if any, the emitters', building a tree of
    /// up to `room` emitters, the sky's, the paths', then the read of their colors if `read`.
    ///
    /// The sky's passes and the paths' sample `sky`, the sky's light, if the frame prefilters it.
    pub(crate) fn plan(
        graph: &mut Graph,
        size: [u32; 2],
        sky: impl Iterator<Item = ImageId> + Clone,
        room: u32,
        baking: u64,
        read: bool,
    ) -> Plan {
        let micromaps = (baking > 0).then(|| {
            let opacity = graph.buffer("path traced opacity", baking);
            let baking = graph.compute(label!("path traced opacity"));
            let baking = baking.write_buffer(opacity).add();
            let building = graph.build(label!("build BLAS")).read_buffer(opacity).add();
            (baking, building, opacity)
        });
        let shown = graph.hdr("path traced", size);
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        let sums = graph.buffer("path traced light", pixels * 16);
        let tree = graph.buffer("path traced emitters", u64::from(room) * TREE_BYTES);
        let weights = graph.buffer("path traced sky", SKY_BYTES);
        // Added every frame that traces, so the frames keep the tree and the sky's distribution:
        // each is made only as what it reads changes.
        let emitting = graph.compute(label!("path traced emitters"));
        let emitting = emitting.write_buffer(tree).add();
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
        let pass = sky.fold(graph.compute(label!("path trace")), ComputePass::sample);
        let pass = pass
            .read_buffer(tree)
            .read_buffer(weights)
            .write_buffer(sums)
            .overwrite(shown)
            .add();
        let read = read.then(|| graph.read_image(label!("read path traced"), shown));
        Plan {
            micromaps,
            emitting,
            tree,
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

    /// Readies the frame's tracing, before its passes.
    ///
    /// - Builds the BLASes or hierarchies of meshes newly drawn. A hierarchy takes its mesh's
    ///   [`Source`] from `meshes`.
    /// - Takes, drops and queues micromaps as [`Micromaps`] says, and plans the next frame's bakes.
    /// - Writes the instances, and builds the TLAS or the hierarchy over them, if they changed.
    /// - Writes the emitters if they changed, and has the emitters' pass build their tree anew or
    ///   refit it.
    /// - Starts over if what it reads changed, as `seen` says, or if it leaves out an instance
    ///   until its hierarchy is built or copied.
    pub(crate) fn prepare(
        &mut self,
        frame: &mut Frame<'_>,
        meshes: &mut MeshPass,
        draws: &Draws,
        seen: &Seen<'_>,
    ) -> Result<()> {
        let _zone = gg_core::zone!();
        meshes.traced_instances(draws, &mut self.found);
        // An exact copy is traced once. A path finds only one of two coincident surfaces, but
        // emitters picked from both would count its light twice, and shadow rays pass both.
        self.kept.clear();
        self.found.retain(|found| self.kept.insert(bits(found)));
        let (device, found) = (&self.device, &self.found);
        let (traced, emitters) = (&mut self.next_traced, &mut self.next_emitters);
        traced.clear();
        emitters.clear();
        let (changed, waiting) = match &mut self.scene {
            Scene::Queried(queried) => {
                queried.gather(frame, meshes, seen.uploaded, found, traced, emitters)?;
                (queried.changed(), false)
            }
            Scene::Walked(walked) => {
                let waiting = walked.gather(device, frame, meshes, found, traced, emitters)?;
                (walked.changed(), waiting)
            }
        };
        let changed = changed || self.next_traced != self.traced;
        if changed {
            std::mem::swap(&mut self.traced, &mut self.next_traced);
            let table = &mut self.traced_table;
            write_table(device, frame, table, &self.traced, "traced hits")?;
            match &mut self.scene {
                Scene::Queried(queried) => queried.write(device, frame)?,
                Scene::Walked(walked) => walked.write(device, frame)?,
            }
        }
        let emitters_changed = self.next_emitters != self.emitters || self.emitter_table.is_none();
        if emitters_changed {
            std::mem::swap(&mut self.emitters, &mut self.next_emitters);
            let table = &mut self.emitter_table;
            write_table(device, frame, table, &self.emitters, "traced emitters")?;
        }
        // The tree this frame planned has room for `room` emitters: with fewer than it has, paths
        // pick none until the next frame's plan holds them all.
        let count = self.emitters.len() as u32;
        let picked = if count <= self.room { count } else { 0 };
        self.room = count.max(1).next_power_of_two();
        let followed = seen.number == self.number + 1;
        if !followed {
            self.pace.forget();
        }
        // Their tree reads the instances, their meshes and materials, and the textures. The frames
        // keep it only while each frame traces with as many emitters. A refit keeps the order the
        // emitters had where they were built, which grows loose as they move: once what it reads
        // stops changing, it's built anew.
        let moved = changed || seen.uploaded;
        let fresh = emitters_changed || !followed || picked != self.picked;
        let settled = self.refitting && !moved;
        self.building = picked > 0 && (fresh || settled);
        self.refitting = picked > 0 && !self.building && moved;
        // The sky's distribution reads its light, which a frame prefiltering anew changes, laid
        // over an image sky unturned. The frames keep it only while each frame traces.
        self.weighing_sky = !followed || seen.prefiltered || seen.sky != self.sky;
        // A waiting frame starts over too: one that went on would sum paths the next frame takes
        // again by the same seeds.
        let restart = changed
            || emitters_changed
            || waiting
            || !followed
            || seen.size != self.size
            || seen.clip_from_world != self.clip_from_world
            || seen.lights != &self.lights[..]
            || seen.sky != self.sky
            || seen.turn != self.turn
            || seen.prefiltered
            || seen.exposure != self.exposure
            || seen.bounces != self.bounces
            || seen.glass_as_cycles != self.glass_as_cycles
            || seen.uploaded
            || picked != self.picked;
        self.picked = picked;
        if restart {
            self.taken = 0;
            self.pace.start_over();
            self.size = seen.size;
            self.clip_from_world = seen.clip_from_world;
            self.lights.clear();
            self.lights.extend_from_slice(seen.lights);
            self.sky = seen.sky;
            self.turn = seen.turn;
            self.exposure = seen.exposure;
            self.bounces = seen.bounces;
            self.glass_as_cycles = seen.glass_as_cycles;
        }
        self.number = seen.number;
        self.waiting = waiting;
        let left = seen.samples.max(1).saturating_sub(self.taken);
        self.taking = self.pace.next(seen.gpu_time, left);
        Ok(())
    }

    /// Records `plan`'s passes, and returns the frame's number if it reads the paths' colors back,
    /// else 0.
    ///
    /// The bake's and the emitters' read only the materials of the frame's data that `partial`
    /// uploaded, the bake's `meshes` too. The sky's and the paths' read the frame's data that
    /// `frame_data` gives from the indices of the images each samples.
    pub(crate) fn record(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        meshes: &MeshPass,
        partial: u64,
        frame_data: impl Fn(&dyn Fn(ImageId) -> u32) -> FrameData,
    ) -> Result<u64> {
        if let Some((baking, building, opacity)) = plan.micromaps {
            let Scene::Queried(Queried {
                micromaps: Some(micromaps),
                ..
            }) = &mut self.scene
            else {
                panic!("only a device with micromaps bakes");
            };
            bake(micromaps, frame, meshes, baking, building, opacity, partial)?;
        }
        let address = |table: &Option<(GpuBuffer, usize)>| {
            let (buffer, _) = table.as_ref().expect("written as the frame began");
            buffer.address()
        };
        let mut push = TracePush {
            trace: 0,
            frame: 0,
            traced: address(&self.traced_table),
            sums: 0,
            emitters: address(&self.emitter_table),
            tree: 0,
            sky: 0,
            coat: meshes.coat_address(),
            emitter_count: self.picked,
            refitting: u32::from(self.refitting),
        };
        let mut pass = frame.compute(plan.emitting);
        if self.building || self.refitting {
            push.frame = partial;
            push.tree = pass.address(plan.tree);
            pass.set_pipeline(&self.emitting);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch([1, 1, 1]);
        }
        drop(pass);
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
        let mut trace = TraceData {
            world_from_clip: self.clip_from_world.inverse().to_cols_array(),
            scene: [0; 2],
            instances: [0; 2],
            size: plan.size,
            taken: self.taken,
            samples: self.taking,
            target: pass.storage(plan.shown, 0),
            bounces: self.bounces,
            instance_count: 0,
            parts: [0; 2],
            center: [0.0; 3],
            rows: [[0.0; 3]; 3],
            glass_as_cycles: u32::from(self.glass_as_cycles),
            sky_turn: [libm::cosf(self.turn), libm::sinf(self.turn)],
        };
        match &self.scene {
            Scene::Queried(queried) => trace.scene = halves(queried.tlas.address()),
            Scene::Walked(walked) => {
                trace.scene = halves(address(&walked.node_table));
                trace.instances = halves(address(&walked.instance_table));
                trace.instance_count = walked.instances.len() as u32;
                trace.parts = halves(address(&walked.part_table));
                trace.center = walked.scene.center;
                trace.rows = walked.scene.rows;
            }
        }
        push.trace = pass.upload(bytemuck::bytes_of(&trace))?.address();
        push.frame = pass.upload(bytemuck::bytes_of(&shared))?.address();
        push.sums = pass.address(plan.sums);
        push.tree = pass.address(plan.tree);
        push.sky = pass.address(plan.sky);
        pass.set_pipeline(&self.pipeline);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
        drop(pass);
        if !self.waiting {
            self.taken += self.taking;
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
}
