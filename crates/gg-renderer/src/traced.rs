//! What rays trace through: model instances, acceleration structures, and hit tables.
//!
//! The path tracer and bounce light's probes find their hits through [`TracedScene`].
//!
//! Rays find what they hit one of three ways ([`Tracing`]), by the device:
//!
//! | | Ray queries | Walks, without them |
//! |---|---|---|
//! | A model mesh's level 0 | A BLAS, reading its packed vertices in place (compacted after two frames); skinned meshes use a [`DynamicBlas`] over the frame's skinned vertices | A 4-wide hierarchy of boxes (`Node4`) gg-bvh builds over its triangles, from its [`Source`], with their corners in its leaves' order; each frame poses a skinned mesh's in a copy |
//! | The instances | A TLAS (refit while topology holds, rebuilt when settled) | [`Instance`]s, and gg-bvh's [`Scene`](gg_bvh::Scene): a 4-wide hierarchy over the instances' parts |
//!
//! On a Mac whose GPU traces by hardware, shaders find all but skinned meshes in Metal's structures
//! instead ([`gg_gpu::MetalRays`]), built from the same [`Source`]s, and walk skinned meshes'
//! hierarchies.
//!
//! Each way:
//!
//! - The first frame that traces a mesh builds its BLAS or hierarchy: the raster's own triangles
//!   up close. It is kept until the mesh goes or its buffers change.
//! - The instances are the model instances, the scene's and the frame's draws', each exact copy of
//!   one left out. Beside them sits a table of what hits on each read.
//! - Geometry keys are tracked separately from hit-shading rows. When only material, tint or
//!   emissive fields change, only the hit (and emitter) tables upload, with no TLAS or scene-BVH
//!   rebuild. Pure BLAS compactions and settling rebuilds update acceleration structures without
//!   reporting a geometry change.
//! - Rays test what they find of an instance whose material masks or lets light through
//!   (`TracedInstance::tested`), and take the rest as found. Through ray queries, a mesh's BLAS
//!   meets each triangle once while an instance of it is tested, as shadow rays passing glass and
//!   blends need.
//! - Through ray queries on a device with micromaps, an unskinned mesh that paths are traced
//!   through under a masked material also has a BLAS over opacity micromaps, by which rays skip the
//!   alpha test where its answer is certain, as [`Micromaps`] says.
//! - The emitters, every triangle of the instances that give off light, are in a table written as
//!   they change, with a multi-workgroup chain of compute passes building or refitting an emitter
//!   light tree over them in a frame's graph buffer.
//!
//! A frame gathers the instances again only where what they're gathered from changed since the
//! last gather: the scene's instances, the shaders, the meshes, textures and materials, the
//! floating origin, active skins, or the frame's model draws. Retained scene instances are cached
//! across frames that change only dynamic draws or skins. A frame that doesn't trace costs
//! nothing.
//!
//! [`Tracing`]: crate::Tracing

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher as _};
use std::mem::offset_of;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use bytemuck::{NoUninit, Pod, Zeroable};
use gg_bvh::{Placed, Scene as Parts, Top};
use gg_core::math::{DMat4, DVec3, Mat4, Vec3};
use gg_core::{Error, Result, label};
use gg_gpu::{
    Blas, BufferId, Compute, ComputePipeline, Device, DynamicBlas, Frame, GpuBuffer, Graph,
    GraphTriangles, Opacity, PassId, Tlas, TlasInstance, Triangles,
};
use tracing::{debug, warn};

use crate::mesh::{MeshPass, StagedTable, TracedInstance, TracedMesh};
use crate::packed::HEADER_VERTICES;
use crate::skin::{Bound, Skinning};
use crate::trace::{TracePush, spirv};
use crate::{Draws, PackedVertex, codes, halves};

static OPACITY_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/opacity.spv"));

/// The opacity micromaps' subdivision level, at most: 4^5 micro-triangles a triangle.
///
/// Each triangle's [`Opacity`] is 264 bytes. On Bistro, alpha-test candidates on known
/// micro-triangles were half at level 5, a fifth to a third at 4, and 59% at 6. Matches
/// `MOST_LEVEL` in `shaders/opacity.slang`.
const MICROMAP_LEVEL: u32 = 5;

/// The most bytes of micromaps' [`Opacity`] a frame bakes past its first mesh's: the rest wait.
const MOST_BAKED: u64 = 64 << 20;

/// The most workgroups across a dispatch of `opacity_main` (`shaders/opacity.slang`) and the
/// emitter passes.
///
/// Matches Vulkan's minimum `maxComputeWorkGroupCount`; remaining triangles dispatch along Y.
const MOST_GROUPS: u32 = 65_535;

/// Threads per workgroup in the emitter tree's build passes: `BUILDING` in
/// `shaders/emitter_tree.slang`.
const BUILDING: u32 = 256;

/// Most workgroups in a radix-sort pass: `MAX_SORT_GROUPS` in `shaders/emitter_tree.slang`.
const MAX_SORT_GROUPS: u32 = 256;

/// Per-emitter bytes of the emitters' tree buffer before radix-sort scratch: `parts_of` in
/// `shaders/emitter_tree.slang`.
const TREE_BYTES: u64 = 136;

/// Consecutive in-place refits a [`DynamicBlas`] performs before a full rebuild restores BVH
/// quality.
const MAX_BLAS_UPDATES: u32 = 16;

/// Whether `mesh`, skinned and posed anew in frame `number` after `updates` refits, is rebuilt
/// rather than refitted.
///
/// Meshes take turns by their handles, so characters first seen together don't all rebuild in one
/// frame, every 17th.
fn rebuilds(number: u64, mesh: u32, updates: u32) -> bool {
    let turn = (number + u64::from(mesh)).is_multiple_of(u64::from(MAX_BLAS_UPDATES) + 1);
    turn || updates >= MAX_BLAS_UPDATES
}

/// Consecutive in-place refits a [`Tlas`] performs before a full rebuild restores BVH quality.
const MAX_TLAS_UPDATES: u32 = 16;

/// Bit 31 of a compaction tag's low half distinguishes a micromap BLAS tag from a static mesh
/// handle.
const MICROMAP_TAG_BIT: u32 = 1 << 31;

/// Unfinished transfer submissions past which walked BVH streaming pauses for a frame.
const MAX_UPLOADS_BEHIND: u64 = 2;

/// How long a frame goes on starting builds of meshes' hierarchies, on the render thread.
///
/// A scene's meshes are first traced over as many frames as that takes, so frames keep coming:
/// `gg run` ends a game whose frames stop for 10 s. One build may take longer.
const BUILD_TIME: Duration = Duration::from_millis(50);

/// The most parts a scene opens one instance into.
///
/// Past a few tens, more take nothing off a walk: on Sponza and Bistro, 16 a mesh and 256 walk
/// within a twentieth of each other.
const TOP_PARTS: usize = 32;

/// How many workgroups the centroid, Morton and radix-sort passes dispatch for `count` emitters:
/// `sort_groups` in `shaders/emitter_tree.slang`.
fn sort_groups(count: u32) -> u32 {
    count.div_ceil(BUILDING).clamp(1, MAX_SORT_GROUPS)
}

/// Returns the emitter tree buffer byte size for up to `room` emitters.
///
/// Strictly bounds `parts_of` in `shaders/emitter_tree.slang` for every count in `1..=room.max(1)`.
fn tree_bytes(room: u32) -> u64 {
    let room = room.max(1);
    u64::from(room) * TREE_BYTES + 1024 * (u64::from(sort_groups(room)) + 1)
}

/// Encodes a compaction query tag for static mesh `mesh` at `generation`.
fn static_tag(generation: u32, mesh: u32) -> u64 {
    debug_assert!(mesh & MICROMAP_TAG_BIT == 0);
    (u64::from(generation) << 32) | u64::from(mesh)
}

/// Encodes a compaction query tag for a micromap BLAS with `tag_id` at `generation`.
fn micromap_tag(generation: u32, tag_id: u32) -> u64 {
    (u64::from(generation) << 32) | u64::from(tag_id | MICROMAP_TAG_BIT)
}

/// Advances a non-zero compaction generation counter.
fn next_gen(counter: &mut u32) -> u32 {
    *counter = counter.wrapping_add(1);
    if *counter == 0 {
        *counter = 1;
    }
    *counter
}

/// Advances a 31-bit micromap tag identifier.
fn next_tag_id(counter: &mut u32) -> u32 {
    let id = *counter & !MICROMAP_TAG_BIT;
    *counter = counter.wrapping_add(1) & !MICROMAP_TAG_BIT;
    id
}

/// The most parts a scene of `instances` opens them into.
///
/// Sponza's 103 instances, a mesh a material, each as wide as the building, walk fastest opened
/// into about 1,000 parts: a third fewer steps than unopened. Bistro's 2,906 walk a tenth fewer
/// steps in twice as many parts, and its frames take longer again in eight times as many.
fn most_parts(instances: usize) -> usize {
    (instances * 2).max(1024)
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
    /// In [`Traced::flags`]: rays find the instance's back faces too.
    ///
    /// Matches `TRACED_BOTH_FACES` in `shaders/trace.slang`.
    const BOTH_FACES: u32 = 1;

    /// What hits on `found`, of `mesh`, read, except its emitters, which [`emitting`] gives.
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

/// Returns [`Traced::emitters`] for `found`, pushing its glowing triangles onto `emitters`.
fn emitting(found: &TracedInstance, row: u32, triangles: u32, emitters: &mut Vec<[u32; 2]>) -> u32 {
    if !found.glows {
        return NO_EMITTERS;
    }
    let first = emitters.len() as u32;
    emitters.extend((0..triangles).map(|triangle| [row, triangle]));
    first
}

/// A [`TracedInstance`]'s fields, its floats as bits: equal only for exact copies.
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

/// Per-instance geometry identity that governs TLAS and scene-BVH rebuilds.
///
/// Changes to material, tint or emissive that preserve this key update only the `Traced` and
/// emitter tables without rebuilding acceleration structures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GeometryKey {
    /// Mesh handle.
    mesh: u32,
    /// World transform bits.
    transform: [u32; 16],
    /// Traversal flags (`BOTH_FACES`, `TESTED`, `MICROMAPPED`).
    flags: u32,
    /// Material index when opacity-micromapped, else `u32::MAX`.
    micromap_material: u32,
    /// Underlying BLAS or hierarchy nodes buffer address.
    accel_address: u64,
}

impl GeometryKey {
    const BOTH_FACES: u32 = 1;
    const TESTED: u32 = 2;
    const MICROMAPPED: u32 = 4;

    fn new(found: &TracedInstance, accel_address: u64, uses_micromaps: bool) -> Self {
        let micromapped = uses_micromaps && found.masked && found.tint.w == 1.0;
        let mut flags = 0;
        if found.both_faces {
            flags |= Self::BOTH_FACES;
        }
        if found.tested {
            flags |= Self::TESTED;
        }
        if micromapped {
            flags |= Self::MICROMAPPED;
        }
        Self {
            mesh: found.mesh,
            transform: found.transform.to_cols_array().map(f32::to_bits),
            flags,
            micromap_material: if micromapped {
                found.material
            } else {
                u32::MAX
            },
            accel_address,
        }
    }
}

/// Patches compacted BLAS `(old, new)` addresses in both committed `instances` and `geometry` keys.
///
/// Returns whether any committed instance's BLAS address changed and needs a TLAS sync rebuild.
fn patch_compacted_swaps(
    instances: &mut [TlasInstance],
    geometry: &mut [GeometryKey],
    swaps: &[(u64, u64)],
) -> bool {
    let mut patched = false;
    for instance in instances {
        for &(old, new) in swaps {
            if instance.blas == old {
                instance.blas = new;
                patched = true;
                break;
            }
        }
    }
    for key in geometry {
        for &(old, new) in swaps {
            if key.accel_address == old {
                key.accel_address = new;
                break;
            }
        }
    }
    patched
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
    /// In an instance's [`Placed::bits`]: rays find its back faces too.
    ///
    /// In a part's first word, this matches `BOTH_FACES` in `shaders/trace.slang`.
    const BOTH_FACES: u32 = 1;
    /// In an instance's [`Placed::bits`]: rays test what they find of it.
    ///
    /// Used when its material masks or lets light through. Matches `TESTED` in
    /// `shaders/trace.slang`.
    const TESTED: u32 = 2;
    /// Of a part's first word, its instance's index: `INSTANCE` in `shaders/trace.slang`.
    const ROW: u32 = 0x3FFF_FFFF;
}

/// `OpacityPush` in `shaders/opacity.slang`, field for field, then to its alignment.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct OpacityPush {
    vertices: u64,
    indices: u64,
    frame: u64,
    opacity: u64,
    records: u32,
    material: u32,
    triangles: u32,
    level: u32,
}

const _: () = {
    assert!(size_of::<OpacityPush>() <= 128);
    assert!(size_of::<OpacityPush>() == 48);
    assert!(offset_of!(OpacityPush, vertices) == 0);
    assert!(offset_of!(OpacityPush, indices) == 8);
    assert!(offset_of!(OpacityPush, frame) == 16);
    assert!(offset_of!(OpacityPush, opacity) == 24);
    assert!(offset_of!(OpacityPush, records) == 32);
    assert!(offset_of!(OpacityPush, material) == 36);
    assert!(offset_of!(OpacityPush, triangles) == 40);
    assert!(offset_of!(OpacityPush, level) == 44);
};

/// The 10 compute pipelines building and refitting the multi-workgroup emitter light tree
/// (`shaders/trace.slang`).
pub(crate) struct EmitterPipelines {
    centroids: ComputePipeline,
    morton: ComputePipeline,
    radix_hist: ComputePipeline,
    radix_scan: ComputePipeline,
    radix_scatter: ComputePipeline,
    topology: ComputePipeline,
    partition: ComputePipeline,
    leaves: ComputePipeline,
    subtrees: ComputePipeline,
    trunk: ComputePipeline,
}

impl EmitterPipelines {
    fn new(device: &Arc<Device>, spirv: &[u8]) -> Result<Self> {
        let make = |name, entry| ComputePipeline::new(device, name, spirv, entry);
        Ok(Self {
            centroids: make("path traced emitters centroids", c"emitters_centroids_main")?,
            morton: make("path traced emitters morton", c"emitters_morton_main")?,
            radix_hist: make(
                "path traced emitters radix hist",
                c"emitters_radix_hist_main",
            )?,
            radix_scan: make(
                "path traced emitters radix scan",
                c"emitters_radix_scan_main",
            )?,
            radix_scatter: make(
                "path traced emitters radix scatter",
                c"emitters_radix_scatter_main",
            )?,
            topology: make("path traced emitters topology", c"emitters_topology_main")?,
            partition: make("path traced emitters partition", c"emitters_partition_main")?,
            leaves: make("path traced emitters leaves", c"emitters_leaves_main")?,
            subtrees: make("path traced emitters subtrees", c"emitters_subtrees_main")?,
            trunk: make("path traced emitters trunk", c"emitters_trunk_main")?,
        })
    }
}

/// The 18 compute passes and tree buffer for the emitter light tree in a frame's graph.
#[derive(Clone, Copy)]
struct EmitterPlan {
    tree: BufferId,
    centroids: PassId,
    morton: PassId,
    radix_scan: [PassId; 4],
    radix_scatter: [PassId; 4],
    radix_hist: [PassId; 3],
    topology: PassId,
    partition: PassId,
    leaves: PassId,
    subtrees: PassId,
    trunk: PassId,
}

impl EmitterPlan {
    /// Declares all 18 emitter-tree passes writing `tree` in strict pipeline order, reading `skin`
    /// where shaders read `Traced::vertices` (`centroids`, `morton`, `leaves`).
    fn new(graph: &mut Graph, tree: BufferId, skin: Option<BufferId>) -> Self {
        let add = |graph: &mut Graph, label, reads_skin: bool| {
            let mut pass = graph.compute(label).write_buffer(tree);
            if reads_skin && let Some(skin) = skin {
                pass = pass.read_buffer(skin);
            }
            pass.add()
        };
        let centroids = add(graph, label!("path traced emitters centroids"), true);
        let morton = add(graph, label!("path traced emitters morton"), true);
        let scan_labels = [
            label!("path traced emitters radix scan 0"),
            label!("path traced emitters radix scan 1"),
            label!("path traced emitters radix scan 2"),
            label!("path traced emitters radix scan 3"),
        ];
        let scatter_labels = [
            label!("path traced emitters radix scatter 0"),
            label!("path traced emitters radix scatter 1"),
            label!("path traced emitters radix scatter 2"),
            label!("path traced emitters radix scatter 3"),
        ];
        let hist_labels = [
            label!("path traced emitters radix hist 1"),
            label!("path traced emitters radix hist 2"),
            label!("path traced emitters radix hist 3"),
        ];
        let mut radix_scan = [centroids; 4];
        let mut radix_scatter = [centroids; 4];
        let mut radix_hist = [centroids; 3];
        for p in 0..4 {
            if p > 0 {
                radix_hist[p - 1] = add(graph, hist_labels[p - 1], false);
            }
            radix_scan[p] = add(graph, scan_labels[p], false);
            radix_scatter[p] = add(graph, scatter_labels[p], false);
        }
        let topology = add(graph, label!("path traced emitters topology"), false);
        let partition = add(graph, label!("path traced emitters partition"), false);
        let leaves = add(graph, label!("path traced emitters leaves"), true);
        let subtrees = add(graph, label!("path traced emitters subtrees"), false);
        let trunk = add(graph, label!("path traced emitters trunk"), false);
        Self {
            tree,
            centroids,
            morton,
            radix_scan,
            radix_scatter,
            radix_hist,
            topology,
            partition,
            leaves,
            subtrees,
            trunk,
        }
    }
}

