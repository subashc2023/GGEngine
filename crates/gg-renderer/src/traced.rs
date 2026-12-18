//! What rays trace through: model instances, acceleration structures, and hit tables.
//!
//! The path tracer and bounce light's probes find their hits through [`TracedScene`].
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
//!   one left out. Beside them sits a table of what hits on each read.
//! - Geometry keys are tracked separately from hit-shading rows. When only material, tint or
//!   emissive fields change, only the hit (and emitter) tables upload, with no TLAS or scene-BVH
//!   rebuild.
//! - Rays test what they find of an instance whose material masks or lets light through
//!   (`TracedInstance::tested`), and take the rest as found. Through ray queries, a mesh's BLAS
//!   meets each triangle once while an instance of it is tested, as shadow rays passing glass and
//!   blends need.
//! - Through ray queries on a device with micromaps, a mesh traced under a masked material also
//!   has a BLAS over opacity micromaps, by which rays skip the alpha test where its answer is
//!   certain, as [`Micromaps`] says.
//! - The emitters, every triangle of the instances that give off light, are in a table written as
//!   they change, with an emitter tree built over them in a frame's graph buffer.
//!
//! A frame gathers the instances again only where what they're gathered from changed since the
//! last gather: the scene's instances, the shaders, the meshes, textures and materials, the
//! floating origin, or the frame's model draws. Retained scene instances are cached across frames
//! that change only dynamic draws. A frame that doesn't trace costs nothing.
//!
//! [`Tracing`]: crate::Tracing

use std::collections::{HashMap, HashSet};
use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use bytemuck::{NoUninit, Pod, Zeroable};
use gg_bvh::{Placed, Scene as Parts, Top};
use gg_core::math::{DMat4, DVec3, Mat4, Vec3};
use gg_core::{Result, label};
use gg_gpu::{
    Blas, BufferId, ComputePipeline, Device, Frame, GpuBuffer, Graph, Opacity, PassId, Tlas,
    TlasInstance, Triangles,
};
use tracing::debug;

use crate::mesh::{MeshPass, TracedInstance, TracedMesh};
use crate::packed::HEADER_VERTICES;
use crate::trace::TracePush;
use crate::{Draws, PackedVertex, codes, halves};

static OPACITY_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/opacity.spv"));

/// The opacity micromaps' subdivision level, at most: 4^5 micro-triangles a triangle.
///
/// Each triangle's [`Opacity`] is 268 bytes. On Bistro, alpha-test candidates on known
/// micro-triangles were half at level 5, a fifth to a third at 4, and 59% at 6. Matches
/// `MOST_LEVEL` in `shaders/opacity.slang`.
const MICROMAP_LEVEL: u32 = 5;

/// The most bytes of micromaps' [`Opacity`] a frame bakes past its first mesh's: the rest wait.
const MOST_BAKED: u64 = 64 << 20;

/// The most workgroups across a dispatch of `opacity_main` (`shaders/opacity.slang`).
///
/// Matches Vulkan's minimum `maxComputeWorkGroupCount`; remaining triangles dispatch along Y.
const MOST_GROUPS: u32 = 65_535;

/// The bytes the emitters' tree takes for each emitter it has room for, at most.
///
/// Holds two nodes of 48 bytes, a key of 8 bytes and three words, as `parts_of` in
/// `shaders/emitter_tree.slang` lays them out.
const TREE_BYTES: u64 = 116;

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
    assert!(offset_of!(OpacityPush, indexed) == 36);
    assert!(offset_of!(OpacityPush, material) == 40);
    assert!(offset_of!(OpacityPush, triangles) == 44);
    assert!(offset_of!(OpacityPush, level) == 48);
    assert!(offset_of!(OpacityPush, padding) == 52);
};

/// BLASes over opacity micromaps for masked instances on devices that support micromaps.
///
/// Rays skip the alpha test where the micromap's answer is certain. `shaders/opacity.slang` says
/// how they're baked.
///
/// - A frame that traces such an instance queues its mesh and material, if it uploaded nothing.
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
    /// By mesh and material: the address of the vertices baked, and the BLAS.
    built: HashMap<(u32, u32), (u64, Blas)>,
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
            queued: Vec::new(),
            next_queued: Vec::new(),
            planned: Vec::new(),
            baking: Vec::new(),
        })
    }
}