/// Where a static or micromap BLAS sits in its two-frame delayed compaction lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compaction {
    /// Waiting for a frame with spare compaction query slots.
    PendingQuery,
    /// Query recorded in `frame` under `generation`; results arrive two frames later.
    Queried { generation: u32, frame: u64 },
    /// Compacted size received; scheduled for `Build::compact_blas` in this frame's build pass.
    PendingCopy,
    /// Compacted, or compaction could not shrink the BLAS.
    Done,
}

/// Which BLAS entry a queued or in-flight compaction tracks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactionTarget {
    Static(u32),
    Micromap((u32, u32)),
}

/// A compaction copy scheduled for this frame's build pass.
#[derive(Clone, Copy)]
enum PendingCompact {
    Static {
        mesh: u32,
        generation: u32,
        compacted_size: u64,
    },
    Micromap {
        key: (u32, u32),
        generation: u32,
        compacted_size: u64,
    },
}

/// A static mesh's BLAS and compaction state.
struct StaticBlas {
    built_from: u64,
    opaque: bool,
    blas: Blas,
    generation: u32,
    compaction: Compaction,
}

/// A micromap BLAS and compaction state.
struct MicromapBlas {
    built_from: u64,
    blas: Blas,
    generation: u32,
    tag_id: u32,
    compaction: Compaction,
}

/// BLASes over opacity micromaps for masked unskinned instances on devices that support micromaps.
///
/// Rays skip the alpha test where the micromap's answer is certain. `shaders/opacity.slang` says
/// how they're baked.
///
/// - A frame that traces paths through such an instance queues its mesh and material, if it
///   uploaded nothing. Probes' and reflections' rays are too few to win a bake back.
/// - The next bakes up to [`MOST_BAKED`] of them, and builds a micromap and BLAS of each.
/// - The one after traces the new BLASes, which start tracing over.
///
/// Any upload that changed what's drawn drops them all, queued and planned too: the meshes,
/// textures or materials they read may have changed.
struct Micromaps {
    pipeline: ComputePipeline,
    /// [`MICROMAP_LEVEL`], or the device's most if less.
    level: u32,
    /// The meshes' [`changes`](MeshPass::changes) the rest were found at.
    changes: u64,
    /// By mesh and material: the baked BLAS and its compaction state.
    built: HashMap<(u32, u32), MicromapBlas>,
    /// Maps active 31-bit compaction tag IDs back to `(mesh, material)` keys in `built`.
    tag_keys: HashMap<u32, (u32, u32)>,
    next_tag_id: u32,
    /// Set when the last recorded frame installed new micromap BLASes, forcing a gather next frame.
    just_built: bool,
    /// Set when a masked instance skipped queuing, in a frame that uploaded or traced no paths.
    needs_queue: bool,
    /// Candidate `needs_queue` discovered during the current gather, committed on success.
    next_needs_queue: bool,
    /// By mesh and material: found since the last frame planned its bakes, in order.
    queued: Vec<(u32, u32)>,
    /// Candidates discovered during the current gather, merged into `queued` on commit.
    next_queued: Vec<(u32, u32)>,
    /// What the next frame bakes, as the last committed gather planned it.
    planned: Vec<Bake>,
    /// What the current frame's record pass bakes, promoted from `planned` on commit.
    baking: Vec<Bake>,
}

/// A mesh and material a frame bakes, with its triangle count and opacity buffer offset.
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
            tag_keys: HashMap::new(),
            next_tag_id: 0,
            just_built: false,
            needs_queue: false,
            next_needs_queue: false,
            queued: Vec::new(),
            next_queued: Vec::new(),
            planned: Vec::new(),
            baking: Vec::new(),
        })
    }
}

/// A skinned mesh's dynamic BLAS and the joint pose it currently holds.
struct SkinnedBlas {
    source_addr: u64,
    blas: DynamicBlas,
    updates: u32,
    last_joints: Vec<Mat4>,
    was_skinned: bool,
}

/// Per-frame deduplication state for skinned meshes during [`Queried::gather`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum SkinnedState {
    Unseen,
    /// Initial [`DynamicBlas`] build is scheduled this frame; instances wait until the next frame.
    Building,
    /// Existing [`DynamicBlas`] was checked and is ready for tracing this frame.
    Ready,
}

/// What a frame's build pass records for one skinned mesh.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SkinnedWork {
    Build,
    Update,
    Rebuild,
}

/// A skinned mesh's dynamic BLAS work scheduled for this frame's build pass.
struct SkinnedTask {
    mesh: u32,
    offset: u64,
    vertex_count: u32,
    triangles: u32,
    opaque: bool,
    source_addr: u64,
    work: SkinnedWork,
    /// Staged joint range in `Queried::staged_joints` for pose-updating tasks, or `None` for
    /// settling rebuilds.
    joints: Option<Range<usize>>,
}

/// What this frame's build pass records for the TLAS.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TlasAction {
    None,
    Build,
    Update,
}

/// A model mesh's level 0 as its hierarchy is built from.
///
/// Where the renderer traces without ray queries, the mesh pass keeps one for each model mesh until
/// Metal takes its triangles, or its hierarchy is copied. It holds 6 bytes a vertex and 12 a
/// triangle.
pub(crate) struct Source {
    /// Each vertex's position, in counts.
    positions: Vec<[u16; 3]>,
    /// Level 0's indices.
    indices: Vec<u32>,
    /// A hash of both, of a skinned mesh. Each character of a model draws its own copy of the model's
    /// mesh, and the copies share a hierarchy.
    copied: Option<u64>,
}

impl Source {
    /// Extracts positions and indices for `count` vertices of a model mesh's level 0, `skinned` or not.
    ///
    /// `vertices` starts with the mesh's header, and `indices` holds level 0's indices.
    ///
    /// # Panics
    ///
    /// - If `vertices` holds fewer than `count` vertices past the header.
    pub(crate) fn new(vertices: &[u8], count: u32, indices: &[u32], skinned: bool) -> Self {
        let stride = size_of::<PackedVertex>();
        let packed = &vertices[HEADER_VERTICES * stride..][..count as usize * stride];
        let (packed, _) = packed.as_chunks::<{ size_of::<PackedVertex>() }>();
        // A vertex's position is its first three 16-bit counts, as the GPU reads them.
        let position = |vertex: &[u8; size_of::<PackedVertex>()]| {
            [0, 2, 4].map(|at| u16::from_le_bytes([vertex[at], vertex[at + 1]]))
        };
        let positions: Vec<_> = packed.iter().map(position).collect();
        let copied = skinned.then(|| {
            let mut hasher = DefaultHasher::new();
            hasher.write(bytemuck::cast_slice(&positions));
            hasher.write(bytemuck::cast_slice(indices));
            hasher.finish()
        });
        Self {
            positions,
            indices: indices.to_vec(),
            copied,
        }
    }
}

/// Builds mesh `index`'s CPU BVH from `source` and logs its size and build time.
fn build_mesh(index: u32, source: &Source) -> gg_bvh::Mesh {
    let began = Instant::now();
    let mesh = gg_bvh::triangles(&source.positions, &source.indices);
    let nodes = size_of_val(mesh.nodes.as_slice()) as u64;
    let triangles = size_of_val(mesh.triangles.as_slice()) as u64;
    debug!(
        code = codes::RENDERER_MESH_HIERARCHY.as_str(),
        mesh = index,
        triangles = mesh.triangles.len(),
        bytes = nodes + triangles,
        ms = gg_core::log::millis(began.elapsed()),
        "Mesh's hierarchy built"
    );
    mesh
}

/// A mesh's 4-wide hierarchy on the GPU.
struct Hierarchy {
    /// The address of the vertices it was built from.
    built_from: u64,
    /// `Node4`s (`[u32; 16]`) and `MeshTriangle`s in `shaders/trace.slang`, which copies of a mesh share
    /// once they're copied.
    nodes: Arc<GpuBuffer>,
    triangles: Arc<GpuBuffer>,
    /// [`Source::copied`].
    of: Option<u64>,
    /// What frames have yet to copy into them.
    copying: Option<gg_bvh::Mesh>,
    /// Whether shaders may read both buffers.
    copied: bool,
    /// Whether the CPU [`Source`] in [`MeshPass`] has already been released.
    source_dropped: bool,
    /// Where each level of a skinned mesh's nodes starts, and where the last ends; else empty.
    levels: Vec<u32>,
    /// What a scene opens its instances by.
    top: Top,
}

impl Hierarchy {
    /// Allocates GPU buffers for `mesh`, built from vertices at `built_from`. `of` is its source's
    /// [`Source::copied`]. Of a skinned mesh, which has one, a scene knows only that its triangles stay
    /// on its grid.
    fn from_mesh(
        device: &Arc<Device>,
        built_from: u64,
        mut mesh: gg_bvh::Mesh,
        of: Option<u64>,
    ) -> Result<Self> {
        let nodes = size_of_val(mesh.nodes.as_slice()) as u64;
        let triangles = size_of_val(mesh.triangles.as_slice()) as u64;
        let (top, levels) = if of.is_some() {
            (Top::whole(), mesh.by_level())
        } else {
            (mesh.top(TOP_PARTS), Vec::new())
        };
        Ok(Self {
            built_from,
            nodes: Arc::new(GpuBuffer::new(device, nodes, "traced mesh's nodes")?),
            triangles: Arc::new(GpuBuffer::new(
                device,
                triangles,
                "traced mesh's triangles",
            )?),
            of,
            top,
            copying: Some(mesh),
            copied: false,
            source_dropped: false,
            levels,
        })
    }

    /// This one, whose bytes are copied, for another copy of its mesh, whose vertices are at
    /// `built_from`.
    fn shared(&self, built_from: u64) -> Self {
        debug_assert!(self.copied, "shaders may read it");
        Self {
            built_from,
            nodes: self.nodes.clone(),
            triangles: self.triangles.clone(),
            of: self.of,
            copying: None,
            // The frame that shares it was planned without it, so it's ready from the next.
            copied: false,
            source_dropped: false,
            levels: self.levels.clone(),
            top: self.top.clone(),
        }
    }

    /// Streams remaining hierarchy bytes within `budget`, returning whether shaders may read it.
    ///
    /// Copies at most `budget - *spent` bytes, except when `*spent == 0` and not `throttled`, so a
    /// mesh larger than `budget` still makes progress every frame. Through a transfer queue,
    /// readiness arrives a frame or more after the final copy.
    fn ready(
        &mut self,
        frame: &mut Frame<'_>,
        budget: u64,
        throttled: bool,
        spent: &mut u64,
    ) -> Result<bool> {
        if self.copied {
            return Ok(true);
        }
        let own = Arc::get_mut(&mut self.nodes).zip(Arc::get_mut(&mut self.triangles));
        let Some((nodes, triangles)) = own else {
            // Shared, so another has copied them.
            self.copied = true;
            return Ok(true);
        };
        // Kept until every part is copied, so a copy that fails or hits budget retries cleanly.
        if let Some(mesh) = &self.copying {
            if throttled {
                return Ok(false);
            }
            let parts: [(&mut GpuBuffer, &[u8]); 2] = [
                (&mut *nodes, bytemuck::cast_slice(&mesh.nodes)),
                (&mut *triangles, bytemuck::cast_slice(&mesh.triangles)),
            ];
            let mut done = true;
            for (buffer, bytes) in parts {
                let total = bytes.len() as u64;
                while buffer.streamed() < total {
                    let remaining = budget.saturating_sub(*spent);
                    if *spent > 0 && remaining == 0 {
                        done = false;
                        break;
                    }
                    let part = frame.stream_buffer(buffer, bytes, remaining)?;
                    *spent = spent.saturating_add(part);
                    if *spent >= budget && buffer.streamed() < total {
                        done = false;
                        break;
                    }
                }
                if !done {
                    break;
                }
            }
            if !done {
                return Ok(false);
            }
            self.copying = None;
        }
        self.copied = frame.finish_buffer(nodes)? && frame.finish_buffer(triangles)?;
        Ok(self.copied)
    }
}

/// Inputs to [`Queried::gather`].
struct GatherInputs<'a> {
    meshes: &'a MeshPass,
    skinning: &'a Skinning,
    skin_buffer: Option<BufferId>,
    draws: &'a Draws,
    /// Whether instances may queue micromaps.
    bakes: bool,
    found: &'a [TracedInstance],
}

/// What [`Queried::gather`] found beyond the instance lists.
struct GatherOutcome {
    /// True if an instance was omitted while its initial [`DynamicBlas`] builds or swaps.
    waiting: bool,
    /// True if any skinned mesh's pose or skinning state changed (restarts accumulation).
    skinned_pose_changed: bool,
    /// True if a skinned [`DynamicBlas`] settled with a rebuild (rebuilds TLAS without restarting).
    settling_tlas: bool,
    /// True if this gather traced or scheduled any actively skinned mesh.
    has_active_skinned: bool,
}

/// Whether an acceleration-structure or hierarchy allocation failed for want of GPU memory.
fn out_of_memory(error: &Error) -> bool {
    error.code() == gg_gpu::codes::GPU_OUT_OF_MEMORY
}

/// Logs `renderer.streaming_paused` once per mid-frame ray-tracing OOM pause episode.
fn warn_streaming_paused(warned: &mut bool, work: &str, error: &Error) {
    if !*warned {
        warn!(
            code = codes::RENDERER_STREAMING_PAUSED.as_str(),
            work,
            "Ray-tracing {work} paused for want of GPU memory: {error:#}; existing stand-ins \
             stay until room frees"
        );
        *warned = true;
    }
}

/// What rays find hits in through ray queries.
struct Queried {
    tlas: Tlas,
    /// By mesh handle: the static BLAS and its compaction state.
    blases: Vec<Option<StaticBlas>>,
    /// By mesh handle: whether rays test what they find of an instance of it, this frame.
    tested: Vec<bool>,
    micromaps: Option<Micromaps>,
    /// The TLAS's instances as last committed, and the next frame's candidates.
    instances: Vec<TlasInstance>,
    next: Vec<TlasInstance>,
    /// Their table with transactional staging and shrink window.
    table: StagedTable,
    /// What this frame's build pass records for `tlas`, and consecutive refits since a full build.
    tlas_action: TlasAction,
    tlas_updates: u32,
    /// Latched by [`TracedScene::invalidated`] so floating-origin rebases force a full TLAS build.
    force_tlas_build: bool,
    /// Latched when compaction swaps patched committed BLAS addresses and `table` + `tlas` still
    /// need a sync upload and rebuild.
    pending_compaction_sync: bool,
    /// Monotonic generation for compaction tags.
    compaction_gen: u32,
    /// BLASes waiting for a frame with compaction query slots.
    compaction_queue: Vec<CompactionTarget>,
    /// BLASes with in-flight compaction queries (used to self-heal across skipped frames).
    compaction_in_flight: Vec<CompactionTarget>,
    /// Compaction copies scheduled for this frame's build pass.
    pending_compacts: Vec<PendingCompact>,
    /// `(old_address, new_address)` pairs from compactions recorded in the previous frame, patched
    /// into `instances` and `geometry` at the start of the next frame without restarting samples.
    compacted_swaps: Vec<(u64, u64)>,
    /// By mesh handle: skinned meshes' dynamic BLASes.
    skinned_blases: Vec<Option<SkinnedBlas>>,
    /// Per-gather deduplication state indexed by mesh handle.
    skinned_state: Vec<SkinnedState>,
    /// Skinned dynamic BLAS builds, updates and rebuilds scheduled for this frame's build pass.
    skinned_work: Vec<SkinnedTask>,
    /// Flat staging buffer for pose-updating `SkinnedTask` joint arrays.
    staged_joints: Vec<Mat4>,
    /// Skinned mesh handles that fell back to unskinned tracing this gather, cleared on commit.
    unskinned_meshes: Vec<u32>,
    /// Whether the previous committed gather traced or built any actively skinned mesh.
    has_active_skinned: bool,
}

impl Queried {
    /// Patches BLAS addresses compacted in the previous frame into `instances` and `geometry`.
    ///
    /// Returns whether any live instance's address changed and needs a TLAS sync rebuild.
    fn apply_compacted_swaps(&mut self, geometry: &mut [GeometryKey]) -> bool {
        if self.compacted_swaps.is_empty() {
            return false;
        }
        let patched = patch_compacted_swaps(&mut self.instances, geometry, &self.compacted_swaps);
        self.compacted_swaps.clear();
        patched
    }

    /// Consumes compacted BLAS sizes ready from two frames ago and self-heals timed-out queries.
    fn poll_compactions(&mut self, frame: &Frame<'_>) {
        // Recover entries if a prior frame prepared compactions without finishing `record`.
        for compact in self.pending_compacts.drain(..) {
            match compact {
                PendingCompact::Static {
                    mesh, generation, ..
                } => {
                    if let Some(Some(entry)) = self.blases.get_mut(mesh as usize)
                        && entry.generation == generation
                        && entry.compaction == Compaction::PendingCopy
                    {
                        entry.compaction = Compaction::PendingQuery;
                        self.compaction_queue.push(CompactionTarget::Static(mesh));
                    }
                }
                PendingCompact::Micromap {
                    key, generation, ..
                } => {
                    if let Some(micromaps) = &mut self.micromaps
                        && let Some(entry) = micromaps.built.get_mut(&key)
                        && entry.generation == generation
                        && entry.compaction == Compaction::PendingCopy
                    {
                        entry.compaction = Compaction::PendingQuery;
                        self.compaction_queue.push(CompactionTarget::Micromap(key));
                    }
                }
            }
        }
        for &(tag, compacted_size) in frame.compacted_sizes() {
            let generation = (tag >> 32) as u32;
            let low = tag as u32;
            if low & MICROMAP_TAG_BIT == 0 {
                if let Some(Some(entry)) = self.blases.get_mut(low as usize)
                    && matches!(
                        entry.compaction,
                        Compaction::Queried { generation: g, .. } if g == generation
                    )
                {
                    if compacted_size == 0 || compacted_size >= entry.blas.size() {
                        entry.compaction = Compaction::Done;
                    } else {
                        entry.compaction = Compaction::PendingCopy;
                        self.pending_compacts.push(PendingCompact::Static {
                            mesh: low,
                            generation,
                            compacted_size,
                        });
                    }
                }
            } else if let Some(micromaps) = &mut self.micromaps {
                let tag_id = low & !MICROMAP_TAG_BIT;
                if let Some(&key) = micromaps.tag_keys.get(&tag_id)
                    && let Some(entry) = micromaps.built.get_mut(&key)
                    && matches!(
                        entry.compaction,
                        Compaction::Queried { generation: g, .. } if g == generation
                    )
                {
                    if compacted_size == 0 || compacted_size >= entry.blas.size() {
                        entry.compaction = Compaction::Done;
                        micromaps.tag_keys.remove(&tag_id);
                    } else {
                        entry.compaction = Compaction::PendingCopy;
                        self.pending_compacts.push(PendingCompact::Micromap {
                            key,
                            generation,
                            compacted_size,
                        });
                    }
                }
            }
        }
        if !self.compaction_in_flight.is_empty() {
            let frame_number = frame.number();
            let blases = &mut self.blases;
            let micromaps = &mut self.micromaps;
            let queue = &mut self.compaction_queue;
            self.compaction_in_flight.retain(|&target| {
                let compaction = match target {
                    CompactionTarget::Static(mesh) => blases
                        .get_mut(mesh as usize)
                        .and_then(Option::as_mut)
                        .map(|entry| &mut entry.compaction),
                    CompactionTarget::Micromap(key) => micromaps
                        .as_mut()
                        .and_then(|m| m.built.get_mut(&key))
                        .map(|entry| &mut entry.compaction),
                };
                let Some(compaction) = compaction else {
                    return false;
                };
                match *compaction {
                    Compaction::Queried { frame, .. } => {
                        if frame_number > frame.saturating_add(2) {
                            *compaction = Compaction::PendingQuery;
                            queue.push(target);
                            false
                        } else {
                            true
                        }
                    }
                    Compaction::PendingQuery | Compaction::PendingCopy | Compaction::Done => false,
                }
            });
        }
    }

    /// Submits queued compacted-size queries before passes begin, stopping if the frame reaches
    /// `MAX_COMPACTION_QUERIES`.
    fn submit_compaction_queries(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        if self.compaction_queue.is_empty() {
            return Ok(());
        }
        let frame_number = frame.number();
        while let Some(&target) = self.compaction_queue.first() {
            let queued = match target {
                CompactionTarget::Static(mesh) => {
                    if let Some(Some(entry)) = self.blases.get_mut(mesh as usize)
                        && entry.compaction == Compaction::PendingQuery
                    {
                        let tag = static_tag(entry.generation, mesh);
                        if frame.query_compacted_size(&entry.blas, tag)? {
                            entry.compaction = Compaction::Queried {
                                generation: entry.generation,
                                frame: frame_number,
                            };
                            self.compaction_in_flight.push(target);
                            Some(true)
                        } else {
                            Some(false)
                        }
                    } else {
                        None
                    }
                }
                CompactionTarget::Micromap(key) => {
                    if let Some(micromaps) = &mut self.micromaps
                        && let Some(entry) = micromaps.built.get_mut(&key)
                        && entry.compaction == Compaction::PendingQuery
                    {
                        let tag = micromap_tag(entry.generation, entry.tag_id);
                        if frame.query_compacted_size(&entry.blas, tag)? {
                            entry.compaction = Compaction::Queried {
                                generation: entry.generation,
                                frame: frame_number,
                            };
                            self.compaction_in_flight.push(target);
                            Some(true)
                        } else {
                            Some(false)
                        }
                    } else {
                        None
                    }
                }
            };
            match queued {
                Some(true) | None => {
                    self.compaction_queue.swap_remove(0);
                }
                Some(false) => break,
            }
        }
        Ok(())
    }