/// A model mesh's level 0 as its hierarchy is built from.
///
/// Where the renderer traces without ray queries, the mesh pass keeps one for each unskinned model
/// mesh, from when the mesh streams until its hierarchy is built and copied: 6 bytes a vertex and
/// 12 a triangle.
pub(crate) struct Source {
    /// Each vertex's position, in counts.
    positions: Vec<[u16; 3]>,
    /// Level 0's indices.
    indices: Vec<u32>,
}

impl Source {
    /// Extracts positions and indices for `count` vertices of a model mesh's level 0.
    ///
    /// `vertices` starts with the mesh's header, and `indices` holds level 0's indices.
    ///
    /// # Panics
    ///
    /// - If `vertices` holds fewer than `count` vertices past the header.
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

/// A mesh's hierarchy on the GPU.
struct Hierarchy {
    /// The address of the vertices it was built from.
    built_from: u64,
    /// `Node`s and `MeshTriangle`s in `shaders/trace.slang`.
    nodes: GpuBuffer,
    triangles: GpuBuffer,
    /// What frames have yet to copy into them.
    copying: Option<gg_bvh::Mesh>,
    /// Whether the CPU [`Source`] in [`MeshPass`] has already been released.
    source_dropped: bool,
    /// What a scene opens its instances by.
    top: Top,
}

impl Hierarchy {
    /// Allocates GPU buffers for `mesh`, built from vertices at `built_from`.
    fn from_mesh(device: &Arc<Device>, built_from: u64, mesh: gg_bvh::Mesh) -> Result<Self> {
        let nodes = size_of_val(mesh.nodes.as_slice()) as u64;
        let triangles = size_of_val(mesh.triangles.as_slice()) as u64;
        let top = mesh.top(TOP_PARTS);
        Ok(Self {
            built_from,
            nodes: GpuBuffer::new(device, nodes, "traced mesh's nodes")?,
            triangles: GpuBuffer::new(device, triangles, "traced mesh's triangles")?,
            top,
            copying: Some(mesh),
            source_dropped: false,
        })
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
        // Kept until every part is copied, so a copy that fails or hits budget retries cleanly.
        if let Some(mesh) = &self.copying {
            if throttled {
                return Ok(false);
            }
            let parts: [(&mut GpuBuffer, &[u8]); 2] = [
                (&mut self.nodes, bytemuck::cast_slice(&mesh.nodes)),
                (&mut self.triangles, bytemuck::cast_slice(&mesh.triangles)),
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
    /// The TLAS's instances as last committed, and the next frame's candidates.
    instances: Vec<TlasInstance>,
    next: Vec<TlasInstance>,
    /// Their table, and how many rows it holds.
    table: Option<(GpuBuffer, usize)>,
}

impl Queried {
    /// Gathers candidate TLAS instances, hit rows, geometry keys, and emitters.
    ///
    /// Builds BLASes for newly drawn meshes or meshes whose testing flag changed, and records
    /// newly discovered micromap candidates without mutating committed micromap state.
    #[expect(
        clippy::too_many_arguments,
        reason = "gather writes into caller-owned reusable scratch vectors"
    )]
    fn gather(
        &mut self,
        frame: &mut Frame<'_>,
        meshes: &MeshPass,
        uploaded: bool,
        found: &[TracedInstance],
        traced: &mut Vec<Traced>,
        geometry: &mut Vec<GeometryKey>,
        emitters: &mut Vec<[u32; 2]>,
    ) -> Result<()> {
        let _zone = gg_core::zone!("traced queried gather");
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
            micromaps.next_queued.clear();
            if micromaps.changes != meshes.changes() {
                micromaps.changes = meshes.changes();
                micromaps.built.clear();
                micromaps.queued.clear();
                micromaps.planned.clear();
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
        let uses_micromaps = self.micromaps.is_some();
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
            let Some((_, _, plain)) = self.blases[index].as_ref() else {
                unreachable!("BLAS built or validated above");
            };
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
                        let waiting = micromaps.queued.contains(&key)
                            || micromaps.next_queued.contains(&key)
                            || micromaps.planned.iter().any(planned);
                        if !uploaded && !waiting {
                            micromaps.next_queued.push(key);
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
            let blas_address = blas.address();
            // Its BLAS holds the counts read as UNORM (`Triangles`).
            self.next.push(TlasInstance {
                transform: hits.world_from_unorm,
                index_and_mask: row | 0xFF << 24,
                offset_and_flags: faces | opaque,
                blas: blas_address,
            });
            geometry.push(GeometryKey::new(found, blas_address, uses_micromaps));
            traced.push(hits);
        }
        Ok(())
    }

    fn needs_initial_write(&self) -> bool {
        self.table.is_none() || self.tlas.address() == 0
    }

    /// Uploads candidate instances and rebuilds the TLAS without swapping committed host state.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        let table = &mut self.table;
        let instances = write_table(device, frame, table, &self.next, "traced instances")?;
        frame.build_tlas(&mut self.tlas, instances, 0, self.next.len() as u32)
    }

    /// Commits candidate instances after all fallible GPU writes succeed.
    fn commit_write(&mut self) {
        std::mem::swap(&mut self.instances, &mut self.next);
    }

    /// Commits queued and planned micromaps, returning whether further micromap work remains.
    fn commit_micromaps(&mut self, meshes: &MeshPass) -> bool {
        let Some(micromaps) = &mut self.micromaps else {
            return false;
        };
        micromaps.queued.append(&mut micromaps.next_queued);
        std::mem::swap(&mut micromaps.baking, &mut micromaps.planned);
        micromaps.planned.clear();
        plan_bakes(micromaps, meshes);
        !(micromaps.queued.is_empty()
            && micromaps.planned.is_empty()
            && micromaps.baking.is_empty())
    }
}

/// What rays find hits in by walking hierarchies.
struct Walked {
    /// By mesh handle.
    hierarchies: Vec<Option<Hierarchy>>,
    /// The instances as last committed, and the next frame's candidates.
    instances: Vec<Instance>,
    next: Vec<Instance>,
    /// Each candidate instance's mesh, [`Placed::bits`] and transform from counts to world.
    placed: Vec<(u32, u32, DMat4)>,
    /// The hierarchy over the instances as last written.
    scene: Parts,
    /// The instances' table, the scene's nodes' and its parts', and how many rows each holds.
    instance_table: Option<(GpuBuffer, usize)>,
    node_table: Option<(GpuBuffer, usize)>,
    part_table: Option<(GpuBuffer, usize)>,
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
    /// only after its hierarchy is created and fully uploaded. Returns whether any instance was
    /// omitted while waiting for its hierarchy.
    #[expect(
        clippy::too_many_arguments,
        reason = "gather writes into caller-owned reusable scratch vectors"
    )]
    fn gather(
        &mut self,
        device: &Arc<Device>,
        frame: &mut Frame<'_>,
        meshes: &mut MeshPass,
        found: &[TracedInstance],
        traced: &mut Vec<Traced>,
        geometry: &mut Vec<GeometryKey>,
        emitters: &mut Vec<[u32; 2]>,
    ) -> Result<bool> {
        let _zone = gg_core::zone!("traced walked gather");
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
        for found in found {
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            if mesh.triangles == 0 || mesh.positions.count == 0 {
                continue;
            }
            let index = found.mesh as usize;
            if self.hierarchies.len() <= index {
                self.hierarchies.resize_with(index + 1, || None);
            }
            if self.hierarchies[index].is_some() || meshes.traced_source(found.mesh).is_none() {
                continue;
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
        self.build_missing(device, meshes)?;

        self.next.clear();
        self.placed.clear();
        let throttled = frame.uploads_behind() >= MAX_UPLOADS_BEHIND;
        let budget = if throttled { 0 } else { meshes.upload_budget() };
        let mut spent = 0u64;
        let mut waiting = false;
        for found in found {
            let Some(mesh) = meshes.traced_mesh(found.mesh) else {
                continue;
            };
            if mesh.triangles == 0 || mesh.positions.count == 0 {
                continue;
            }
            let positions = mesh.positions;
            let triangles = mesh.triangles;
            // Constructed before mutable borrow of `meshes` below.
            let hits = Traced::new(found, &mesh);
            let index = found.mesh as usize;
            let Some(hierarchy) = self.hierarchies.get_mut(index).and_then(Option::as_mut) else {
                // Deferred by `BUILD_TIME` (or source unavailable); keep waiting if source exists.
                if meshes.traced_source(found.mesh).is_some() {
                    waiting = true;
                }
                continue;
            };
            if !hierarchy.ready(frame, budget, throttled, &mut spent)? {
                waiting = true;
                continue;
            }
            // Drop CPU source only after GPU creation and upload completed cleanly.
            if !hierarchy.source_dropped {
                meshes.drop_traced_source(found.mesh);
                hierarchy.source_dropped = true;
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
            let nodes_address = hierarchy.nodes.address();
            self.placed
                .push((found.mesh, faces | tested, world_from_counts));
            self.next.push(Instance {
                counts_from_world: rows(counts_from_world.as_mat4()),
                nodes: halves(nodes_address),
                triangles: halves(hierarchy.triangles.address()),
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

    /// Builds hierarchies listed in `to_build` within [`BUILD_TIME`].
    ///
    /// Runs inline with zero threads and zero allocations when at most one mesh needs building,
    /// and fans out across worker threads via `std::thread::scope` when multiple meshes do.
    fn build_missing(&mut self, device: &Arc<Device>, meshes: &MeshPass) -> Result<()> {
        match self.to_build.len() {
            0 => Ok(()),
            1 => {
                let (mesh_index, vertices) = self.to_build[0];
                if let Some(source) = meshes.traced_source(mesh_index) {
                    let mesh = build_mesh(mesh_index, source);
                    let hierarchy = Hierarchy::from_mesh(device, vertices, mesh)?;
                    self.hierarchies[mesh_index as usize] = Some(hierarchy);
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
                        let hierarchy = Hierarchy::from_mesh(device, vertices, mesh)?;
                        self.hierarchies[mesh_index as usize] = Some(hierarchy);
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
                    let (mesh_index, vertices, _) = items[slot];
                    let hierarchy = Hierarchy::from_mesh(device, vertices, mesh)?;
                    self.hierarchies[mesh_index as usize] = Some(hierarchy);
                }
                Ok(())
            }
        }
    }

    fn needs_initial_write(&self) -> bool {
        self.instance_table.is_none() || self.node_table.is_none() || self.part_table.is_none()
    }

    /// Builds the scene hierarchy and writes candidate tables without swapping committed state.
    ///
    /// Once the scene has held as many instances, `gg_bvh::scene` allocates nothing.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        let _zone = gg_core::zone!("traced walked write");
        let (hierarchies, placed) = (&self.hierarchies, &self.placed);
        let placed_at = |index: usize| {
            let (mesh, bits, world_from_counts) = placed[index];
            let hierarchy = hierarchies[mesh as usize].as_ref();
            Placed {
                top: &hierarchy.expect("gathered with its hierarchy").top,
                world_from_counts,
                bits,
            }
        };
        let count = placed.len();
        gg_bvh::scene(count, placed_at, most_parts(count), &mut self.scene);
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

/// Records the micromap opacity bake and BLAS build passes.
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

/// Writes `rows` (or a single zeroed row if empty) into `buffer`.
fn write_rows<T: Pod>(frame: &mut Frame<'_>, buffer: &mut GpuBuffer, rows: &[T]) -> Result<()> {
    if rows.is_empty() {
        frame.write_buffer(buffer, 0, bytemuck::bytes_of(&T::zeroed()))
    } else {
        frame.write_buffer(buffer, 0, bytemuck::cast_slice(rows))
    }
}

/// Writes `rows` into `table` and returns its buffer.
///
/// Allocates a larger buffer when `rows` outgrow `table`, installing it only after the write
/// succeeds so `table` never holds an unwritten buffer. Always writes at least one zeroed row.
fn write_table<'a, T: Pod>(
    device: &Arc<Device>,
    frame: &mut Frame<'_>,
    table: &'a mut Option<(GpuBuffer, usize)>,
    rows: &[T],
    name: &str,
) -> Result<&'a GpuBuffer> {
    let count = rows.len().max(1);
    let needs_new = table.as_ref().is_none_or(|&(_, room)| room < count);
    if needs_new {
        let room = count.next_power_of_two();
        let mut buffer = GpuBuffer::new(device, (room * size_of::<T>()) as u64, name)?;
        write_rows(frame, &mut buffer, rows)?;
        let (buffer, _) = table.insert((buffer, room));
        Ok(buffer)
    } else if let Some((buffer, _)) = table.as_mut() {
        write_rows(frame, buffer, rows)?;
        Ok(buffer)
    } else {
        unreachable!("needs_new handles None")
    }
}

/// What rays find hits in, by whether the device has ray queries.
enum Scene {
    Queried(Queried),
    Walked(Walked),
}

impl Scene {
    fn needs_initial_write(&self) -> bool {
        match self {
            Self::Queried(queried) => queried.needs_initial_write(),
            Self::Walked(walked) => walked.needs_initial_write(),
        }
    }
}

/// The micromaps' bake and build passes and opacity buffer in a frame's graph.
pub(crate) type MicromapPlan = (PassId, PassId, BufferId);

/// Declares micromap bake and BLAS build passes in `graph` if `baking` is non-zero.
pub(crate) fn plan_micromaps(graph: &mut Graph, baking: u64) -> Option<MicromapPlan> {
    (baking > 0).then(|| {
        let opacity = graph.buffer("path traced opacity", baking);
        let baking = graph.compute(label!("path traced opacity"));
        let baking = baking.write_buffer(opacity).add();
        let building = graph.build(label!("build BLAS")).read_buffer(opacity).add();
        (baking, building, opacity)
    })
}

/// The emitter tree build pass and buffer in a frame's graph.
#[derive(Clone, Copy)]
pub(crate) struct EmitterPlan {
    pub(crate) pass: PassId,
    pub(crate) tree: BufferId,
}

/// Declares the emitter tree pass and buffer in `graph` with room for `room` emitters.
///
/// Added every frame that traces so frames keep the named tree buffer across frames; the pass
/// dispatches only when emitters or geometry change.
pub(crate) fn plan_emitters(graph: &mut Graph, room: u32) -> EmitterPlan {
    let tree = graph.buffer("path traced emitters", u64::from(room) * TREE_BYTES);
    let pass = graph
        .compute(label!("path traced emitters"))
        .write_buffer(tree)
        .add();
    EmitterPlan { pass, tree }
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
    /// Whether any instance was left out until its hierarchy finishes building or copying.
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
    /// Whether the last committed gather left out an instance while its hierarchy built or copied.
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
    since: Since,
    /// Cached retained-scene model instances, re-scanned only when scene/mesh state changes.
    scene_found: Vec<TracedInstance>,
    /// Cached glowing triangle bound for `scene_found`, for `upload_bytes`.
    scene_emitters: u64,
    /// Per-frame dynamic model draws, reused across frames.
    frame_found: Vec<TracedInstance>,
    /// Deduplicated combined instances for the frame, and their [`Bits`].
    found: Vec<TracedInstance>,
    kept: HashSet<Bits>,
    /// What hits on each instance read, as last committed, and the next frame's candidates.
    traced: Vec<Traced>,
    next_traced: Vec<Traced>,
    /// Per-instance geometry keys as last committed, and the next frame's candidates.
    geometry: Vec<GeometryKey>,
    next_geometry: Vec<GeometryKey>,
    /// Hit table buffer and row capacity.
    traced_table: Option<(GpuBuffer, usize)>,
    /// Emitting triangles `[instance_row, triangle_index]`, committed and candidates.
    emitters: Vec<[u32; 2]>,
    next_emitters: Vec<[u32; 2]>,
    /// Emitter table buffer and row capacity.
    emitter_table: Option<(GpuBuffer, usize)>,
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
}

impl TracedScene {
    /// Creates a traced scene using ray queries when supported, or walked BVH hierarchies.
    ///
    /// Walked mode requires [`MeshPass`] to retain mesh [`Source`]s (`keeps_sources = true`).
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let scene = if device.ray_query() {
            Scene::Queried(Queried {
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
            })
        } else {
            Scene::Walked(Walked {
                hierarchies: Vec::new(),
                instances: Vec::new(),
                next: Vec::new(),
                placed: Vec::new(),
                scene: Parts::default(),
                instance_table: None,
                node_table: None,
                part_table: None,
                to_build: Vec::new(),
                queued_build: Vec::new(),
            })
        };
        Ok(Self {
            device: device.clone(),
            scene,
            since: Since::default(),
            scene_found: Vec::new(),
            scene_emitters: 0,
            frame_found: Vec::new(),
            found: Vec::new(),
            kept: HashSet::new(),
            traced: Vec::new(),
            next_traced: Vec::new(),
            geometry: Vec::new(),
            next_geometry: Vec::new(),
            traced_table: None,
            emitters: Vec::new(),
            next_emitters: Vec::new(),
            emitter_table: None,
            emitter_room: 1,
            emitter_picked: 0,
            emitter_building: false,
            emitter_refitting: false,
            emitter_frame: 0,
            gpu_dirty: false,
        })
    }

    /// Marks the traced scene stale so the next gather re-scans retained instances.
    ///
    /// Called when the floating origin rebases so acceleration structures track the moved frame.
    pub(crate) fn invalidated(&mut self) {
        self.since.invalidate();
    }

    /// Returns opacity bytes planned to bake in the next frame, or 0 for none.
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

    /// Returns the emitter count the next frame should size the emitter tree buffer for.
    pub(crate) fn emitter_room(&self) -> u32 {
        self.emitter_room
    }

    /// Returns how many emitters shaders pick from the tree in the frame being recorded.
    pub(crate) fn picked_emitters(&self) -> u32 {
        self.emitter_picked
    }

    /// Upper-bounds frame arena staging bytes needed by [`gather`](Self::gather) this frame.
    ///
    /// Covers `traced_table`, `emitter_table`, backend instance/node/part tables, and any active
    /// walked BVH streaming budget. Allocates nothing.
    pub(crate) fn upload_bytes(&self, meshes: &MeshPass, draws: &Draws) -> u64 {
        let aligned = |bytes: u64| bytes.next_multiple_of(16);
        let rows = meshes.traced_instance_bound(draws).max(1) as u64;
        let counts = [meshes.changes(), meshes.scene_changes()];
        let scene_emitters = if !self.since.pending && self.since.counts == Some(counts) {
            self.scene_emitters
        } else {
            meshes.traced_scene_emitters()
        };
        let emitters = (scene_emitters + meshes.traced_frame_emitters(draws)).max(1);
        let mut bytes = aligned(rows.saturating_mul(size_of::<Traced>() as u64))
            + aligned(emitters.saturating_mul(size_of::<[u32; 2]>() as u64));
        match &self.scene {
            Scene::Queried(_) => {
                bytes += aligned(rows.saturating_mul(size_of::<TlasInstance>() as u64));
            }
            Scene::Walked(walked) => {
                let parts = most_parts(rows as usize).max(rows as usize) as u64;
                bytes += aligned(rows.saturating_mul(size_of::<Instance>() as u64))
                    + aligned((parts.saturating_mul(2)).max(1) * size_of::<[u32; 16]>() as u64)
                    + aligned(parts.max(1) * size_of::<[u32; 2]>() as u64);
                if walked.needs_streaming(meshes, draws) {
                    bytes += meshes.upload_budget().saturating_add(16);
                }
            }
        }
        bytes
    }

    /// Gathers traced instances from `meshes` and `draws` and updates GPU tables if stale.
    ///
    /// Commits host state and `since` atomically only after every fallible GPU call returns `Ok`.
    /// On material-only changes (`table_changed && !geometry_changed`), uploads only the hit and
    /// emitter tables with no TLAS or scene-BVH rebuild.
    pub(crate) fn gather(
        &mut self,
        frame: &mut Frame<'_>,
        meshes: &mut MeshPass,
        draws: &Draws,
        uploaded: bool,
    ) -> Result<Gathered> {
        let _zone = gg_core::zone!("traced scene");
        meshes.traced_draws(draws, &mut self.since.next);
        let counts = [meshes.changes(), meshes.scene_changes()];
        if !self.since.is_stale(counts) {
            return Ok(Gathered {
                geometry_changed: false,
                table_changed: false,
                emitters_changed: false,
                partial: self.since.left_out,
            });
        }
        // Re-scan retained scene instances only when scene, shaders, meshes/materials, or pending
        // state changed; dynamic-only draw updates reuse cached `scene_found`.
        let rescan_scene = self.since.pending || self.since.counts != Some(counts);
        // Latch pending before any fallible GPU work so an OOM error leaves the scene stale.
        self.since.pending = true;
        if rescan_scene {
            meshes.traced_scene_instances(&mut self.scene_found);
            self.scene_emitters = meshes.traced_instances_emitters(&self.scene_found);
        }
        meshes.traced_frame_instances(draws, &mut self.frame_found);
        // An exact copy is traced once. A path finds only one of two coincident surfaces, but
        // emitters picked from both would count its light twice, and shadow rays pass both.
        self.found.clear();
        self.kept.clear();
        for &inst in self.scene_found.iter().chain(self.frame_found.iter()) {
            if self.kept.insert(bits(&inst)) {
                self.found.push(inst);
            }
        }
        let (device, found) = (&self.device, &self.found);
        let (traced, geometry, emitters) = (
            &mut self.next_traced,
            &mut self.next_geometry,
            &mut self.next_emitters,
        );
        traced.clear();
        geometry.clear();
        emitters.clear();
        let waiting = match &mut self.scene {
            Scene::Queried(queried) => {
                queried.gather(frame, meshes, uploaded, found, traced, geometry, emitters)?;
                false
            }
            Scene::Walked(walked) => {
                walked.gather(device, frame, meshes, found, traced, geometry, emitters)?
            }
        };
        let geometry_changed = self.gpu_dirty
            || self.next_geometry != self.geometry
            || self.scene.needs_initial_write();
        let table_changed = self.gpu_dirty
            || bytemuck::cast_slice::<Traced, u8>(&self.next_traced)
                != bytemuck::cast_slice::<Traced, u8>(&self.traced)
            || self.traced_table.is_none();
        let emitters_changed =
            self.gpu_dirty || self.next_emitters != self.emitters || self.emitter_table.is_none();
        if table_changed || geometry_changed || emitters_changed {
            self.gpu_dirty = true;
        }
        self.write_tables(frame, table_changed, geometry_changed, emitters_changed)?;
        self.gpu_dirty = false;
        // Atomic commit: every fallible GPU call succeeded.
        if table_changed {
            std::mem::swap(&mut self.traced, &mut self.next_traced);
        }
        if geometry_changed {
            std::mem::swap(&mut self.geometry, &mut self.next_geometry);
            match &mut self.scene {
                Scene::Queried(queried) => queried.commit_write(),
                Scene::Walked(walked) => walked.commit_write(),
            }
        }
        if emitters_changed {
            std::mem::swap(&mut self.emitters, &mut self.next_emitters);
        }
        let micromapping = match &mut self.scene {
            Scene::Queried(queried) => queried.commit_micromaps(meshes),
            Scene::Walked(_) => false,
        };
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
        table_changed: bool,
        geometry_changed: bool,
        emitters_changed: bool,
    ) -> Result<()> {
        let _zone = gg_core::zone!("traced write tables");
        let device = &self.device;
        if table_changed {
            let table = &mut self.traced_table;
            write_table(device, frame, table, &self.next_traced, "traced hits")?;
        }
        if geometry_changed {
            match &mut self.scene {
                Scene::Queried(queried) => queried.write(device, frame)?,
                Scene::Walked(walked) => walked.write(device, frame)?,
            }
        }
        if emitters_changed {
            let table = &mut self.emitter_table;
            write_table(device, frame, table, &self.next_emitters, "traced emitters")?;
        }
        Ok(())
    }

    /// Updates emitter tree scheduling for frame `number`, returning whether picked count changed.
    pub(crate) fn prepare_emitters(
        &mut self,
        number: u64,
        gathered: Gathered,
        uploaded: bool,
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
        let fresh = gathered.emitters_changed || !followed || picked_changed;
        let settled = self.emitter_refitting && !moved;
        self.emitter_building = picked > 0 && (fresh || settled);
        self.emitter_refitting = picked > 0 && !self.emitter_building && moved;
        self.emitter_picked = picked;
        self.emitter_frame = number;
        picked_changed
    }

    /// Records the emitter tree build or refit pass when scheduled.
    pub(crate) fn record_emitters(
        &self,
        frame: &mut Frame<'_>,
        plan: EmitterPlan,
        pipeline: &ComputePipeline,
        coat: u64,
        partial: u64,
    ) {
        let mut pass = frame.compute(plan.pass);
        if self.emitter_building || self.emitter_refitting {
            let push = TracePush {
                trace: 0,
                frame: partial,
                traced: self.traced_address(),
                sums: 0,
                emitters: self.emitters_address(),
                tree: pass.address(plan.tree),
                sky: 0,
                coat,
                emitter_count: self.emitter_picked,
                refitting: u32::from(self.emitter_refitting),
                probes: 0,
            };
            pass.set_pipeline(pipeline);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch([1, 1, 1]);
        }
    }

    /// Records the micromaps' bake and build passes as `plan` planned them.
    ///
    /// # Panics
    ///
    /// - If the device has no micromaps.
    pub(crate) fn bake(
        &mut self,
        frame: &mut Frame<'_>,
        meshes: &MeshPass,
        plan: MicromapPlan,
        partial: u64,
    ) -> Result<()> {
        let Scene::Queried(Queried {
            micromaps: Some(micromaps),
            ..
        }) = &mut self.scene
        else {
            panic!("only a device with micromaps bakes");
        };
        let (baking, building, opacity) = plan;
        // The next gather takes the BLASes built over them.
        self.since.pending = true;
        bake(micromaps, frame, meshes, baking, building, opacity, partial)
    }

    /// Returns whether the last committed gather omitted an instance awaiting its hierarchy.
    pub(crate) fn is_partial(&self) -> bool {
        self.since.left_out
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

    /// Returns the TLAS or walked scene-BVH root address, or 0 before the first successful build.
    pub(crate) fn tree_address(&self) -> u64 {
        if let Some(tlas) = self.tlas() {
            tlas.address()
        } else {
            self.walked_parts().map_or(0, |walked| walked.nodes)
        }
    }

    /// Returns the hardware TLAS when tracing through ray queries.
    pub(crate) fn tlas(&self) -> Option<&Tlas> {
        match &self.scene {
            Scene::Queried(queried) => Some(&queried.tlas),
            Scene::Walked(_) => None,
        }
    }

    /// Returns the walked scene-BVH buffer addresses and transform when walking hierarchies.
    pub(crate) fn walked_parts(&self) -> Option<WalkedParts> {
        match &self.scene {
            Scene::Queried(_) => None,
            Scene::Walked(walked) => Some(WalkedParts {
                nodes: table_address(&walked.node_table),
                instances: table_address(&walked.instance_table),
                instance_count: walked.instances.len() as u32,
                parts: table_address(&walked.part_table),
                center: walked.scene.center,
                rows: walked.scene.rows,
            }),
        }
    }

    /// Returns shader-ready scene lookup fields for the last committed gather.
    pub(crate) fn data(&self) -> SceneData {
        if let Some(walked) = self.walked_parts() {
            SceneData {
                scene: halves(walked.nodes),
                instances: halves(walked.instances),
                instance_count: walked.instance_count,
                parts: halves(walked.parts),
                center: walked.center,
                rows: walked.rows,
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
fn table_address(table: &Option<(GpuBuffer, usize)>) -> u64 {
    table.as_ref().map_or(0, |(buffer, _)| buffer.address())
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
        assert_eq!(table_address(&None), 0);
    }
}