    /// Gathers candidate TLAS instances, hit rows, geometry keys, and emitters.
    ///
    /// Builds static BLASes for newly drawn meshes or meshes whose testing flag changed, schedules
    /// dynamic BLAS builds/updates/rebuilds for posed skinned meshes without mutating committed
    /// pose history until `record_accel_build`, and records newly discovered micromap candidates
    /// without mutating committed micromap state.
    fn gather(
        &mut self,
        frame: &mut Frame<'_>,
        inputs: &GatherInputs<'_>,
        traced: &mut Vec<Traced>,
        geometry: &mut Vec<GeometryKey>,
        emitters: &mut Vec<[u32; 2]>,
        warned: &mut bool,
    ) -> Result<GatherOutcome> {
        let _zone = gg_core::zone!("traced queried gather");
        let GatherInputs {
            meshes,
            skinning,
            skin_buffer,
            draws,
            bakes,
            found,
        } = *inputs;
        // A mesh gone or streamed anew has another BLAS made when next traced.
        for (index, held) in self.blases.iter_mut().enumerate() {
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
        for (index, held) in self.skinned_blases.iter_mut().enumerate() {
            let address = meshes
                .traced_mesh(index as u32)
                .filter(|mesh| mesh.skinned)
                .map(|mesh| mesh.vertices.address());
            if held
                .as_ref()
                .is_some_and(|built| Some(built.source_addr) != address)
            {
                *held = None;
            }
        }
        if let Some(micromaps) = &mut self.micromaps {
            micromaps.next_queued.clear();
            micromaps.next_needs_queue = false;
            if micromaps.changes != meshes.changes() {
                micromaps.changes = meshes.changes();
                micromaps.built.clear();
                micromaps.tag_keys.clear();
                micromaps.queued.clear();
                micromaps.planned.clear();
                micromaps.baking.clear();
                micromaps.just_built = false;
                micromaps.needs_queue = false;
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
        let uses_micromaps = self.micromaps.is_some();
        self.next.clear();
        self.skinned_work.clear();
        self.staged_joints.clear();
        self.unskinned_meshes.clear();
        self.skinned_state.fill(SkinnedState::Unseen);
        let skin_base = skin_buffer.map(|buffer| frame.address(buffer));
        let mut waiting = false;
        let mut skinned_pose_changed = false;
        let mut settling_tlas = false;
        let mut has_active_skinned = false;
        for found in found {
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            if mesh.triangles == 0 || mesh.positions.count == 0 {
                continue;
            }
            let index = found.mesh as usize;
            // A mesh is opaque unless rays test an instance of it, whose triangles they then meet
            // each once (`NO_DUPLICATE_ANY_HIT`). Opaque, Bistro's paths took 2.5% less time.
            let opaque = !self.tested.get(index).is_some_and(|&tested| tested);
            let faces = if found.both_faces {
                TlasInstance::BOTH_FACES
            } else {
                0
            };
            // Rays test what they find of a tested instance (`covers`, `passed`). They take the rest
            // as found, even where another instance made their mesh's BLAS non-opaque.
            let instance_opaque = if found.tested {
                0
            } else {
                TlasInstance::OPAQUE
            };
            if mesh.skinned
                && let Some(base) = skin_base
                && let Some((planned_source, offset, vertex_count, joints_range)) =
                    skinning.planned_skin(found.mesh)
                && vertex_count > 0
            {
                let source_addr = mesh.vertices.address();
                // A mesh replacement can finish streaming between `Skinning::plan` and
                // `TracedScene::gather`; skip this transition frame rather than mixing the old
                // mesh's skinned vertices with the new mesh's indices.
                if planned_source != source_addr || vertex_count != mesh.positions.count {
                    waiting = true;
                    continue;
                }
                has_active_skinned = true;
                if self.skinned_blases.len() <= index {
                    self.skinned_blases.resize_with(index + 1, || None);
                }
                if self.skinned_state.len() <= index {
                    self.skinned_state.resize(index + 1, SkinnedState::Unseen);
                }
                match self.skinned_state[index] {
                    SkinnedState::Building => {
                        waiting = true;
                        continue;
                    }
                    SkinnedState::Ready => {}
                    SkinnedState::Unseen => {
                        let joints = &draws.joints[joints_range];
                        let matches_existing =
                            self.skinned_blases[index].as_ref().is_some_and(|entry| {
                                entry.source_addr == source_addr
                                    && entry.blas.opaque() == opaque
                                    && entry.blas.vertices() == vertex_count
                                    && entry.blas.triangles() == mesh.triangles
                            });
                        if !matches_existing {
                            let start = self.staged_joints.len();
                            self.staged_joints.extend_from_slice(joints);
                            let end = self.staged_joints.len();
                            self.skinned_work.push(SkinnedTask {
                                mesh: found.mesh,
                                offset,
                                vertex_count,
                                triangles: mesh.triangles,
                                opaque,
                                source_addr,
                                work: SkinnedWork::Build,
                                joints: Some(start..end),
                            });
                            self.skinned_state[index] = SkinnedState::Building;
                            waiting = true;
                            continue;
                        }
                        let Some(entry) = self.skinned_blases[index].as_ref() else {
                            unreachable!("matched dynamic BLAS exists");
                        };
                        let pose_changed = bytemuck::cast_slice::<Mat4, u32>(joints)
                            != bytemuck::cast_slice::<Mat4, u32>(&entry.last_joints)
                            || !entry.was_skinned;
                        if pose_changed {
                            skinned_pose_changed = true;
                            let start = self.staged_joints.len();
                            self.staged_joints.extend_from_slice(joints);
                            let end = self.staged_joints.len();
                            let work = if rebuilds(frame.number(), found.mesh, entry.updates) {
                                SkinnedWork::Rebuild
                            } else {
                                SkinnedWork::Update
                            };
                            self.skinned_work.push(SkinnedTask {
                                mesh: found.mesh,
                                offset,
                                vertex_count,
                                triangles: mesh.triangles,
                                opaque,
                                source_addr,
                                work,
                                joints: Some(start..end),
                            });
                        } else if entry.updates > 0 {
                            settling_tlas = true;
                            self.skinned_work.push(SkinnedTask {
                                mesh: found.mesh,
                                offset,
                                vertex_count,
                                triangles: mesh.triangles,
                                opaque,
                                source_addr,
                                work: SkinnedWork::Rebuild,
                                joints: None,
                            });
                        }
                        self.skinned_state[index] = SkinnedState::Ready;
                    }
                }
                let Some(entry) = self.skinned_blases[index].as_ref() else {
                    unreachable!("ready dynamic BLAS exists");
                };
                let row = traced.len() as u32;
                let hits = Traced {
                    vertices: halves(base + offset),
                    emitters: emitting(found, row, mesh.triangles, emitters),
                    ..Traced::new(found, &mesh)
                };
                let blas_address = entry.blas.address();
                self.next.push(TlasInstance {
                    transform: hits.world_from_unorm,
                    index_and_mask: row | 0xFF << 24,
                    offset_and_flags: faces | instance_opaque,
                    blas: blas_address,
                });
                geometry.push(GeometryKey::new(found, blas_address, false));
                traced.push(hits);
                continue;
            }
            if mesh.skinned
                && self
                    .skinned_blases
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_some_and(|entry| entry.was_skinned)
            {
                skinned_pose_changed = true;
                self.unskinned_meshes.push(found.mesh);
            }
            if self.blases.len() <= index {
                self.blases.resize_with(index + 1, || None);
            }
            if self.blases[index]
                .as_ref()
                .is_none_or(|built| built.opaque != opaque)
            {
                let blas = match frame.build_blas(&triangles_of(&mesh, opaque), "traced mesh") {
                    Ok(blas) => {
                        *warned = false;
                        blas
                    }
                    Err(error) if out_of_memory(&error) => {
                        warn_streaming_paused(warned, "BLAS build", &error);
                        waiting = true;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let generation = next_gen(&mut self.compaction_gen);
                self.blases[index] = Some(StaticBlas {
                    built_from: mesh.vertices.address(),
                    opaque,
                    blas,
                    generation,
                    compaction: Compaction::PendingQuery,
                });
                self.compaction_queue
                    .push(CompactionTarget::Static(found.mesh));
            }
            let Some(plain) = self.blases[index].as_ref().map(|entry| &entry.blas) else {
                unreachable!("BLAS built or validated above");
            };
            let mut blas = plain;
            // A micromap is baked for an unskinned mesh's material alpha alone: an instance whose
            // tint changes its alpha is tested by its own, in full.
            let micromapped = !mesh.skinned && found.masked && found.tint.w == 1.0;
            if let (Some(micromaps), true) = (&mut self.micromaps, micromapped) {
                let key = (found.mesh, found.material);
                match micromaps.built.get(&key) {
                    Some(over) if over.built_from == mesh.vertices.address() => blas = &over.blas,
                    _ => {
                        let planned = |bake: &Bake| (bake.mesh, bake.material) == key;
                        let pending = micromaps.queued.contains(&key)
                            || micromaps.next_queued.contains(&key)
                            || micromaps.planned.iter().any(planned)
                            || micromaps.baking.iter().any(planned);
                        if !pending {
                            if bakes {
                                micromaps.next_queued.push(key);
                            } else {
                                micromaps.next_needs_queue = true;
                            }
                        }
                    }
                }
            }
            let row = traced.len() as u32;
            let hits = Traced {
                emitters: emitting(found, row, mesh.triangles, emitters),
                ..Traced::new(found, &mesh)
            };
            let blas_address = blas.address();
            // Its BLAS holds the counts read as UNORM (`Triangles`).
            self.next.push(TlasInstance {
                transform: hits.world_from_unorm,
                index_and_mask: row | 0xFF << 24,
                offset_and_flags: faces | instance_opaque,
                blas: blas_address,
            });
            geometry.push(GeometryKey::new(
                found,
                blas_address,
                uses_micromaps && !mesh.skinned,
            ));
            traced.push(hits);
        }
        Ok(GatherOutcome {
            waiting,
            skinned_pose_changed,
            settling_tlas,
            has_active_skinned,
        })
    }

    fn instances_changed(&self) -> bool {
        bytemuck::cast_slice::<TlasInstance, u8>(&self.next)
            != bytemuck::cast_slice::<TlasInstance, u8>(&self.instances)
    }

    fn micromaps_active(&self, mesh_changes: u64, bakes: bool) -> bool {
        self.micromaps.as_ref().is_some_and(|m| {
            m.changes != mesh_changes
                || m.just_built
                || (m.needs_queue && bakes)
                || !m.planned.is_empty()
                || !m.queued.is_empty()
                || !m.baking.is_empty()
        })
    }

    fn needs_initial_write(&self) -> bool {
        !self.table.is_active() || self.tlas.address() == 0
    }

    fn has_staged_tables(&self) -> bool {
        self.table.has_staged()
    }

    fn tick_tables(&mut self) {
        self.table.commit(self.instances.len().max(1));
    }

    /// Uploads candidate instances without swapping committed host state.
    ///
    /// The TLAS build or refit executes later inside the frame's `"build accel"` pass.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        let table = &mut self.table;
        write_table(device, frame, table, &self.next, "traced instances")?;
        Ok(())
    }

    /// Commits candidate instances after all fallible GPU writes succeed.
    fn commit_write(&mut self) {
        std::mem::swap(&mut self.instances, &mut self.next);
    }

    /// Clears `was_skinned` on skinned meshes that fell back to unskinned tracing this gather.
    fn commit_unskinned(&mut self) {
        for mesh in self.unskinned_meshes.drain(..) {
            if let Some(Some(entry)) = self.skinned_blases.get_mut(mesh as usize) {
                entry.was_skinned = false;
            }
        }
    }

    /// Commits queued and planned micromaps, returning whether further micromap work remains.
    fn commit_micromaps(&mut self, meshes: &MeshPass) -> bool {
        let Some(micromaps) = &mut self.micromaps else {
            return false;
        };
        // Re-queue any bakes promoted for a prior frame that never reached `record_accel_build`.
        for bake in micromaps.baking.drain(..) {
            let key = (bake.mesh, bake.material);
            if !micromaps.built.contains_key(&key) && !micromaps.queued.contains(&key) {
                micromaps.queued.push(key);
            }
        }
        micromaps.queued.append(&mut micromaps.next_queued);
        std::mem::swap(&mut micromaps.baking, &mut micromaps.planned);
        micromaps.planned.clear();
        plan_bakes(micromaps, meshes);
        micromaps.just_built = false;
        micromaps.needs_queue = micromaps.next_needs_queue;
        !(micromaps.queued.is_empty()
            && micromaps.planned.is_empty()
            && micromaps.baking.is_empty())
    }
}

/// What a Mac's hardware finds hits in ([`Device::metal_rays`]): each mesh that no pose moves.
#[cfg(target_os = "macos")]
struct Metal {
    rays: gg_gpu::MetalRays,
    /// By mesh handle, the address of the vertices whose triangles it took.
    meshes: Vec<Option<u64>>,
    /// Whether the last build failed, so that rays find nothing until one doesn't.
    failed: bool,
}

#[cfg(target_os = "macos")]
impl Metal {
    /// Notes that a build failed by `error`, warning of the first in a row.
    fn fails(&mut self, error: &Error) {
        if !self.failed {
            warn!(code = error.code().as_str(), %error,
                "What rays hit can't be built, so rays miss it until it can");
        }
        self.failed = true;
    }
}

/// What rays find hits in without ray queries: 4-wide hierarchies that shaders walk, and on some
/// Macs, structures of Metal's for all but skinned meshes.
struct Walked {
    /// By mesh handle.
    hierarchies: Vec<Option<Hierarchy>>,
    /// The instances as last committed, and the next frame's candidates.
    instances: Vec<Instance>,
    next: Vec<Instance>,
    /// Each candidate instance's mesh, [`Placed::bits`] and transform from counts to world.
    placed: Vec<(u32, u32, DMat4)>,
    /// The 4-wide hierarchy over the instances as last written.
    scene: Parts,
    /// The instances' table, the scene's nodes' and its parts', with transactional staging and
    /// shrink windows.
    instance_table: StagedTable,
    node_table: StagedTable,
    part_table: StagedTable,
    /// The rows of `placed` that rays walk: all of them, or skinned meshes' where the rest are
    /// Metal's.
    rows: Vec<u32>,
    #[cfg(target_os = "macos")]
    metal: Option<Metal>,
    /// Scratch list of unique unbuilt meshes `(mesh_index, vertices_address)` for the frame.
    to_build: Vec<(u32, u64)>,
    /// Per-mesh deduplication bitmap for `to_build`, reused across frames.
    queued_build: Vec<bool>,
}

impl Walked {
    /// Gathers candidate walked instances, hit rows, geometry keys, and emitters.
    ///
    /// Builds missing mesh hierarchies within [`BUILD_TIME`] (in parallel when more than one mesh
    /// needs building), streams them within the upload budget, and releases each mesh's [`Source`]
    /// only after its hierarchy is created and fully uploaded. A mesh that `skinning` moves is found
    /// by the hierarchy the frame poses in `skin_buffer`, from the frame after it's uploaded.
    /// `posed` gets the joints of those meshes. Returns whether any instance was omitted while waiting
    /// for its hierarchy.
    #[expect(
        clippy::too_many_arguments,
        reason = "gather writes into caller-owned reusable scratch vectors"
    )]
    fn gather(
        &mut self,
        device: &Arc<Device>,
        frame: &mut Frame<'_>,
        meshes: &mut MeshPass,
        skinning: &Skinning,
        skin_buffer: Option<BufferId>,
        draws: &Draws,
        found: &[TracedInstance],
        traced: &mut Vec<Traced>,
        geometry: &mut Vec<GeometryKey>,
        emitters: &mut Vec<[u32; 2]>,
        posed: &mut Vec<Mat4>,
        warned: &mut bool,
    ) -> Result<bool> {
        let _zone = gg_core::zone!("traced walked gather");
        #[cfg(target_os = "macos")]
        let left = self.take_triangles(meshes, found, warned);
        #[cfg(not(target_os = "macos"))]
        let left = false;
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
        // Collect unique unbuilt meshes that still have their CPU source.
        self.to_build.clear();
        let drawn = |mesh| found.iter().any(|found| found.mesh as usize == mesh);
        for found in found {
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            if mesh.triangles == 0 || mesh.positions.count == 0 {
                continue;
            }
            let index = found.mesh as usize;
            #[cfg(target_os = "macos")]
            if self.metal.is_some() && !mesh.skinned {
                continue;
            }
            if self.hierarchies.len() <= index {
                self.hierarchies.resize_with(index + 1, || None);
            }
            if self.hierarchies[index].is_some() {
                continue;
            }
            let Some(source) = meshes.traced_source(found.mesh) else {
                continue;
            };
            // A copy of a mesh waits for the hierarchy of another that's on its way, then takes it. One
            // that nothing draws gets no further.
            if source.copied.is_some() {
                let other = (self.hierarchies.iter().enumerate())
                    .filter_map(|(mesh, held)| Some((mesh, held.as_ref()?)))
                    .find(|&(mesh, held)| held.of == source.copied && (held.copied || drawn(mesh)));
                if let Some((_, other)) = other {
                    let shared = (other.copied).then(|| other.shared(mesh.vertices.address()));
                    self.hierarchies[index] = shared;
                    continue;
                }
                let copied = |mesh| meshes.traced_source(mesh).and_then(|source| source.copied);
                if (self.to_build.iter()).any(|&(mesh, _)| copied(mesh) == source.copied) {
                    continue;
                }
            }
            if self.queued_build.len() <= index {
                self.queued_build.resize(index + 1, false);
            }
            if !self.queued_build[index] {
                self.queued_build[index] = true;
                self.to_build.push((found.mesh, mesh.vertices.address()));
            }
        }
        for &(mesh_index, _) in &self.to_build {
            self.queued_build[mesh_index as usize] = false;
        }
        self.build_missing(device, meshes, warned)?;

        self.next.clear();
        self.placed.clear();
        self.rows.clear();
        let skin_base = skin_buffer.map(|buffer| frame.address(buffer));
        let throttled = frame.uploads_behind() >= MAX_UPLOADS_BEHIND;
        let budget = if throttled { 0 } else { meshes.upload_budget() };
        let mut spent = 0u64;
        let mut waiting = left;
        let mut upload_paused = false;
        for found in found {
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            if mesh.triangles == 0 || mesh.positions.count == 0 {
                continue;
            }
            let positions = mesh.positions;
            let triangles = mesh.triangles;
            let vertices = mesh.vertices.address();
            // A skinned mesh that no joints move is found as bound.
            let skin = (skin_base.filter(|_| mesh.skinned))
                .and_then(|base| Some((base, skinning.planned_skin(found.mesh)?)));
            // Constructed before mutable borrow of `meshes` below.
            let mut hits = Traced::new(found, &mesh);
            let index = found.mesh as usize;
            // In doubles: the inverse of a float's transform far from the origin loses the
            // counts' last places.
            let world_from_counts = found.transform.as_dmat4()
                * DMat4::from_translation(positions.offset.as_dvec3())
                * DMat4::from_scale(DVec3::splat(f64::from(positions.step)));
            let counts_from_world = world_from_counts.inverse();
            let faces = if found.both_faces {
                Instance::BOTH_FACES
            } else {
                0
            };
            let tested = if found.tested { Instance::TESTED } else { 0 };
            #[cfg(target_os = "macos")]
            if let Some(metal) = &self.metal
                && !mesh.skinned
            {
                if metal.meshes.get(index).copied().flatten() != Some(vertices) {
                    waiting = true;
                    continue;
                }
                if !counts_from_world.is_finite() {
                    continue;
                }
                self.placed
                    .push((found.mesh, faces | tested, world_from_counts));
                self.next.push(Instance::zeroed());
                geometry.push(GeometryKey::new(found, vertices, false));
                let row = traced.len() as u32;
                traced.push(Traced {
                    emitters: emitting(found, row, triangles, emitters),
                    ..hits
                });
                continue;
            }
            let Some(hierarchy) = self.hierarchies.get_mut(index).and_then(Option::as_mut) else {
                // Deferred by `BUILD_TIME`, OOM, or source unavailable; keep waiting if source exists.
                if meshes.traced_source(found.mesh).is_some() {
                    waiting = true;
                }
                continue;
            };
            let was_copied = hierarchy.copied;
            let ready = if upload_paused && hierarchy.copying.is_some() {
                false
            } else {
                match hierarchy.ready(frame, budget, throttled, &mut spent) {
                    Ok(ready) => {
                        if ready && !hierarchy.source_dropped {
                            *warned = false;
                        }
                        ready
                    }
                    Err(error) if out_of_memory(&error) => {
                        warn_streaming_paused(warned, "hierarchy upload", &error);
                        upload_paused = true;
                        false
                    }
                    Err(error) => return Err(error),
                }
            };
            if !ready {
                waiting = true;
                continue;
            }
            if !hierarchy.source_dropped {
                meshes.drop_traced_source(found.mesh);
                hierarchy.source_dropped = true;
            }
            if !(counts_from_world.is_finite() && hierarchy.top.finite(&world_from_counts)) {
                continue;
            }
            let mut nodes_address = hierarchy.nodes.address();
            let mut triangles_address = hierarchy.triangles.address();
            if let Some((base, (source, offset, count, joints))) = skin {
                let posing = skinning
                    .posed(found.mesh)
                    .filter(|_| source == vertices && count == positions.count);
                let Some([nodes, triangles]) = posing else {
                    // Copied since the frame was planned, or replaced. Else it's past the most a
                    // frame poses, and waits for nothing.
                    waiting |= !was_copied || source != vertices;
                    continue;
                };
                posed.extend_from_slice(&draws.joints[joints]);
                hits.vertices = halves(base + offset);
                nodes_address = base + nodes;
                triangles_address = base + triangles;
            }
            self.rows.push(self.placed.len() as u32);
            self.placed
                .push((found.mesh, faces | tested, world_from_counts));
            self.next.push(Instance {
                counts_from_world: rows(counts_from_world.as_mat4()),
                nodes: halves(nodes_address),
                triangles: halves(triangles_address),
            });
            geometry.push(GeometryKey::new(found, nodes_address, false));
            let row = traced.len() as u32;
            traced.push(Traced {
                emitters: emitting(found, row, triangles, emitters),
                ..hits
            });
        }
        Ok(waiting)
    }

    /// Has Metal take the triangles of `found`'s meshes that it has yet to, for [`BUILD_TIME`] at
    /// most, and releases each one's [`Source`]. Returns whether any is left.
    #[cfg(target_os = "macos")]
    fn take_triangles(
        &mut self,
        meshes: &mut MeshPass,
        found: &[TracedInstance],
        warned: &mut bool,
    ) -> bool {
        let Some(metal) = &mut self.metal else {
            return false;
        };
        for (index, held) in metal.meshes.iter_mut().enumerate() {
            let address = (meshes.traced_mesh(index as u32)).map(|mesh| mesh.vertices.address());
            if held.is_some() && *held != address {
                *held = None;
                metal.rays.remove(index as u32);
            }
        }
        let began = Instant::now();
        for found in found {
            let index = found.mesh as usize;
            if metal.meshes.len() <= index {
                metal.meshes.resize(index + 1, None);
            }
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            let empty = mesh.triangles == 0 || mesh.positions.count == 0;
            if metal.meshes[index].is_some() || mesh.skinned || empty {
                continue;
            }
            let address = mesh.vertices.address();
            let Some(source) = meshes.traced_source(found.mesh) else {
                continue;
            };
            if began.elapsed() >= BUILD_TIME {
                return true;
            }
            let taken = (metal.rays).triangles(found.mesh, &source.positions, &source.indices);
            if let Err(error) = taken {
                warn_streaming_paused(warned, "triangles for Metal's rays", &error);
                return true;
            }
            *warned = false;
            metal.meshes[index] = Some(address);
            meshes.drop_traced_source(found.mesh);
        }
        false
    }

    /// Builds hierarchies listed in `to_build` within [`BUILD_TIME`], deferring on GPU OOM so
    /// remaining meshes retry on later frames once memory frees.
    ///
    /// Runs inline with zero threads and zero allocations when at most one mesh needs building,
    /// and fans out across worker threads via `std::thread::scope` when multiple meshes do.
    fn build_missing(
        &mut self,
        device: &Arc<Device>,
        meshes: &MeshPass,
        warned: &mut bool,
    ) -> Result<()> {
        match self.to_build.len() {
            0 => Ok(()),
            1 => {
                let (mesh_index, vertices) = self.to_build[0];
                if let Some(source) = meshes.traced_source(mesh_index) {
                    let mesh = build_mesh(mesh_index, source);
                    match Hierarchy::from_mesh(device, vertices, mesh, source.copied) {
                        Ok(hierarchy) => {
                            *warned = false;
                            self.hierarchies[mesh_index as usize] = Some(hierarchy);
                        }
                        Err(error) if out_of_memory(&error) => {
                            warn_streaming_paused(warned, "hierarchy build", &error);
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok(())
            }
            count => {
                let began = Instant::now();
                let items: Vec<(u32, u64, &Source)> = self
                    .to_build
                    .iter()
                    .filter_map(|&(mesh_index, vertices)| {
                        Some((mesh_index, vertices, meshes.traced_source(mesh_index)?))
                    })
                    .collect();
                let workers = thread::available_parallelism()
                    .map_or(1, usize::from)
                    .min(items.len().min(count));
                if workers <= 1 {
                    for (slot, &(mesh_index, vertices, source)) in items.iter().enumerate() {
                        if slot > 0 && began.elapsed() >= BUILD_TIME {
                            break;
                        }
                        let mesh = build_mesh(mesh_index, source);
                        match Hierarchy::from_mesh(device, vertices, mesh, source.copied) {
                            Ok(hierarchy) => {
                                *warned = false;
                                self.hierarchies[mesh_index as usize] = Some(hierarchy);
                            }
                            Err(error) if out_of_memory(&error) => {
                                warn_streaming_paused(warned, "hierarchy build", &error);
                                break;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    return Ok(());
                }
                let next = AtomicUsize::new(0);
                let worker = || {
                    let mut local = Vec::new();
                    loop {
                        let slot = next.fetch_add(1, Ordering::Relaxed);
                        if slot >= items.len() {
                            break;
                        }
                        if slot > 0 && began.elapsed() >= BUILD_TIME {
                            break;
                        }
                        let (mesh_index, _, source) = items[slot];
                        local.push((slot, build_mesh(mesh_index, source)));
                    }
                    local
                };
                let batches = thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(workers - 1);
                    for _ in 1..workers {
                        if let Ok(handle) = thread::Builder::new()
                            .name("gg-bvh".to_owned())
                            .spawn_scoped(scope, worker)
                        {
                            handles.push(handle);
                        }
                    }
                    let mut all = Vec::with_capacity(handles.len() + 1);
                    all.push(worker());
                    for handle in handles {
                        match handle.join() {
                            Ok(batch) => all.push(batch),
                            Err(panic) => std::panic::resume_unwind(panic),
                        }
                    }
                    all
                });
                let mut built: Vec<(usize, gg_bvh::Mesh)> = batches.into_iter().flatten().collect();
                built.sort_unstable_by_key(|&(slot, _)| slot);
                for (slot, mesh) in built {
                    let (mesh_index, vertices, source) = items[slot];
                    match Hierarchy::from_mesh(device, vertices, mesh, source.copied) {
                        Ok(hierarchy) => {
                            *warned = false;
                            self.hierarchies[mesh_index as usize] = Some(hierarchy);
                        }
                        Err(error) if out_of_memory(&error) => {
                            warn_streaming_paused(warned, "hierarchy build", &error);
                            break;
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok(())
            }
        }
    }

    fn needs_initial_write(&self) -> bool {
        #[cfg(target_os = "macos")]
        if (self.metal.as_ref()).is_some_and(|metal| metal.failed || metal.rays.failed()) {
            return true;
        }
        !self.instance_table.is_active()
            || !self.node_table.is_active()
            || !self.part_table.is_active()
    }

    fn has_staged_tables(&self) -> bool {
        self.instance_table.has_staged()
            || self.node_table.has_staged()
            || self.part_table.has_staged()
    }

    fn tick_tables(&mut self) {
        self.instance_table.commit(self.instances.len().max(1));
        self.node_table.commit(self.scene.nodes.len().max(1));
        self.part_table.commit(self.scene.parts.len().max(1));
    }

    /// Builds the scene hierarchy and writes candidate tables without swapping committed state.
    ///
    /// Once the scene has held as many instances, `gg_bvh::scene` allocates nothing.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        let _zone = gg_core::zone!("traced walked write");
        let (hierarchies, placed, rows) = (&self.hierarchies, &self.placed, &self.rows);
        let placed_at = |index: usize| {
            let (mesh, bits, world_from_counts) = placed[rows[index] as usize];
            let hierarchy = hierarchies[mesh as usize].as_ref();
            Placed {
                top: &hierarchy.expect("gathered with its hierarchy").top,
                world_from_counts,
                bits,
            }
        };
        let count = rows.len();
        gg_bvh::scene(count, placed_at, most_parts(count), &mut self.scene);
        for [instance, _] in &mut self.scene.parts {
            let row = rows[(*instance & Instance::ROW) as usize];
            *instance = *instance & !Instance::ROW | row;
        }
        #[cfg(target_os = "macos")]
        if let Some(metal) = &mut self.metal {
            use gg_gpu::MetalInstance;
            let walks = |row: &(usize, &(u32, u32, DMat4))| rows.binary_search(&(row.0 as u32));
            let built = placed.iter().enumerate().filter(|row| walks(row).is_err());
            let built = metal.rays.build(
                frame,
                built.map(|(row, &(triangles, bits, transform))| MetalInstance {
                    id: row as u32,
                    triangles,
                    columns: transform
                        .as_mat4()
                        .to_cols_array_2d()
                        .map(|[x, y, z, _]| [x, y, z]),
                    both_faces: bits & Instance::BOTH_FACES != 0,
                    tested: bits & Instance::TESTED != 0,
                }),
            );
            match built {
                Ok(()) => metal.failed = false,
                Err(error) if error.code() == gg_gpu::codes::GPU_HANG => return Err(error),
                Err(error) => metal.fails(&error),
            }
        }
        let table = &mut self.instance_table;
        write_table(device, frame, table, &self.next, "traced instances")?;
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

    /// Commits candidate instances after all fallible GPU writes succeed.
    fn commit_write(&mut self) {
        std::mem::swap(&mut self.instances, &mut self.next);
    }

    /// Returns whether any drawable model mesh in `meshes` or `draws` still needs BVH streaming.
    fn needs_streaming(&self, meshes: &MeshPass, draws: &Draws) -> bool {
        let missing_or_copying = |mesh: u32| {
            let Some(traced) = meshes.traced_mesh(mesh) else {
                return false;
            };
            if traced.triangles == 0 || traced.positions.count == 0 {
                return false;
            }
            let address = traced.vertices.address();
            #[cfg(target_os = "macos")]
            if let Some(metal) = &self.metal
                && !traced.skinned
            {
                let taken = metal.meshes.get(mesh as usize).copied().flatten();
                return taken != Some(address) && meshes.traced_source(mesh).is_some();
            }
            match self.hierarchies.get(mesh as usize).and_then(Option::as_ref) {
                Some(h) if h.built_from == address => h.copying.is_some(),
                _ => meshes.traced_source(mesh).is_some(),
            }
        };
        meshes.traced_mesh_handles(draws, missing_or_copying)
    }
}

/// Maps a mesh's counts read as UNORM, as a BLAS holds them, to mesh space.
///
/// Matches `unpack` in `shaders/shading.slang`.
fn mesh_from_unorm(positions: crate::mesh::Positions) -> Mat4 {
    Mat4::from_translation(positions.offset)
        * Mat4::from_scale(Vec3::splat(positions.step * 65535.0))
}

/// Returns `transform`'s first three rows as a row-major 3x4 matrix.
fn rows(transform: Mat4) -> [[f32; 4]; 3] {
    let [x, y, z, w] = transform.to_cols_array_2d();
    [0, 1, 2].map(|row| [x[row], y[row], z[row], w[row]])
}

/// Builds a BLAS triangle descriptor for `mesh`'s level 0.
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

/// Plans the next frame's bakes from `micromaps`' queue within [`MOST_BAKED`].
///
/// Plans in order, at least one mesh, each aligned to 256 bytes. A mesh gone leaves the queue.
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

/// Records the opacity bake pass, writing the [`Opacity`] of what `micromaps` bakes into `opacity`.
fn bake_opacity(
    micromaps: &Micromaps,
    frame: &mut Frame<'_>,
    meshes: &MeshPass,
    baking: PassId,
    opacity: BufferId,
    partial: u64,
) {
    let level = micromaps.level;
    let mut pass = frame.compute(baking);
    if micromaps.baking.is_empty() {
        return;
    }
    pass.set_pipeline(&micromaps.pipeline);
    let start = pass.address(opacity);
    for bake in &micromaps.baking {
        // The frame that queued them, and this one, uploaded nothing, or `baking` was cleared.
        let mesh = meshes
            .traced_mesh(bake.mesh)
            .filter(|mesh| mesh.triangles == bake.triangles)
            .expect("a mesh baked is as it was queued");
        let push = OpacityPush {
            vertices: mesh.vertices.address(),
            indices: mesh.indices.address() + u64::from(mesh.first_index) * 4,
            frame: partial,
            opacity: start + bake.offset,
            records: (Opacity::triangles_at(mesh.triangles, level) / 4) as u32,
            material: bake.material,
            triangles: mesh.triangles,
            level,
        };
        pass.push_constants(bytemuck::bytes_of(&push));
        let groups = mesh.triangles.min(MOST_GROUPS);
        pass.dispatch([groups, mesh.triangles.div_ceil(MOST_GROUPS), 1]);
    }
}

/// Records the unified acceleration-structure build pass.
///
/// Runs BLAS compactions, skinned dynamic BLAS builds/updates/rebuilds, newly baked micromap
/// BLASes (plus their compaction queries), and the TLAS build or refit in order. Returns
/// `(built_micromaps, oom_deferred)`. Mid-frame GPU out-of-memory pauses the affected build with
/// `renderer.streaming_paused` and keeps existing acceleration structures intact.
fn record_accel_build(
    queried: &mut Queried,
    frame: &mut Frame<'_>,
    meshes: &MeshPass,
    accel_build: PassId,
    opacity: Option<BufferId>,
    skin_buffer: Option<BufferId>,
    warned: &mut bool,
) -> Result<(bool, bool)> {
    let frame_number = frame.number();
    let mut build = frame.build(accel_build);
    let mut oom_deferred = false;
    // 1. Compact BLASes whose two-frame-delayed size queries arrived.
    while let Some(&compact) = queried.pending_compacts.last() {
        match compact {
            PendingCompact::Static {
                mesh,
                generation,
                compacted_size,
            } => {
                if let Some(Some(entry)) = queried.blases.get_mut(mesh as usize)
                    && entry.generation == generation
                    && entry.compaction == Compaction::PendingCopy
                {
                    let old_addr = entry.blas.address();
                    match build.compact_blas(&entry.blas, compacted_size, "traced mesh") {
                        Ok(compacted) => {
                            *warned = false;
                            let new_addr = compacted.address();
                            entry.blas = compacted;
                            entry.compaction = Compaction::Done;
                            queried.compacted_swaps.push((old_addr, new_addr));
                        }
                        Err(error) if out_of_memory(&error) => {
                            warn_streaming_paused(warned, "BLAS compaction", &error);
                            entry.compaction = Compaction::Done;
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            PendingCompact::Micromap {
                key,
                generation,
                compacted_size,
            } => {
                if let Some(micromaps) = &mut queried.micromaps
                    && let Some(entry) = micromaps.built.get_mut(&key)
                    && entry.generation == generation
                    && entry.compaction == Compaction::PendingCopy
                {
                    let old_addr = entry.blas.address();
                    let tag_id = entry.tag_id;
                    match build.compact_blas(&entry.blas, compacted_size, "traced masked mesh") {
                        Ok(compacted) => {
                            *warned = false;
                            let new_addr = compacted.address();
                            entry.blas = compacted;
                            entry.compaction = Compaction::Done;
                            micromaps.tag_keys.remove(&tag_id);
                            queried.compacted_swaps.push((old_addr, new_addr));
                        }
                        Err(error) if out_of_memory(&error) => {
                            warn_streaming_paused(warned, "masked BLAS compaction", &error);
                            entry.compaction = Compaction::Done;
                            micromaps.tag_keys.remove(&tag_id);
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        queried.pending_compacts.pop();
    }
    // 2. Build, update or rebuild skinned dynamic BLASes from the frame's skinned vertex buffer.
    if !queried.skinned_work.is_empty() {
        let skin_buf = skin_buffer.expect("skinned work requires skin buffer");
        let stride = size_of::<PackedVertex>() as u64;
        for task in queried.skinned_work.drain(..) {
            let mesh = meshes
                .traced_mesh(task.mesh)
                .expect("a skinned mesh scheduled is drawable");
            let tris = GraphTriangles {
                vertices: skin_buf,
                first_vertex: task.offset + HEADER_VERTICES as u64 * stride,
                vertex_stride: stride,
                vertex_count: task.vertex_count,
                indices: mesh.indices,
                first_index: u64::from(mesh.first_index) * 4,
                triangles: task.triangles,
                opaque: task.opaque,
            };
            let index = task.mesh as usize;
            match task.work {
                SkinnedWork::Build => {
                    let blas = match build.build_dynamic_blas(tris, "traced skinned mesh") {
                        Ok(blas) => {
                            *warned = false;
                            blas
                        }
                        Err(error) if out_of_memory(&error) => {
                            warn_streaming_paused(warned, "skinned BLAS build", &error);
                            oom_deferred = true;
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    let joints = &queried.staged_joints[task.joints.expect("build stages joints")];
                    let slot = &mut queried.skinned_blases[index];
                    let mut last_joints = slot.take().map_or_else(Vec::new, |old| old.last_joints);
                    last_joints.clear();
                    last_joints.extend_from_slice(joints);
                    *slot = Some(SkinnedBlas {
                        source_addr: task.source_addr,
                        blas,
                        updates: 0,
                        last_joints,
                        was_skinned: true,
                    });
                }
                SkinnedWork::Update => {
                    let entry = queried.skinned_blases[index]
                        .as_mut()
                        .expect("updated dynamic BLAS exists");
                    build.update_dynamic_blas(&mut entry.blas, tris);
                    if let Some(range) = task.joints {
                        let joints = &queried.staged_joints[range];
                        entry.last_joints.clear();
                        entry.last_joints.extend_from_slice(joints);
                        entry.was_skinned = true;
                    }
                    entry.updates = entry.updates.saturating_add(1);
                }
                SkinnedWork::Rebuild => {
                    let entry = queried.skinned_blases[index]
                        .as_mut()
                        .expect("rebuilt dynamic BLAS exists");
                    build.rebuild_dynamic_blas(&mut entry.blas, tris);
                    if let Some(range) = task.joints {
                        let joints = &queried.staged_joints[range];
                        entry.last_joints.clear();
                        entry.last_joints.extend_from_slice(joints);
                        entry.was_skinned = true;
                    }
                    entry.updates = 0;
                }
            }
        }
    }
    // 3. Build newly baked opacity-micromap BLASes and query their compacted sizes.
    let mut built_micromaps = false;
    if let (Some(opacity), Some(micromaps)) = (opacity, &mut queried.micromaps) {
        let level = micromaps.level;
        let queued_start = queried.compaction_queue.len();
        let mut paused_micromaps = false;
        for bake in micromaps.baking.drain(..) {
            let key = (bake.mesh, bake.material);
            if paused_micromaps {
                if !micromaps.queued.contains(&key) {
                    micromaps.queued.push(key);
                }
                continue;
            }
            let mesh = meshes
                .traced_mesh(bake.mesh)
                .filter(|mesh| mesh.triangles == bake.triangles)
                .expect("a mesh baked is as it was queued");
            let over = Opacity {
                buffer: opacity,
                offset: bake.offset,
                triangles: mesh.triangles,
                level,
            };
            let blas = match build.blas(&triangles_of(&mesh, false), &over, "traced masked mesh") {
                Ok(blas) => {
                    *warned = false;
                    blas
                }
                Err(error) if out_of_memory(&error) => {
                    warn_streaming_paused(warned, "micromap BLAS build", &error);
                    if !micromaps.queued.contains(&key) {
                        micromaps.queued.push(key);
                    }
                    paused_micromaps = true;
                    oom_deferred = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let generation = next_gen(&mut queried.compaction_gen);
            let tag_id = next_tag_id(&mut micromaps.next_tag_id);
            if let Some(old) = micromaps.built.insert(
                key,
                MicromapBlas {
                    built_from: mesh.vertices.address(),
                    blas,
                    generation,
                    tag_id,
                    compaction: Compaction::PendingQuery,
                },
            ) {
                micromaps.tag_keys.remove(&old.tag_id);
            }
            micromaps.tag_keys.insert(tag_id, key);
            queried
                .compaction_queue
                .push(CompactionTarget::Micromap(key));
            micromaps.just_built = true;
            built_micromaps = true;
        }
        // Issue compaction queries for the freshly built micromap BLASes behind one barrier.
        let mut i = queued_start;
        while i < queried.compaction_queue.len() {
            let target = queried.compaction_queue[i];
            let CompactionTarget::Micromap(key) = target else {
                i += 1;
                continue;
            };
            if let Some(entry) = micromaps.built.get_mut(&key)
                && entry.compaction == Compaction::PendingQuery
            {
                let tag = micromap_tag(entry.generation, entry.tag_id);
                if build.query_compacted_size(&entry.blas, tag)? {
                    entry.compaction = Compaction::Queried {
                        generation: entry.generation,
                        frame: frame_number,
                    };
                    queried.compaction_in_flight.push(target);
                    queried.compaction_queue.swap_remove(i);
                    continue;
                }
                break;
            }
            queried.compaction_queue.swap_remove(i);
        }
    }
    // 4. Build or refit the TLAS after all BLAS updates and builds complete.
    match queried.tlas_action {
        TlasAction::None => {}
        TlasAction::Build => {
            let (table, _) = queried.table.active().expect("written as the frame began");
            match build.build_tlas(&mut queried.tlas, table, 0, queried.instances.len() as u32) {
                Ok(()) => {
                    *warned = false;
                    queried.tlas_action = TlasAction::None;
                    queried.tlas_updates = 0;
                    queried.force_tlas_build = false;
                }
                Err(error) if out_of_memory(&error) => {
                    warn_streaming_paused(warned, "TLAS build", &error);
                    oom_deferred = true;
                }
                Err(error) => return Err(error),
            }
        }
        TlasAction::Update => {
            let (table, _) = queried.table.active().expect("written as the frame began");
            match build.update_tlas(&mut queried.tlas, table, 0, queried.instances.len() as u32) {
                Ok(()) => {
                    *warned = false;
                    queried.tlas_action = TlasAction::None;
                    queried.tlas_updates = queried.tlas_updates.saturating_add(1);
                }
                Err(error) if out_of_memory(&error) => {
                    warn_streaming_paused(warned, "TLAS refit", &error);
                    oom_deferred = true;
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok((built_micromaps, oom_deferred))
}

/// Writes `rows` (or a single zeroed row if empty) into `buffer`.
fn write_rows<T: Pod>(frame: &mut Frame<'_>, buffer: &mut GpuBuffer, rows: &[T]) -> Result<()> {
    if rows.is_empty() {
        frame.write_buffer(buffer, 0, bytemuck::bytes_of(&T::zeroed()))
    } else {
        frame.write_buffer(buffer, 0, bytemuck::cast_slice(rows))
    }
}

/// Writes `rows` into `table`, committing any staged replacement only after the upload succeeds.
///
/// Always writes at least one zeroed row.
fn write_table<T: Pod>(
    device: &Arc<Device>,
    frame: &mut Frame<'_>,
    table: &mut StagedTable,
    rows: &[T],
    name: &'static str,
) -> Result<()> {
    let count = rows.len().max(1);
    let ready = if table.has_staged() {
        table.staged_room() >= count
    } else {
        table.active_room() >= count
    };
    if !ready {
        table.prepare(device, count, name)?;
    }
    let (buffer, _) = table.target_mut().expect("prepared above");
    write_rows(frame, buffer, rows)?;
    table.commit(count);
    Ok(())
}

/// What rays find hits in, by whether the device has ray queries.
enum Scene {
    Queried(Box<Queried>),
    Walked(Box<Walked>),
}

impl Scene {
    fn needs_initial_write(&self) -> bool {
        match self {
            Self::Queried(queried) => queried.needs_initial_write(),
            Self::Walked(walked) => walked.needs_initial_write(),
        }
    }

    fn has_staged_tables(&self) -> bool {
        match self {
            Self::Queried(queried) => queried.has_staged_tables(),
            Self::Walked(walked) => walked.has_staged_tables(),
        }
    }

    fn tick_tables(&mut self) {
        match self {
            Self::Queried(queried) => queried.tick_tables(),
            Self::Walked(walked) => walked.tick_tables(),
        }
    }
}

/// The traced scene's passes in a frame's graph: optional opacity bake, optional acceleration
/// structure build pass, and optional 18-pass emitter light tree chain.
#[derive(Clone, Copy)]
pub(crate) struct TracedPlan {
    opacity: Option<(PassId, BufferId)>,
    accel_build: Option<PassId>,
    emitters: Option<EmitterPlan>,
}

impl TracedPlan {
    /// Returns the emitter light tree buffer read by path-tracing and probe passes, when planned.
    pub(crate) fn emitter_tree(&self) -> Option<BufferId> {
        self.emitters.map(|emitters| emitters.tree)
    }

    /// Whether `frame` made the emitter light tree's buffer anew, so it holds no tree.
    pub(crate) fn has_new_tree(&self, frame: &Frame<'_>) -> bool {
        self.emitter_tree().is_some_and(|tree| frame.is_new(tree))
    }
}

/// Declares the traced scene's graph passes: optional opacity bake, unified accel build, and
/// optional 18-pass emitter light tree chain.
///
/// Adds the opacity bake pass when `baking > 0`, `"build accel"` (`PassKind::Build`) when
/// `uses_queries`, and all 18 emitter passes over a tree buffer sized for `room` emitters when
/// `needs_emitters`. Reads `skin` where shaders or dynamic BLAS builds consume skinned vertices.
pub(crate) fn plan_traced(
    graph: &mut Graph,
    skin: Option<BufferId>,
    room: u32,
    baking: u64,
    uses_queries: bool,
    needs_emitters: bool,
) -> TracedPlan {
    let opacity = (baking > 0).then(|| {
        let buffer = graph.buffer("path traced opacity", baking);
        let pass = graph
            .compute(label!("path traced opacity"))
            .write_buffer(buffer)
            .add();
        (pass, buffer)
    });
    let accel_build = uses_queries.then(|| {
        let mut build = graph.build(label!("build accel"));
        if let Some((_, opacity_buf)) = opacity {
            build = build.read_buffer(opacity_buf);
        }
        if let Some(skin_buf) = skin {
            build = build.read_buffer(skin_buf);
        }
        build.add()
    });
    // Added whenever a consumer needs emitters so frames keep the named tree buffer across frames;
    // passes dispatch only when emitters or geometry change.
    let emitters = needs_emitters.then(|| {
        let tree = graph.buffer("path traced emitters", tree_bytes(room));
        EmitterPlan::new(graph, tree, skin)
    });
    TracedPlan {
        opacity,
        accel_build,
        emitters,
    }
}

/// What a frame's gather changed of a [`TracedScene`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gathered {
    /// Whether geometry, transforms, traversal flags, or acceleration structures changed.
    pub(crate) geometry_changed: bool,
    /// Whether hit-shading rows (`Traced`) changed.
    pub(crate) table_changed: bool,
    /// Whether the emitter triangle table changed.
    pub(crate) emitters_changed: bool,
    /// Whether any instance was left out until its hierarchy or initial dynamic BLAS builds.
    pub(crate) partial: bool,
}

/// Addresses and coordinate transform of the walked scene hierarchy.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalkedParts {
    /// Scene BVH node table address, or 0 before the first successful write.
    pub(crate) nodes: u64,
    /// Walked instance table address, or 0 before the first successful write.
    pub(crate) instances: u64,
    /// Number of committed walked instances.
    pub(crate) instance_count: u32,
    /// Scene BVH part table address, or 0 before the first successful write.
    pub(crate) parts: u64,
    /// Center of the scene BVH coordinate frame.
    pub(crate) center: [f32; 3],
    /// Rotation and scale rows mapping world coordinates to scene BVH counts.
    pub(crate) rows: [[f32; 3]; 3],
}

/// Where rays find their hits, as shaders read it in `Trace` (`shaders/trace.slang`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SceneData {
    /// The TLAS, or the nodes of the walked scene's hierarchy: an address as two words.
    pub(crate) scene: [u32; 2],
    /// The walked scene's instances, an address as two words; else 0.
    pub(crate) instances: [u32; 2],
    /// How many instances a walk finds: without any, its hierarchy has no node.
    pub(crate) instance_count: u32,
    /// The walked scene's parts, an address as two words; else 0.
    pub(crate) parts: [u32; 2],
    /// From the world to the walked scene's counts: `rows * (world - center) + MIDDLE`.
    pub(crate) center: [f32; 3],
    pub(crate) rows: [[f32; 3]; 3],
    /// The instances Metal built, by their resource ID as two words; else 0.
    pub(crate) metal: [u32; 2],
}

/// Tracks what the last committed gather read, skipping still frames cleanly.
#[derive(Default)]
struct Since {
    /// `[MeshPass::changes, MeshPass::scene_changes]` as the last committed gather read them.
    counts: Option<[u64; 2]>,
    /// The frame's model draws as the last committed gather read them, and the current frame's.
    drawn: Vec<u8>,
    next: Vec<u8>,
    /// Whether work remains from an earlier gather, failure, micromap bake, or origin rebase.
    pending: bool,
    /// Whether the last committed gather left out an instance while its hierarchy or dynamic BLAS
    /// built or copied.
    left_out: bool,
}

impl Since {
    /// Returns whether a gather is needed for `counts` and the frame draws currently in `next`.
    ///
    /// Does not mutate state; call [`commit`](Self::commit) only after all GPU calls succeed.
    fn is_stale(&self, counts: [u64; 2]) -> bool {
        self.pending || self.counts != Some(counts) || self.next != self.drawn
    }

    /// Forces the next frame to gather and re-scan retained scene instances.
    fn invalidate(&mut self) {
        self.pending = true;
    }

    /// Records a completed gather's inputs and pending flags.
    fn commit(&mut self, counts: [u64; 2], pending: bool, left_out: bool) {
        self.counts = Some(counts);
        std::mem::swap(&mut self.drawn, &mut self.next);
        self.pending = pending;
        self.left_out = left_out;
    }
}

/// The traced scene: model instances, acceleration structures, and hit and emitter tables.
pub(crate) struct TracedScene {
    device: Arc<Device>,
    scene: Scene,
    emitter_pipelines: Option<EmitterPipelines>,
    since: Since,
    /// Cached deduplicated retained-scene model instances and their [`Bits`], re-scanned only when
    /// scene or mesh state changes.
    scene_found: Vec<TracedInstance>,
    scene_bits: HashSet<Bits>,
    /// Cached glowing triangle bound for `scene_found`, for `upload_bytes`.
    scene_emitters: u64,
    /// Per-frame dynamic model draws and their [`Bits`], reused across frames.
    frame_found: Vec<TracedInstance>,
    frame_bits: HashSet<Bits>,
    /// Deduplicated combined instances (`scene_found` + `frame_found`) for the frame.
    found: Vec<TracedInstance>,
    /// What hits on each instance read, as last committed, and the next frame's candidates.
    traced: Vec<Traced>,
    next_traced: Vec<Traced>,
    /// Per-instance geometry keys as last committed, and the next frame's candidates.
    geometry: Vec<GeometryKey>,
    next_geometry: Vec<GeometryKey>,
    /// Hit table buffer with transactional staging and shrink window.
    traced_table: StagedTable,
    /// Emitting triangles `[instance_row, triangle_index]`, committed and candidates.
    emitters: Vec<[u32; 2]>,
    next_emitters: Vec<[u32; 2]>,
    /// Emitter table buffer with transactional staging and shrink window.
    emitter_table: StagedTable,
    /// The frame's skinned vertices, if the hit table points into them: its rays' passes read them.
    skin: Option<BufferId>,
    /// The joints of the skinned meshes that the last gather found rays to walk, and the next's.
    joints: Vec<Mat4>,
    next_joints: Vec<Mat4>,
    /// Emitter tree capacity planned for the next frame, at least one, power of two.
    emitter_room: u32,
    /// Emitters picked from the tree in the current frame (0 while tree room is too small).
    emitter_picked: u32,
    /// Whether the current frame builds the emitter tree anew or refits it in place.
    emitter_building: bool,
    emitter_refitting: bool,
    /// Frame number that last prepared the emitter tree.
    emitter_frame: u64,
    /// Latched while GPU tables are being rewritten so a partial write failure forces a full rewrite
    /// on retry even if scene state reverts to the last committed host vectors.
    gpu_dirty: bool,
    /// Whether mid-frame RT OOM already warned `renderer.streaming_paused` during this episode.
    streaming_paused_warned: bool,
}

impl TracedScene {
    /// Creates a traced scene using ray queries when supported, or walked BVH hierarchies.
    ///
    /// Walked mode requires [`MeshPass`] to retain mesh [`Source`]s (`keeps_sources = true`).
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let scene = if device.ray_query() {
            Scene::Queried(Box::new(Queried {
                tlas: Tlas::new(device, "traced instances")?,
                blases: Vec::new(),
                tested: Vec::new(),
                micromaps: device
                    .micromaps()
                    .then(|| Micromaps::new(device))
                    .transpose()?,
                instances: Vec::new(),
                next: Vec::new(),
                table: StagedTable::new(64, size_of::<TlasInstance>()),
                tlas_action: TlasAction::None,
                tlas_updates: 0,
                force_tlas_build: false,
                pending_compaction_sync: false,
                compaction_gen: 0,
                compaction_queue: Vec::new(),
                compaction_in_flight: Vec::new(),
                pending_compacts: Vec::new(),
                compacted_swaps: Vec::new(),
                skinned_blases: Vec::new(),
                skinned_state: Vec::new(),
                skinned_work: Vec::new(),
                staged_joints: Vec::new(),
                unskinned_meshes: Vec::new(),
                has_active_skinned: false,
            }))
        } else {
            Scene::Walked(Box::new(Walked {
                hierarchies: Vec::new(),
                instances: Vec::new(),
                next: Vec::new(),
                placed: Vec::new(),
                scene: Parts::default(),
                instance_table: StagedTable::new(64, size_of::<Instance>()),
                node_table: StagedTable::new(256, size_of::<[u32; 16]>()),
                part_table: StagedTable::new(128, size_of::<[u32; 2]>()),
                rows: Vec::new(),
                #[cfg(target_os = "macos")]
                metal: (device.metal_rays())
                    .then(|| gg_gpu::MetalRays::new(device))
                    .transpose()?
                    .map(|rays| Metal {
                        rays,
                        meshes: Vec::new(),
                        failed: false,
                    }),
                to_build: Vec::new(),
                queued_build: Vec::new(),
            }))
        };
        Ok(Self {
            device: device.clone(),
            scene,
            emitter_pipelines: None,
            since: Since::default(),
            scene_found: Vec::new(),
            scene_bits: HashSet::new(),
            scene_emitters: 0,
            frame_found: Vec::new(),
            frame_bits: HashSet::new(),
            found: Vec::new(),
            traced: Vec::new(),
            next_traced: Vec::new(),
            geometry: Vec::new(),
            next_geometry: Vec::new(),
            traced_table: StagedTable::new(64, size_of::<Traced>()),
            emitters: Vec::new(),
            next_emitters: Vec::new(),
            emitter_table: StagedTable::new(64, size_of::<[u32; 2]>()),
            skin: None,
            joints: Vec::new(),
            next_joints: Vec::new(),
            emitter_room: 1,
            emitter_picked: 0,
            emitter_building: false,
            emitter_refitting: false,
            emitter_frame: 0,
            gpu_dirty: false,
            streaming_paused_warned: false,
        })
    }

    /// Whether the emitter tree's pipelines are made.
    pub(crate) fn has_emitter_pipelines(&self) -> bool {
        self.emitter_pipelines.is_some()
    }

    /// Makes the 10 emitter-tree compute pipelines for `device`'s tracing mode.
    pub(crate) fn make_emitter_pipelines(device: &Arc<Device>) -> Result<EmitterPipelines> {
        EmitterPipelines::new(device, spirv(device))
    }

    pub(crate) fn install_emitter_pipelines(&mut self, pipelines: EmitterPipelines) {
        self.emitter_pipelines = Some(pipelines);
    }

    /// Marks the traced scene stale so the next gather re-scans retained instances.
    ///
    /// Called when the floating origin rebases so acceleration structures perform a full rebuild
    /// rather than an in-place refit over moved frame coordinates.
    pub(crate) fn invalidated(&mut self) {
        self.since.invalidate();
        if let Scene::Queried(queried) = &mut self.scene {
            queried.force_tlas_build = true;
        }
    }

    /// The micromaps' bakes, on a device with micromaps.
    fn micromaps(&self) -> Option<&Micromaps> {
        match &self.scene {
            Scene::Queried(queried) => queried.micromaps.as_ref(),
            Scene::Walked(_) => None,
        }
    }

    /// Returns opacity bytes planned to bake in the next frame, or 0 for none.
    pub(crate) fn baking(&self) -> u64 {
        let Some(micromaps) = self.micromaps() else {
            return 0;
        };
        (micromaps.planned.last()).map_or(0, |bake| {
            bake.offset + Opacity::bytes(bake.triangles, micromaps.level)
        })
    }

    /// Returns the emitter count the next frame should size the emitter tree buffer for.
    pub(crate) fn emitter_room(&self) -> u32 {
        self.emitter_room
    }

    /// Returns how many emitters shaders pick from the tree in the frame being recorded.
    pub(crate) fn picked_emitters(&self) -> u32 {
        self.emitter_picked
    }

    /// The hierarchy that rays walk of skinned `mesh`, over its vertices at `source` as bound, for
    /// the frame to pose. None through ray queries, or until it's built and copied.
    pub(crate) fn bound<'a>(
        &'a self,
        meshes: &MeshPass,
        mesh: u32,
        source: u64,
    ) -> Option<Bound<'a>> {
        let Scene::Walked(walked) = &self.scene else {
            return None;
        };
        let hierarchy = walked.hierarchies.get(mesh as usize)?.as_ref()?;
        let traced = meshes.traced_mesh(mesh)?;
        (hierarchy.copied && hierarchy.built_from == source && !hierarchy.levels.is_empty()).then(
            || Bound {
                nodes: hierarchy.nodes.address(),
                triangles: hierarchy.triangles.address(),
                indices: traced.indices.address() + u64::from(traced.first_index) * 4,
                levels: &hierarchy.levels,
                triangle_count: traced.triangles,
            },
        )
    }

    /// Pre-allocates all 5 traced tables before `Frames::begin` so out-of-memory errors route
    /// through the pre-acquire skip boundary. Discards staged buffers on partial failure.
    pub(crate) fn prepare_tables(&mut self, meshes: &MeshPass, draws: &Draws) -> Result<()> {
        let counts = [meshes.changes(), meshes.scene_changes()];
        let steady = !self.since.is_stale(counts)
            && !self.gpu_dirty
            && !self.scene.needs_initial_write()
            && self.traced_table.is_active()
            && self.emitter_table.is_active();
        let (rows, emitters) = if steady {
            (self.traced.len().max(1), self.emitters.len().max(1))
        } else {
            let rows = meshes.traced_instance_bound(draws).max(1);
            let scene_emitters = if !self.since.pending && self.since.counts == Some(counts) {
                self.scene_emitters
            } else {
                meshes.traced_scene_emitters()
            };
            let emitters = (scene_emitters + meshes.traced_frame_emitters(draws)).max(1) as usize;
            (rows, emitters)
        };
        let device = &self.device;
        let prepared = (|| -> Result<()> {
            self.traced_table.prepare(device, rows, "traced hits")?;
            self.emitter_table
                .prepare(device, emitters, "traced emitters")?;
            match &mut self.scene {
                Scene::Queried(queried) => {
                    let count = if steady {
                        queried.instances.len().max(1)
                    } else {
                        rows
                    };
                    queried.table.prepare(device, count, "traced instances")?;
                }
                Scene::Walked(walked) => {
                    let (insts, nodes, parts) = if steady {
                        (
                            walked.instances.len().max(1),
                            walked.scene.nodes.len().max(1),
                            walked.scene.parts.len().max(1),
                        )
                    } else {
                        let parts = most_parts(rows).max(rows).max(1);
                        let nodes = parts.saturating_mul(2).max(1);
                        (rows, nodes, parts)
                    };
                    walked
                        .instance_table
                        .prepare(device, insts, "traced instances")?;
                    walked
                        .node_table
                        .prepare(device, nodes, "traced scene's nodes")?;
                    walked
                        .part_table
                        .prepare(device, parts, "traced scene's parts")?;
                }
            }
            Ok(())
        })();
        if prepared.is_err() {
            self.discard_staged();
        }
        prepared
    }

    /// Discards any staged buffers on all traced tables without disturbing active tables.
    pub(crate) fn discard_staged(&mut self) {
        self.traced_table.discard_staged();
        self.emitter_table.discard_staged();
        match &mut self.scene {
            Scene::Queried(queried) => queried.table.discard_staged(),
            Scene::Walked(walked) => {
                walked.instance_table.discard_staged();
                walked.node_table.discard_staged();
                walked.part_table.discard_staged();
            }
        }
    }

    fn has_staged_tables(&self) -> bool {
        self.traced_table.has_staged()
            || self.emitter_table.has_staged()
            || self.scene.has_staged_tables()
    }

    /// Upper-bounds frame arena staging bytes `(total, largest)` needed by [`gather`](Self::gather)
    /// this frame.
    ///
    /// Covers `traced_table`, `emitter_table`, backend instance/node/part tables, and any active
    /// walked BVH streaming budget. Allocates nothing.
    pub(crate) fn upload_bytes(&self, meshes: &MeshPass, draws: &Draws) -> (u64, u64) {
        let aligned = |bytes: u64| bytes.next_multiple_of(16);
        let rows = meshes.traced_instance_bound(draws).max(1) as u64;
        let counts = [meshes.changes(), meshes.scene_changes()];
        let scene_emitters = if !self.since.pending && self.since.counts == Some(counts) {
            self.scene_emitters
        } else {
            meshes.traced_scene_emitters()
        };
        let emitters = (scene_emitters + meshes.traced_frame_emitters(draws)).max(1);
        let traced_bytes = aligned(rows.saturating_mul(size_of::<Traced>() as u64));
        let emitter_bytes = aligned(emitters.saturating_mul(size_of::<[u32; 2]>() as u64));
        let mut total = traced_bytes.saturating_add(emitter_bytes);
        let mut largest = traced_bytes.max(emitter_bytes);
        match &self.scene {
            Scene::Queried(_) => {
                let inst_bytes = aligned(rows.saturating_mul(size_of::<TlasInstance>() as u64));
                total = total.saturating_add(inst_bytes);
                largest = largest.max(inst_bytes);
            }
            Scene::Walked(walked) => {
                let parts = most_parts(rows as usize).max(rows as usize) as u64;
                let inst_bytes = aligned(rows.saturating_mul(size_of::<Instance>() as u64));
                let node_bytes =
                    aligned((parts.saturating_mul(2)).max(1) * size_of::<[u32; 16]>() as u64);
                let part_bytes = aligned(parts.max(1) * size_of::<[u32; 2]>() as u64);
                total = total
                    .saturating_add(inst_bytes)
                    .saturating_add(node_bytes)
                    .saturating_add(part_bytes);
                largest = largest.max(inst_bytes).max(node_bytes).max(part_bytes);
                if walked.needs_streaming(meshes, draws) {
                    let stream_bytes = meshes.upload_budget().saturating_add(16);
                    total = total.saturating_add(stream_bytes);
                    largest = largest.max(stream_bytes);
                }
            }
        }
        (total, largest)
    }

    /// Gathers traced instances from `meshes`, `skinning`, and `draws` and updates GPU tables.
    ///
    /// Drives delayed BLAS compaction and settling TLAS rebuilds even on still frames without
    /// reporting a geometry change. Commits host state and `since` atomically only after every
    /// fallible GPU call returns `Ok`. On material-only changes (`table_changed &&
    /// !geometry_changed`), uploads only the hit and emitter tables with no TLAS or scene-BVH
    /// rebuild. Masked instances queue micromaps only if it `bakes`: where a view traces paths and
    /// the frame uploaded nothing.
    pub(crate) fn gather(
        &mut self,
        frame: &mut Frame<'_>,
        meshes: &mut MeshPass,
        skinning: &Skinning,
        skin_buffer: Option<BufferId>,
        draws: &Draws,
        bakes: bool,
    ) -> Result<Gathered> {
        let _zone = gg_core::zone!("traced scene");
        meshes.traced_draws(draws, &mut self.since.next);
        self.skin = None;
        let counts = [meshes.changes(), meshes.scene_changes()];
        let mut pending_tlas = false;
        if let Scene::Queried(queried) = &mut self.scene {
            queried.skinned_work.clear();
            queried.staged_joints.clear();
            if queried.apply_compacted_swaps(&mut self.geometry) {
                queried.pending_compaction_sync = true;
            }
            queried.poll_compactions(frame);
            pending_tlas = queried.tlas_action != TlasAction::None;
        }
        let has_skins = !draws.skins.is_empty()
            || !self.joints.is_empty()
            || matches!(&self.scene, Scene::Queried(q) if q.has_active_skinned);
        let (micromaps_active, force_tlas_build) = match &self.scene {
            Scene::Queried(q) => (q.micromaps_active(counts[0], bakes), q.force_tlas_build),
            Scene::Walked(_) => (false, false),
        };
        let can_fast_path = !self.since.is_stale(counts)
            && !has_skins
            && !micromaps_active
            && !pending_tlas
            && !force_tlas_build
            && !self.gpu_dirty
            && !self.scene.needs_initial_write()
            && !self.has_staged_tables()
            && self.traced_table.is_active()
            && self.emitter_table.is_active();
        if can_fast_path {
            self.traced_table.commit(self.traced.len().max(1));
            self.emitter_table.commit(self.emitters.len().max(1));
            self.scene.tick_tables();
            if let Scene::Queried(queried) = &mut self.scene {
                queried.submit_compaction_queries(frame)?;
                if queried.pending_compaction_sync {
                    self.gpu_dirty = true;
                    self.since.pending = true;
                    write_table(
                        &self.device,
                        frame,
                        &mut queried.table,
                        &queried.instances,
                        "traced instances",
                    )?;
                    self.gpu_dirty = false;
                    self.since.pending = false;
                    queried.pending_compaction_sync = false;
                    queried.tlas_action = TlasAction::Build;
                } else if queried.tlas_updates > 0 {
                    // First static frame after refits: rebuild TLAS without restarting samples.
                    queried.tlas_action = TlasAction::Build;
                } else {
                    queried.tlas_action = TlasAction::None;
                }
            }
            return Ok(Gathered {
                geometry_changed: false,
                table_changed: false,
                emitters_changed: false,
                partial: self.since.left_out,
            });
        }
        // Re-scan retained scene instances only when scene, shaders, meshes/materials, or pending
        // state changed; dynamic-only draw and skin updates reuse cached `scene_found`.
        let rescan_scene = self.since.pending || self.since.counts != Some(counts);
        // Latch pending before any fallible GPU work so an OOM error leaves the scene stale.
        self.since.pending = true;
        if rescan_scene {
            meshes.traced_scene_instances(&mut self.scene_found);
            // An exact copy is traced once. A path finds only one of two coincident surfaces, but
            // emitters picked from both would count its light twice, and shadow rays pass both.
            self.scene_bits.clear();
            self.scene_found
                .retain(|inst| self.scene_bits.insert(bits(inst)));
            self.scene_emitters = meshes.traced_instances_emitters(&self.scene_found);
        }
        meshes.traced_frame_instances(draws, &mut self.frame_found);
        self.frame_bits.clear();
        self.frame_found.retain(|inst| {
            let key = bits(inst);
            !self.scene_bits.contains(&key) && self.frame_bits.insert(key)
        });
        self.found.clear();
        self.found.extend_from_slice(&self.scene_found);
        self.found.extend_from_slice(&self.frame_found);
        let (device, found) = (&self.device, &self.found);
        let (traced, geometry, emitters) = (
            &mut self.next_traced,
            &mut self.next_geometry,
            &mut self.next_emitters,
        );
        traced.clear();
        geometry.clear();
        emitters.clear();
        let warned = &mut self.streaming_paused_warned;
        let (waiting, skinned_pose_changed, settling_tlas, has_active_skinned) = match &mut self
            .scene
        {
            Scene::Queried(queried) => {
                let inputs = GatherInputs {
                    meshes,
                    skinning,
                    skin_buffer,
                    draws,
                    bakes,
                    found,
                };
                let outcome = queried.gather(frame, &inputs, traced, geometry, emitters, warned)?;
                queried.submit_compaction_queries(frame)?;
                (
                    outcome.waiting,
                    outcome.skinned_pose_changed,
                    outcome.settling_tlas,
                    outcome.has_active_skinned,
                )
            }
            Scene::Walked(walked) => {
                self.next_joints.clear();
                let waiting = walked.gather(
                    device,
                    frame,
                    meshes,
                    skinning,
                    skin_buffer,
                    draws,
                    found,
                    traced,
                    geometry,
                    emitters,
                    &mut self.next_joints,
                    warned,
                )?;
                let moved = bytemuck::cast_slice::<Mat4, u32>(&self.next_joints)
                    != bytemuck::cast_slice::<Mat4, u32>(&self.joints);
                (waiting, moved, false, !self.next_joints.is_empty())
            }
        };
        let was_gpu_dirty = self.gpu_dirty;
        let needs_initial = self.scene.needs_initial_write();
        let placed_changed = was_gpu_dirty || self.next_geometry != self.geometry || needs_initial;
        let geometry_changed = placed_changed || skinned_pose_changed;
        let table_changed = was_gpu_dirty
            || bytemuck::cast_slice::<Traced, u8>(&self.next_traced)
                != bytemuck::cast_slice::<Traced, u8>(&self.traced)
            || !self.traced_table.is_active();
        let emitters_changed =
            was_gpu_dirty || self.next_emitters != self.emitters || !self.emitter_table.is_active();
        let (instances_changed, write_queried_table, desired_tlas_action) = match &self.scene {
            Scene::Queried(queried) => {
                let instances_changed = queried.instances_changed();
                let write_queried_table = instances_changed
                    || queried.pending_compaction_sync
                    || !queried.table.is_active()
                    || queried.table.has_staged()
                    || was_gpu_dirty;
                let needs_tlas = geometry_changed
                    || queried.pending_compaction_sync
                    || pending_tlas
                    || queried.force_tlas_build;
                let action = if needs_tlas {
                    let topology_same = !queried.next.is_empty()
                        && queried.next.len() == queried.instances.len()
                        && queried.next.iter().zip(&queried.instances).all(|(a, b)| {
                            a.blas == b.blas
                                && a.index_and_mask == b.index_and_mask
                                && a.offset_and_flags == b.offset_and_flags
                        });
                    let can_refit = topology_same
                        && !queried.pending_compaction_sync
                        && !needs_initial
                        && !pending_tlas
                        && !queried.force_tlas_build
                        && !was_gpu_dirty
                        && !settling_tlas
                        && queried.tlas_updates < MAX_TLAS_UPDATES;
                    if can_refit {
                        TlasAction::Update
                    } else {
                        TlasAction::Build
                    }
                } else if queried.tlas_updates > 0 || settling_tlas {
                    TlasAction::Build
                } else {
                    TlasAction::None
                };
                (instances_changed, write_queried_table, action)
            }
            Scene::Walked(_) => (false, false, TlasAction::None),
        };
        // A smaller buffer needs the same rows at a new address. The scene is still the same
        // for accumulated paths, the emitter tree and Metal's instances.
        let write_hits = table_changed || self.traced_table.has_staged();
        // A pose moves only what the frame's own passes write.
        let write_walked =
            placed_changed || matches!(&self.scene, Scene::Walked(w) if w.has_staged_tables());
        let write_emitters = emitters_changed || self.emitter_table.has_staged();
        if write_hits || write_walked || write_emitters || write_queried_table {
            self.gpu_dirty = true;
        }
        self.write_tables(
            frame,
            write_hits,
            write_walked,
            write_emitters,
            write_queried_table,
        )?;
        self.gpu_dirty = false;
        // Atomic commit: every fallible GPU call succeeded.
        self.skin = skin_buffer.filter(|_| has_active_skinned);
        std::mem::swap(&mut self.joints, &mut self.next_joints);
        if table_changed {
            std::mem::swap(&mut self.traced, &mut self.next_traced);
        }
        if geometry_changed {
            std::mem::swap(&mut self.geometry, &mut self.next_geometry);
        }
        let micromapping = match &mut self.scene {
            Scene::Queried(queried) => {
                if instances_changed {
                    queried.commit_write();
                }
                queried.pending_compaction_sync = false;
                queried.tlas_action = desired_tlas_action;
                queried.has_active_skinned = has_active_skinned;
                queried.commit_unskinned();
                queried.commit_micromaps(meshes)
            }
            Scene::Walked(walked) => {
                if write_walked {
                    walked.commit_write();
                }
                false
            }
        };
        if emitters_changed {
            std::mem::swap(&mut self.emitters, &mut self.next_emitters);
        }
        self.since.commit(counts, waiting || micromapping, waiting);
        Ok(Gathered {
            geometry_changed,
            table_changed,
            emitters_changed,
            partial: waiting,
        })
    }

    /// Writes changed hit, acceleration, and emitter tables without swapping committed host state.
    fn write_tables(
        &mut self,
        frame: &mut Frame<'_>,
        write_hits: bool,
        write_walked: bool,
        write_emitters: bool,
        write_queried_table: bool,
    ) -> Result<()> {
        let _zone = gg_core::zone!("traced write tables");
        let device = &self.device;
        if write_hits {
            let table = &mut self.traced_table;
            write_table(device, frame, table, &self.next_traced, "traced hits")?;
        } else {
            self.traced_table.commit(self.traced.len().max(1));
        }
        match &mut self.scene {
            Scene::Queried(queried) if write_queried_table => {
                queried.write(device, frame)?;
            }
            Scene::Walked(walked) if write_walked => {
                walked.write(device, frame)?;
            }
            Scene::Queried(queried) => queried.tick_tables(),
            Scene::Walked(walked) => walked.tick_tables(),
        }
        if write_emitters {
            let table = &mut self.emitter_table;
            write_table(device, frame, table, &self.next_emitters, "traced emitters")?;
        } else {
            self.emitter_table.commit(self.emitters.len().max(1));
        }
        Ok(())
    }

    /// Updates emitter tree scheduling for frame `number`, returning whether picked count changed.
    ///
    /// `new_tree` is whether the frame's tree buffer is new ([`TracedPlan::has_new_tree`]).
    pub(crate) fn prepare_emitters(
        &mut self,
        number: u64,
        gathered: Gathered,
        uploaded: bool,
        new_tree: bool,
    ) -> bool {
        // The tree this frame planned has room for `emitter_room` emitters: with fewer than it has,
        // paths pick none until the next frame's plan holds them all.
        let count = self.emitter_count();
        let picked = if count <= self.emitter_room { count } else { 0 };
        self.emitter_room = count.max(1).next_power_of_two();
        let followed = number == self.emitter_frame + 1;
        // Their tree reads the instances, their meshes and materials, and the textures. A refit
        // keeps the order the emitters had where they were built, which grows loose as they move:
        // once what it reads stops changing, it's built anew.
        let moved = gathered.geometry_changed || gathered.table_changed || uploaded;
        let picked_changed = picked != self.emitter_picked;
        let fresh = gathered.emitters_changed || !followed || picked_changed || new_tree;
        let settled = self.emitter_refitting && !moved;
        self.emitter_building = picked > 0 && (fresh || settled);
        self.emitter_refitting = picked > 0 && !self.emitter_building && moved;
        self.emitter_picked = picked;
        self.emitter_frame = number;
        picked_changed
    }

    /// Records `plan`'s opacity bake, acceleration-structure build, and optional 18 emitter-tree
    /// passes.
    ///
    /// Opens every planned pass in exact graph order, skipping dispatches or builds when inactive.
    ///
    /// # Panics
    ///
    /// - If `plan.opacity` is planned on a device without micromaps.
    /// - If `plan.accel_build` is planned on a device without ray queries.
    /// - If `plan.emitters` is planned and the emitter tree's pipelines aren't installed.
    pub(crate) fn record(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &TracedPlan,
        meshes: &MeshPass,
        skin_buffer: Option<BufferId>,
        coat: u64,
        partial: u64,
    ) -> Result<()> {
        let _zone = gg_core::zone!("traced record");
        let build = self.emitter_building;
        let reduce = self.emitter_building || self.emitter_refitting;
        if let Some((baking, opacity)) = plan.opacity {
            let micromaps = self.micromaps();
            let micromaps = micromaps.expect("only a device with micromaps bakes");
            bake_opacity(micromaps, frame, meshes, baking, opacity, partial);
        }
        if let Some(accel_build) = plan.accel_build {
            let Scene::Queried(queried) = &mut self.scene else {
                panic!("only a device with ray queries records an accel build pass");
            };
            let opacity = plan.opacity.map(|(_, buffer)| buffer);
            let (built_micromaps, oom_deferred) = record_accel_build(
                queried,
                frame,
                meshes,
                accel_build,
                opacity,
                skin_buffer,
                &mut self.streaming_paused_warned,
            )?;
            if built_micromaps || oom_deferred {
                // Retry next frame for newly baked micromaps or OOM-deferred builds.
                self.since.pending = true;
            }
            if oom_deferred {
                self.since.left_out = true;
            }
        }
        let Some(emitters) = plan.emitters else {
            return Ok(());
        };
        let mut push = TracePush {
            trace: 0,
            frame: partial,
            traced: self.traced_address(),
            sums: 0,
            emitters: self.emitters_address(),
            tree: 0,
            sky: 0,
            coat,
            emitter_count: self.emitter_picked,
            pass_param: 0,
            probes: 0,
        };
        let g = sort_groups(self.emitter_picked);
        let elem = self.emitter_picked.div_ceil(BUILDING).clamp(1, MOST_GROUPS);
        let tree_buf = emitters.tree;
        let pipelines = (self.emitter_pipelines.as_ref()).expect("made before the frame began");
        let mut run_emitter = |pass_id: PassId,
                               active: bool,
                               pipeline: &ComputePipeline,
                               groups: u32,
                               pass_param: u32| {
            let mut pass = frame.compute(pass_id);
            if active {
                push.tree = pass.address(tree_buf);
                push.pass_param = pass_param;
                pass.set_pipeline(pipeline);
                pass.push_constants(bytemuck::bytes_of(&push));
                pass.dispatch([groups, 1, 1]);
            }
        };
        run_emitter(emitters.centroids, build, &pipelines.centroids, g, 0);
        run_emitter(emitters.morton, build, &pipelines.morton, g, 0);
        for p in 0..4 {
            let shift = (p as u32) * 8;
            if p > 0 {
                run_emitter(
                    emitters.radix_hist[p - 1],
                    build,
                    &pipelines.radix_hist,
                    g,
                    shift,
                );
            }
            run_emitter(emitters.radix_scan[p], build, &pipelines.radix_scan, 1, 0);
            run_emitter(
                emitters.radix_scatter[p],
                build,
                &pipelines.radix_scatter,
                g,
                shift,
            );
        }
        run_emitter(emitters.topology, build, &pipelines.topology, elem, elem);
        run_emitter(emitters.partition, build, &pipelines.partition, elem, elem);
        run_emitter(emitters.leaves, reduce, &pipelines.leaves, elem, elem);
        run_emitter(emitters.subtrees, reduce, &pipelines.subtrees, g, g);
        run_emitter(emitters.trunk, reduce, &pipelines.trunk, 1, 0);
        Ok(())
    }

    /// Returns whether the last committed gather omitted an instance awaiting its hierarchy or
    /// initial dynamic BLAS.
    pub(crate) fn is_partial(&self) -> bool {
        self.since.left_out
    }

    /// Whether what rays trace waits for room in GPU memory, or Metal couldn't build it.
    pub(crate) fn short_of_memory(&self) -> bool {
        #[cfg(target_os = "macos")]
        if let Scene::Walked(walked) = &self.scene
            && (walked.metal.as_ref()).is_some_and(|metal| metal.failed || metal.rays.failed())
        {
            return true;
        }
        self.streaming_paused_warned
    }

    /// Returns whether this scene traces through hardware ray queries rather than walked BVHs.
    pub(crate) fn uses_queries(&self) -> bool {
        matches!(self.scene, Scene::Queried(_))
    }

    /// Returns the number of emitting triangles in the committed scene.
    pub(crate) fn emitter_count(&self) -> u32 {
        self.emitters.len() as u32
    }

    /// Returns the hit table's GPU address, or 0 before the first successful write.
    pub(crate) fn traced_address(&self) -> u64 {
        table_address(&self.traced_table)
    }

    /// Returns the emitter table's GPU address, or 0 before the first successful write.
    pub(crate) fn emitters_address(&self) -> u64 {
        table_address(&self.emitter_table)
    }

    /// Returns the TLAS or walked scene-BVH root address, or 0 before the first successful build
    /// or while a pending TLAS build/refit is deferred (for example after a mid-frame GPU OOM).
    pub(crate) fn tree_address(&self) -> u64 {
        match &self.scene {
            Scene::Queried(queried) => {
                if queried.tlas_action != TlasAction::None {
                    0
                } else {
                    queried.tlas.address()
                }
            }
            Scene::Walked(_) => self.walked_parts().map_or(0, |walked| walked.nodes),
        }
    }

    /// Returns the walked scene-BVH buffer addresses and transform when walking hierarchies.
    pub(crate) fn walked_parts(&self) -> Option<WalkedParts> {
        match &self.scene {
            Scene::Queried(_) => None,
            Scene::Walked(walked) => Some(WalkedParts {
                nodes: table_address(&walked.node_table),
                instances: table_address(&walked.instance_table),
                instance_count: if walked.scene.parts.is_empty() {
                    0
                } else {
                    walked.instances.len() as u32
                },
                parts: table_address(&walked.part_table),
                center: walked.scene.center,
                rows: walked.scene.rows,
            }),
        }
    }

    /// The resource ID of the instances Metal built, or 0 without any.
    fn metal_id(&self) -> u64 {
        #[cfg(target_os = "macos")]
        if let Scene::Walked(walked) = &self.scene
            && let Some(metal) = &walked.metal
        {
            return metal.rays.id();
        }
        0
    }

    /// Returns shader-ready scene lookup fields for the last committed gather, for `pass` to trace.
    ///
    /// # Panics
    ///
    /// - If the hit table points into skinned vertices that `pass` wasn't added reading. Validation
    ///   can't see such a read.
    pub(crate) fn data(&self, pass: &Compute<'_, '_>) -> SceneData {
        if let Some(skin) = self.skin {
            pass.address(skin);
        }
        if let Some(walked) = self.walked_parts() {
            SceneData {
                scene: halves(walked.nodes),
                instances: halves(walked.instances),
                instance_count: walked.instance_count,
                parts: halves(walked.parts),
                center: walked.center,
                rows: walked.rows,
                metal: bytemuck::cast(self.metal_id()),
            }
        } else {
            SceneData {
                scene: halves(self.tree_address()),
                ..SceneData::default()
            }
        }
    }
}

/// Returns the GPU address of a written table, or 0 before its first successful write.
fn table_address(table: &StagedTable) -> u64 {
    table.address()
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec4;

    use super::*;

    fn instance() -> TracedInstance {
        TracedInstance {
            mesh: 3,
            transform: Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0)),
            material: 5,
            tint: Vec4::ONE,
            emissive: Vec3::ZERO,
            both_faces: false,
            tested: false,
            masked: false,
            glows: false,
        }
    }

    /// A still frame gathers nothing; invalidation, changes, and uncommitted errors re-gather.
    #[test]
    fn a_traced_scene_gathers_only_what_changed() {
        let mut since = Since::default();
        let gather = |since: &mut Since, counts: [u64; 2], drawn: &[u8], pending: bool| {
            since.next.clear();
            since.next.extend_from_slice(drawn);
            let stale = since.is_stale(counts);
            if stale {
                since.commit(counts, pending, false);
            }
            stale
        };
        assert!(
            gather(&mut since, [0, 0], &[], false),
            "the first frame gathers"
        );
        assert!(
            !gather(&mut since, [0, 0], &[], false),
            "a still frame gathers nothing"
        );
        assert!(
            gather(&mut since, [1, 0], &[], false),
            "an upload gathers again"
        );
        assert!(
            gather(&mut since, [1, 1], &[], false),
            "a scene change gathers again"
        );
        assert!(
            gather(&mut since, [1, 1], &[7], false),
            "a model draw gathers again"
        );
        assert!(
            !gather(&mut since, [1, 1], &[7], false),
            "the same draw again gathers nothing"
        );
        assert!(
            gather(&mut since, [1, 1], &[8], false),
            "a changed draw gathers again"
        );
        // Floating-origin rebase invalidation forces a re-gather with unchanged counts and draws.
        since.invalidate();
        assert!(
            gather(&mut since, [1, 1], &[8], false),
            "invalidation gathers again"
        );
        assert!(
            !gather(&mut since, [1, 1], &[8], false),
            "still frame after invalidation gathers nothing"
        );
        // Simulated OOM: stale check latches pending without committing, so the next frame retries.
        since.next.clear();
        since.next.extend_from_slice(&[9]);
        assert!(since.is_stale([1, 2]), "new state is stale");
        since.pending = true;
        // No commit on error; even if next frame returns to prior inputs, pending forces retry.
        since.next.clear();
        since.next.extend_from_slice(&[8]);
        assert!(
            since.is_stale([1, 1]),
            "uncommitted failed gather stays stale on retry"
        );
        since.commit([1, 1], false, false);
        let still = (0..8)
            .filter(|_| gather(&mut since, [1, 1], &[8], false))
            .count();
        assert_eq!(still, 0, "still frames gather nothing");
    }

    /// Of 50 characters first seen in one frame and posed in each since, at most 3 rebuild in a
    /// frame, and each within every 17.
    #[test]
    fn characters_seen_together_rebuild_apart() {
        let mut updates = [0; 50];
        for number in 1..=64 {
            let mut rebuilt = 0;
            for (mesh, updates) in updates.iter_mut().enumerate() {
                if rebuilds(number, mesh as u32, *updates) {
                    (*updates, rebuilt) = (0, rebuilt + 1);
                } else {
                    *updates += 1;
                }
                assert!(*updates <= MAX_BLAS_UPDATES);
            }
            assert!(rebuilt <= 3, "{rebuilt} rebuild in frame {number}");
        }
    }

    /// Material, tint and emissive edits leave geometry keys equal while geometry edits differ.
    #[test]
    fn geometry_key_splits_material_changes_from_geometry_changes() {
        let base = instance();
        let base_key = GeometryKey::new(&base, 0x1000, true);

        // Material-only changes (opaque material ID, RGB tint, emissive, glows) keep the same key.
        let material_edited = TracedInstance {
            material: 9,
            tint: Vec4::new(0.2, 0.4, 0.8, 0.5),
            emissive: Vec3::new(3.0, 1.0, 0.0),
            glows: true,
            ..base
        };
        assert_eq!(
            GeometryKey::new(&material_edited, 0x1000, true),
            base_key,
            "material, tint, emissive and glow changes preserve GeometryKey"
        );

        // Transform, mesh, traversal flags, and acceleration address all invalidate GeometryKey.
        let moved = TracedInstance {
            transform: Mat4::from_translation(Vec3::new(2.0, 2.0, 3.0)),
            ..base
        };
        assert_ne!(GeometryKey::new(&moved, 0x1000, true), base_key);

        let other_mesh = TracedInstance { mesh: 4, ..base };
        assert_ne!(GeometryKey::new(&other_mesh, 0x1000, true), base_key);

        let double_sided = TracedInstance {
            both_faces: true,
            ..base
        };
        assert_ne!(GeometryKey::new(&double_sided, 0x1000, true), base_key);

        let tested = TracedInstance {
            tested: true,
            ..base
        };
        assert_ne!(GeometryKey::new(&tested, 0x1000, true), base_key);

        assert_ne!(GeometryKey::new(&base, 0x2000, true), base_key);

        // Masked instances with full alpha depend on material ID only when micromaps are active.
        let masked_a = TracedInstance {
            tested: true,
            masked: true,
            material: 10,
            ..base
        };
        let masked_b = TracedInstance {
            material: 11,
            ..masked_a
        };
        assert_ne!(
            GeometryKey::new(&masked_a, 0x1000, true),
            GeometryKey::new(&masked_b, 0x1000, true),
            "micromapped masked instances key on material ID"
        );
        assert_eq!(
            GeometryKey::new(&masked_a, 0x1000, false),
            GeometryKey::new(&masked_b, 0x1000, false),
            "without micromaps, masked material edits do not invalidate GeometryKey"
        );
        let tinted_mask = TracedInstance {
            tint: Vec4::new(1.0, 1.0, 1.0, 0.5),
            ..masked_a
        };
        assert_ne!(
            GeometryKey::new(&masked_a, 0x1000, true),
            GeometryKey::new(&tinted_mask, 0x1000, true),
            "alpha tint disables micromap and invalidates GeometryKey"
        );
    }

    /// Table address helper returns 0 before any successful write instead of panicking.
    #[test]
    fn unwritten_table_address_is_zero() {
        let table = StagedTable::new(1, 16);
        assert_eq!(table_address(&table), 0);
    }

    /// `tree_bytes` strictly bounds the shader's `parts_of` layout for every count up to `room`.
    #[test]
    fn tree_bytes_bounds_emitter_tree_layout() {
        // Exact byte size of `parts_of` in `shaders/emitter_tree.slang` for `count >= 1`:
        // nodes (2*c - 1) * 48 + keys (2*c) * 8 + 6 * (c * 4) + header 16 + scratch 4 * (256 * G + 256).
        let exact = |count: u32| -> u64 {
            let c = u64::from(count);
            let groups = u64::from(sort_groups(count));
            let nodes = (2 * c - 1) * 48;
            let keys = 2 * c * 8;
            let arrays = 6 * c * 4;
            let header = 4 * 4;
            let scratch = (256 * groups + 256) * 4;
            nodes + keys + arrays + header + scratch
        };
        for room in [1u32, 2, 256, 513, 131_072] {
            let allocated = tree_bytes(room);
            assert!(
                allocated >= exact(room),
                "room={room}: allocated {allocated} < exact {}",
                exact(room)
            );
            for count in [1, room / 2, room.saturating_sub(1), room] {
                if count >= 1 {
                    assert!(
                        allocated >= exact(count),
                        "room={room}, count={count}: allocated {allocated} < exact {}",
                        exact(count)
                    );
                }
            }
        }
        assert!(tree_bytes(0) >= exact(1));
    }

    /// Patching compacted BLAS addresses updates both TLAS instances and `GeometryKey`s so
    /// subsequent gathers match without setting `geometry_changed`.
    #[test]
    fn compaction_swap_patches_geometry_keys_without_restarting() {
        let inst_a = instance();
        let inst_b = TracedInstance { mesh: 7, ..inst_a };
        let mut instances = [
            TlasInstance {
                transform: [[0.0; 4]; 3],
                index_and_mask: 0xFF << 24,
                offset_and_flags: TlasInstance::OPAQUE,
                blas: 0x1000,
            },
            TlasInstance {
                transform: [[0.0; 4]; 3],
                index_and_mask: 1 | (0xFF << 24),
                offset_and_flags: TlasInstance::OPAQUE,
                blas: 0x2000,
            },
        ];
        let mut geometry = [
            GeometryKey::new(&inst_a, 0x1000, true),
            GeometryKey::new(&inst_b, 0x2000, true),
        ];

        assert!(
            !patch_compacted_swaps(&mut instances, &mut geometry, &[(0x9000, 0xA000)]),
            "unrelated compacted BLAS does not schedule a TLAS sync"
        );
        assert_eq!(instances[0].blas, 0x1000);
        assert_eq!(geometry[0].accel_address, 0x1000);

        assert!(
            patch_compacted_swaps(&mut instances, &mut geometry, &[(0x1000, 0x3000)]),
            "live compacted BLAS schedules a TLAS sync"
        );
        assert_eq!(instances[0].blas, 0x3000);
        assert_eq!(instances[1].blas, 0x2000);
        assert_eq!(geometry[0].accel_address, 0x3000);
        assert_eq!(geometry[1].accel_address, 0x2000);

        let next_geometry = [
            GeometryKey::new(&inst_a, 0x3000, true),
            GeometryKey::new(&inst_b, 0x2000, true),
        ];
        assert_eq!(
            next_geometry, geometry,
            "compaction swap preserves GeometryKey equality so accumulation does not restart"
        );
    }
}
