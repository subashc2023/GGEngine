//! Meshes: the handles the engine draws with, and their vertices and indices in GPU memory.

use std::collections::VecDeque;
use std::ffi::CString;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gg_core::Result;
use gg_core::math::{Mat4, Vec3, Vec4};
#[cfg(doc)]
use gg_gpu::Format;
use gg_gpu::{ComputePipeline, Device, Faces, GpuBuffer, Pipeline, Texture as GpuTexture};
use tracing::warn;

use crate::ggx_coat::CoatTables;
use crate::traced::Source;
use crate::{Draws, codes, model, shader};

mod casters;
mod cull;
mod draw;
mod lamp_casters;
mod pipelines;
mod registry;
mod scene;
mod streaming;
mod visibility;

pub(crate) use casters::STILL_AFTER;
use cull::RunSlot;
#[cfg(test)]
pub(crate) use cull::SPIRV as CULL_SPIRV;
pub(crate) use cull::{COUNTS, CullBase, CullPlan, CullView, Culling, FIRST, counts};
#[cfg(test)]
pub(crate) use cull::{GATHER_SPIRV, PYRAMID_SPIRV};
pub(crate) use draw::{Casting, FrameData, LodView, Part, Push, Runs, Uploaded, Way, draws_bytes};
pub(crate) use lamp_casters::LampCasters;
use pipelines::Early;
pub(crate) use pipelines::{Variant, VariantMask, VariantRequest, likely_variants, make_variant};
pub(crate) use registry::{Change, Positions, bad_mesh, check, check_lods};
pub use registry::{Lod, Lods, MAX_LEVELS, Mesh, MeshDraw, Meshes};
pub(crate) use scene::Change as SceneChange;
pub use scene::Scene;
use streaming::{
    Item, MaterialTable, MeshletTable, PlacedMeshlets, StandIns, TextureSlot, TextureSlotTable,
};
#[cfg(test)]
pub(crate) use visibility::SPIRV as VISIBILITY_SPIRV;
pub(crate) use visibility::{Layered, Motion, Normals, Shaded};

/// How many consecutive committed frames a GPU table stays at or below half capacity before
/// opportunistically shrinking on the next prepare.
pub(crate) const TABLE_SHRINK_WINDOW: u32 = 128;

/// A GPU table buffer with transactional growth, skip-run retention, and windowed shrinking.
///
/// Pre-acquire growth and shrinking allocate into `staged` while keeping `active` intact so
/// skipped frames never discard the last begun frame's table. Committing after upload promotes
/// `staged` into `active`. After [`TABLE_SHRINK_WINDOW`] consecutive frames whose peak usage stays
/// at or below half of `active`'s capacity, the next [`StagedTable::prepare`] stages a smaller
/// buffer, swallowing out-of-memory errors so shrinking never skips a frame.
pub(crate) struct StagedTable<B = GpuBuffer> {
    active: Option<(B, usize)>,
    staged: Option<(B, usize)>,
    peak_used: usize,
    window_frames: u32,
    shrink_to: Option<usize>,
    min_slots: usize,
    stride: usize,
}

impl<B> StagedTable<B> {
    /// Creates an empty table with minimum slot count `min_slots` and byte `stride` per slot.
    pub(crate) fn new(min_slots: usize, stride: usize) -> Self {
        assert!(min_slots > 0 && stride > 0);
        Self {
            active: None,
            staged: None,
            peak_used: 0,
            window_frames: 0,
            shrink_to: None,
            min_slots,
            stride,
        }
    }

    /// Prepares the table for `needed` slots using `alloc`, returning whether a `staged` buffer is
    /// ready to replace `active`.
    ///
    /// - When `active` fits `needed`, drops any obsolete `staged` buffer and opportunistically
    ///   allocates a pending `shrink_to` target (swallowing out-of-memory errors).
    /// - When `active` does not fit `needed`, reuses `staged` if it fits within `2x` of the
    ///   power-of-two target, or drops `staged` before allocating so at most two buffers live at
    ///   once during a skip run.
    pub(crate) fn prepare_with(
        &mut self,
        needed: usize,
        mut alloc: impl FnMut(u64) -> Result<B>,
    ) -> Result<bool> {
        if needed == 0 && self.active.is_none() {
            self.staged = None;
            self.shrink_to = None;
            return Ok(false);
        }
        let want = needed.max(self.min_slots).next_power_of_two();
        if let Some((_, active_room)) = self.active
            && active_room >= needed
        {
            if let Some(target) = self.shrink_to {
                if needed > target {
                    self.shrink_to = None;
                    self.staged = None;
                } else if self.staged.as_ref().is_none_or(|&(_, room)| room != target) {
                    self.staged = None;
                    let bytes = (target as u64)
                        .checked_mul(self.stride as u64)
                        .expect("table size fits u64");
                    match alloc(bytes) {
                        Ok(buffer) => self.staged = Some((buffer, target)),
                        Err(error) if error.code() == gg_gpu::codes::GPU_OUT_OF_MEMORY => {
                            self.shrink_to = None;
                        }
                        Err(error) => return Err(error),
                    }
                }
            } else {
                self.staged = None;
            }
            return Ok(self.staged.is_some());
        }
        self.shrink_to = None;
        if self
            .staged
            .as_ref()
            .is_some_and(|&(_, room)| room >= needed && room <= want.saturating_mul(2))
        {
            return Ok(true);
        }
        // Drop any smaller staged buffer before allocating so at most two tables exist at once.
        self.staged = None;
        let bytes = (want as u64)
            .checked_mul(self.stride as u64)
            .expect("table size fits u64");
        let buffer = alloc(bytes)?;
        self.staged = Some((buffer, want));
        Ok(true)
    }

    /// Drops any `staged` buffer without touching `active`.
    pub(crate) fn discard_staged(&mut self) {
        self.staged = None;
    }

    /// Commits a frame that used `used` slots, promoting `staged` to `active` or advancing the
    /// shrink window. Returns whether `active` was replaced.
    pub(crate) fn commit(&mut self, used: usize) -> bool {
        if let Some(staged) = self.staged.take() {
            self.active = Some(staged);
            self.peak_used = 0;
            self.window_frames = 0;
            self.shrink_to = None;
            return true;
        }
        if let Some((_, active_room)) = self.active {
            let needed_pow2 = used.max(self.min_slots).next_power_of_two();
            if needed_pow2 > active_room / 2 || needed_pow2 >= active_room {
                self.peak_used = 0;
                self.window_frames = 0;
                self.shrink_to = None;
            } else {
                self.peak_used = self.peak_used.max(used);
                self.window_frames += 1;
                if self.window_frames >= TABLE_SHRINK_WINDOW {
                    let target = self.peak_used.max(self.min_slots).next_power_of_two();
                    if target <= active_room / 2 && target < active_room {
                        self.shrink_to = Some(target);
                    }
                    self.peak_used = 0;
                    self.window_frames = 0;
                }
            }
        }
        false
    }

    /// Whether a replacement buffer is staged for the next write.
    pub(crate) fn has_staged(&self) -> bool {
        self.staged.is_some()
    }

    /// Whether the active buffer has been allocated.
    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Slot capacity of `active`, or 0 if not yet allocated.
    pub(crate) fn active_room(&self) -> usize {
        self.active.as_ref().map_or(0, |&(_, room)| room)
    }

    /// Slot capacity of `staged`, or 0 if nothing is staged.
    pub(crate) fn staged_room(&self) -> usize {
        self.staged.as_ref().map_or(0, |&(_, room)| room)
    }

    /// Whether writing for `needed` slots requires rewriting the whole table.
    pub(crate) fn needs_rewrite(&self, needed: usize) -> bool {
        self.staged.is_some() || (needed > 0 && self.active_room() < needed)
    }

    /// Borrows the active buffer and its slot capacity.
    pub(crate) fn active(&self) -> Option<&(B, usize)> {
        self.active.as_ref()
    }

    /// Borrows the buffer to write into this frame: `staged` if present, otherwise `active`.
    pub(crate) fn target_mut(&mut self) -> Option<(&mut B, usize)> {
        self.staged
            .as_mut()
            .or(self.active.as_mut())
            .map(|(buffer, room)| (buffer, *room))
    }
}

impl StagedTable<GpuBuffer> {
    /// Prepares a GPU buffer for `needed` slots, naming any new allocation `name`.
    pub(crate) fn prepare(
        &mut self,
        device: &Arc<Device>,
        needed: usize,
        name: &'static str,
    ) -> Result<bool> {
        self.prepare_with(needed, |bytes| GpuBuffer::new(device, bytes, name))
    }

    /// Device address of the active buffer, or 0 if none is allocated.
    pub(crate) fn address(&self) -> u64 {
        self.active.as_ref().map_or(0, |(table, _)| table.address())
    }
}

/// Draws meshes with their shaders into the game's view ([`Format::HDR`]), writing IDs and testing
/// depth.
///
/// It streams meshes and the textures shaders sample to the GPU within a byte budget per frame,
/// and keeps them there.
pub(crate) struct MeshPass {
    device: Arc<Device>,
    /// By handle. `None` for a removed shader.
    shaders: Vec<Option<GpuShader>>,
    early: Early,
    /// By handle, once drawable.
    meshes: Vec<Held<GpuMesh>>,
    /// By monotonic handle.
    textures: Vec<TextureSlot>,
    /// Freed placed GPU textures ready to reuse. Dropped before `stand_ins`.
    free_gpu_textures: Vec<GpuTexture>,
    /// Pre-allocated `Change::Written` textures staged before `Frames::begin`. Dropped before
    /// `stand_ins`.
    staged_written: Vec<(u32, GpuTexture)>,
    /// Retired placed bindless slots `(retired_at_frame, slot)` waiting for GPU completion before
    /// reuse.
    pending_placed_slots: VecDeque<(u64, u32)>,
    /// Reclaimed placed bindless slots ready for pre-acquire `GpuTexture::placed_with_image`.
    reusable_placed_slots: Vec<u32>,
    /// Next unused placed bindless slot (`0..PLACED_TEXTURES`), used when `free_gpu_textures` is
    /// empty.
    next_placed_slot: u32,
    /// Maps monotonic texture handles to physical bindless texture slots (set 0, binding 3).
    texture_slots: TextureSlotTable,
    /// What slots show until their images arrive. Dropped after `textures` and
    /// `free_gpu_textures`, whose slots show them.
    stand_ins: StandIns,
    /// What's streaming, in the order added, each until it's drawable or removed. The queue keeps
    /// its memory, so a frame with nothing to stream allocates nothing.
    streaming: VecDeque<Item>,
    /// The materials models' draws index.
    materials: MaterialTable,
    /// GGX's tables, by which lit shading scales GGX and layers a dielectric's specular over its
    /// diffuse.
    coat: CoatTables,
    /// The most bytes a frame copies ([`Settings::upload_budget`](crate::Settings::upload_budget)),
    /// except for the smallest whole part.
    budget: u64,
    /// The same of what streams alone
    /// ([`Renderer::set_upload_budget`](crate::Renderer::set_upload_budget)).
    streamed_budget: u64,
    /// Culls the frame's opaque runs, and keeps what it culled.
    culling: cull::Culling,
    /// The scene's instances, as the GPU keeps them.
    scene: scene::Kept,
    /// What casts shadows, as the kept maps take it: what changed since the frame they hold, and
    /// what moves.
    casters: casters::Casters,
    /// The kept sprites, as the GPU keeps them.
    kept_sprites: crate::kept_sprites::Table,
    /// Culls the meshlets of the meshes that have them.
    meshlet_table: MeshletTable,
    /// Shades the view from its visibility buffer. `normals` finds the view's normals and motion
    /// there for reflections, and `motion` finds motion alone for ambient occlusion without
    /// reflections. Built lazily on first use.
    shading: Option<ComputePipeline>,
    normals: Option<ComputePipeline>,
    motion: Option<ComputePipeline>,
    /// The shading and normals of what has layers, for frames that show any.
    layered: Option<visibility::Layered>,
    /// By mesh handle, where this frame's skin pass moved the mesh's vertices, or 0 if it didn't.
    /// The mesh's draws read the moved vertices instead. Kept across frames, so it allocates
    /// nothing once grown.
    skinned: Vec<u64>,
    /// The meshes `skinned` holds an address for.
    skinned_set: Vec<u32>,
    pub(crate) lamp_casters: LampCasters,
    /// Whether the last frame's uploads changed what's drawn: a mesh, texture or material came,
    /// changed or went.
    uploaded: bool,
    /// Whether CPU-side uploads or canvas-only texture changes ran since the last full `upload`
    /// consumed them.
    cpu_uploaded: bool,
    /// How many frames' uploads or shader changes have changed what's drawn
    /// ([`changes`](Self::changes)).
    changes: u64,
    /// How many meshes became drawable or went ([`mesh_changes`](Self::mesh_changes)).
    mesh_changes: u64,
    /// How many meshes went or were replaced ([`meshes_gone`](Self::meshes_gone)).
    meshes_gone: u64,
    /// How often a material in use, or a texture that a material samples, changed
    /// ([`surface_changes`](Self::surface_changes)).
    surface_changes: u64,
    /// How often frames wrote into a texture that a material samples
    /// ([`surface_writes`](Self::surface_writes)).
    surface_writes: u64,
    /// How many frames' shaders, scene updates, or origin moves changed what's drawn
    /// ([`scene_changes`](Self::scene_changes)).
    scene_changes: u64,
    /// How far across what came, went, left rest or came to it in the last frame is
    /// ([`stirred`](Self::stirred)).
    stirred: f32,
    /// The regions of a written texture's writes this frame, kept so writes allocate nothing once
    /// grown.
    regions: Vec<([u32; 2], [u32; 2])>,
    /// Whether the last frame's uploads wrote into a texture that a material samples.
    surfaces_written: bool,
    /// Scratch buffer for remapping model draw material handles to table rows before uploading
    /// per-frame `Draws::params`.
    pub(super) params_scratch: Vec<u8>,
    /// Material handles removed in the current frame, reused across frames to avoid allocations.
    pub(super) removed_materials: Vec<u32>,
    /// Whether a run that doesn't fit was warned of ([`drawable`]). Only the first is.
    misfit_warned: AtomicBool,
    /// Whether mid-frame streaming already warned `renderer.streaming_paused` during this OOM
    /// episode; reset once any queued asset becomes drawable.
    streaming_paused_warned: bool,
    /// Whether model meshes keep what the path tracer builds their hierarchies from.
    keeps_sources: bool,
}

/// A run's mesh and shader, if both are drawable and fit each other.
///
/// A world's text, from a peer, a server or a snapshot, can name any mesh, shader and parameters.
/// So the renderer checks each run, of the draws or the scene, before anything reads it:
///
/// - Its mesh and shader are among `meshes` and `shaders`, the renderer's.
/// - Its mesh is of its shader's vertex type, by size.
/// - Its parameters are what its shader takes. `params` holds the frame's run's bytes of
///   parameters and its instances. For the scene's run, it's `None`: each instance holds up to
///   [`MeshDraw::MAX_PARAMS`] bytes, zero-padded, so its shader may take no more.
///
/// A run that fails draws nothing, not even its draws that fit, and the first is warned of with
/// `renderer.bad_draw`, setting `warned`. A run of a streaming or removed mesh, or of a removed
/// shader, draws nothing unwarned.
///
/// The engine checks each of a world's draws itself ([`MeshDraw::check`]) where it hands them to
/// the renderer: its opaque meshes into the scene and its blending meshes into the draws. That
/// check refuses draws through the engine's other shaders, draws whose parameters aren't their
/// shader's size, and model draws naming materials past the run's. A frame's run is checked here
/// only by its total bytes of parameters.
fn drawable<'a>(
    (meshes, shaders): (&'a [Held<GpuMesh>], &'a [Option<GpuShader>]),
    warned: &AtomicBool,
    (mesh, shader): (u32, u32),
    params: Option<(usize, usize)>,
) -> Option<(&'a GpuMesh, &'a GpuShader)> {
    let misfit = |problem: fmt::Arguments<'_>| {
        if !warned.swap(true, Ordering::Relaxed) {
            warn!(
                code = codes::RENDERER_BAD_DRAW.as_str(),
                mesh,
                shader,
                "A run of mesh {mesh} with shader {shader} {problem}, so it draws nothing. Later \
                 runs that don't fit aren't warned of"
            );
        }
    };
    let found = (meshes.get(mesh as usize), shaders.get(shader as usize));
    let (Some(held), Some(added)) = found else {
        misfit(format_args!("names one the renderer wasn't given"));
        return None;
    };
    let (gpu_mesh, gpu_shader) = (held.ready()?, added.as_ref()?);
    let (vertex, takes) = (gpu_mesh.vertex_size, gpu_shader.vertex_size);
    if vertex != takes {
        misfit(format_args!(
            "has vertices of {vertex} bytes, where the shader reads {takes}"
        ));
        return None;
    }
    let takes = gpu_shader.params_size;
    match params {
        Some((bytes, instances)) if bytes != takes * instances => {
            misfit(format_args!(
                "has {bytes} bytes of parameters for {instances} draws, where the shader takes \
                 {takes} each"
            ));
            None
        }
        None if takes > MeshDraw::MAX_PARAMS => {
            misfit(format_args!(
                "holds {} bytes of parameters an instance, where the shader takes {takes}",
                MeshDraw::MAX_PARAMS
            ));
            None
        }
        _ => Some((gpu_mesh, gpu_shader)),
    }
}

pub(super) struct GpuShader {
    /// Retained shader source and modules for lazy per-variant compilation, shared with the thread
    /// that makes pipelines ahead ([`crate::ahead`]).
    source: Arc<shader::Added>,
    /// Variants whose pipelines have been compiled into `pipelines`.
    built: VariantMask,
    /// Compiled pipelines indexed by [`Variant`] discriminant.
    pipelines: [Option<Pipeline>; Variant::COUNT],
    /// Labels its runs of draws in captures.
    label: CString,
    vertex_size: usize,
    params_size: usize,
    /// As [`shader::writes_depth`] says.
    writes_depth: bool,
    /// As [`shader::Added::splits`] says: it draws what blends apart at the view's nearest glass.
    splits: bool,
    /// As [`shader::Added::model`] says: the path tracer traces its draws.
    model: bool,
    /// Whether it's the engine's masked model shader, whose draws the path tracer tests by their
    /// materials' cutoffs.
    masked: bool,
    /// Whether this shader has meshlet modules ([`shader::Added::meshlets`]).
    has_meshlets: bool,
    /// Whether this shader draws on the canvas ([`shader::Added::canvas`]).
    has_canvas: bool,
    /// Whether this shader multiplies through what's behind it ([`shader::Added::through`]).
    has_through: bool,
    /// Whether this shader draws solids' glass back faces ([`shader::Added::backs`]).
    has_backs: bool,
    /// Whether this shader casts passing shadow light ([`shader::Added::passing`]).
    has_passing: bool,
    /// Whether this shader has a cut-out shadow fragment module ([`shader::Added::shadow`]).
    has_shadow: bool,
    /// Whether this shader can draw early normals/motion (depth-writing meshlet model shader).
    has_normals: bool,
    /// Whether this shader uses derivative-scaled variants on this device.
    scales: bool,
    /// Whether this shader's fragment shader can discard fragments ([`shader::Added::discards`]).
    discards: bool,
    /// Whether it's a model shader for materials with layers ([`shader::Added::layered`]).
    layered: bool,
}

impl GpuShader {
    /// Whether its runs are culled, as their draws are batched ([`shader::batched`]).
    ///
    /// Those of one that doesn't write depth, glass's, draw with what blends.
    pub(super) fn culled(&self) -> bool {
        self.writes_depth || self.has_through || self.has_backs
    }

    /// Whether its culled runs participate in early depth prepasses and `EQUAL` depth reuse.
    ///
    /// Shaders that write depth without discarding, and those with a matching cut-out shadow/depth
    /// fragment shader (`model masked`, `sprite cut`), match their prepass depth exactly. Custom
    /// opaque shaders that discard in `fragment_main` without a depth cutout skip the prepass.
    pub(super) fn prepass_depth(&self) -> bool {
        self.writes_depth && (!self.discards || self.has_shadow)
    }

    /// Whether it's the shader of glass that bends light, which draws its solids' back faces apart
    /// and writes depth while it blends.
    pub(super) fn refracts(&self) -> bool {
        self.has_backs
    }

    /// Whether it casts what it lets through of the shadows' light, into their maps of it, as
    /// glass's shaders do ([`shader::Added::passing`]).
    pub(super) fn passes_light(&self) -> bool {
        self.has_passing
    }

    /// Whether it draws nearest glass depth ([`Way::GlassDepth`]), and its normals
    /// ([`Way::GlassFront`]).
    pub(super) fn has_glass_depth(&self) -> bool {
        self.has_through || self.has_backs
    }

    /// Resolves the [`Variant`] drawn for `(way, by_meshlets, biased, depth_equal)`, or `None` if
    /// this shader skips that draw.
    pub(super) fn variant_for(
        &self,
        way: Way,
        by_meshlets: bool,
        biased: bool,
        depth_equal: bool,
    ) -> Option<Variant> {
        let meshlets = by_meshlets && self.has_meshlets;
        let scaled = biased && self.scales;
        match way {
            Way::Shaded {
                beside_visibility, ..
            } => {
                if beside_visibility && meshlets {
                    return None;
                }
                if depth_equal && self.prepass_depth() {
                    Some(match (meshlets, scaled) {
                        (false, false) => Variant::ShadedEqual,
                        (false, true) => Variant::ShadedEqualScaled,
                        (true, false) => Variant::MeshletShadedEqual,
                        (true, true) => Variant::MeshletShadedEqualScaled,
                    })
                } else {
                    Some(match (meshlets, scaled) {
                        (false, false) => Variant::Shaded,
                        (false, true) => Variant::ShadedScaled,
                        (true, false) => Variant::MeshletShaded,
                        (true, true) => Variant::MeshletShadedScaled,
                    })
                }
            }
            Way::Shadows(_) => {
                if !self.writes_depth {
                    return None;
                }
                Some(if meshlets {
                    Variant::MeshletShadow
                } else {
                    Variant::Shadow
                })
            }
            Way::Depth { beside_visibility } => {
                if !self.prepass_depth() || (beside_visibility && meshlets) {
                    return None;
                }
                let scaled_depth = scaled && self.has_shadow;
                Some(match (meshlets, scaled_depth) {
                    (false, false) => Variant::Depth,
                    (false, true) => Variant::DepthScaled,
                    (true, false) => Variant::MeshletDepth,
                    (true, true) => Variant::MeshletDepthScaled,
                })
            }
            Way::Normals { beside_visibility } => {
                if !self.has_normals || (beside_visibility && meshlets) {
                    return None;
                }
                Some(match (meshlets, scaled) {
                    (false, false) => Variant::Normals,
                    (false, true) => Variant::NormalsScaled,
                    (true, false) => Variant::MeshletNormals,
                    (true, true) => Variant::MeshletNormalsScaled,
                })
            }
            Way::Motion { beside_visibility } => {
                if !self.has_normals || (beside_visibility && meshlets) {
                    return None;
                }
                let scaled_motion = scaled && self.has_shadow;
                Some(match (meshlets, scaled_motion) {
                    (false, false) => Variant::Motion,
                    (false, true) => Variant::MotionScaled,
                    (true, false) => Variant::MeshletMotion,
                    (true, true) => Variant::MeshletMotionScaled,
                })
            }
            Way::BackFaces => {
                if !self.prepass_depth() {
                    return None;
                }
                let scaled_depth = scaled && self.has_shadow;
                Some(if scaled_depth {
                    Variant::DepthScaled
                } else {
                    Variant::Depth
                })
            }
            Way::Visibility => meshlets.then_some(Variant::Visibility),
            Way::Canvas => self.has_canvas.then_some(Variant::Canvas),
            Way::GlassBacks => self.has_backs.then_some(Variant::Backs),
            Way::GlassBeyond => self.has_backs.then_some(Variant::Beyond),
            Way::Passing(_) => self.has_passing.then_some(Variant::Passing),
            Way::GlassDepth => self.has_glass_depth().then_some(Variant::GlassDepth),
            Way::GlassFront => self.has_glass_depth().then_some(Variant::GlassFront),
        }
    }

    /// Resolves the [`Variant::Through`] / [`Variant::ThroughScaled`] pre-pass drawn before
    /// [`Way::Shaded`], if any.
    pub(super) fn through_variant(
        &self,
        way: Way,
        by_meshlets: bool,
        biased: bool,
    ) -> Option<Variant> {
        let meshlets = by_meshlets && self.has_meshlets;
        if !matches!(way, Way::Shaded { .. }) || !self.has_through || meshlets {
            return None;
        }
        let scaled = biased && self.scales;
        Some(if scaled {
            Variant::ThroughScaled
        } else {
            Variant::Through
        })
    }

    /// Returns the compiled [`Pipeline`] for `variant`.
    ///
    /// # Panics
    ///
    /// - If `variant` was not prepared before the frame began.
    pub(super) fn pipeline(&self, variant: Variant) -> &Pipeline {
        self.pipelines[variant as usize]
            .as_ref()
            .unwrap_or_else(|| {
                panic!(
                    "shader {:?} variant {variant:?} was not prepared before frame",
                    self.source.name
                )
            })
    }
}

struct GpuMesh {
    vertices: GpuBuffer,
    /// Every level's indices.
    indices: GpuBuffer,
    /// Where each level is in `indices`, and the sphere that picks among them. A mesh added without
    /// levels has one: all its indices.
    lods: Lods,
    vertex_size: usize,
    /// Where its meshlets are in the table, for a model's mesh that has them.
    meshlets: Option<PlacedMeshlets>,
    /// Total meshlets allocated for this mesh in [`MeshletTable`], or 0 if it has none.
    meshlet_count: u32,
    /// For a skinned model's mesh, its vertex count, which the skin pass moves.
    skinned: Option<u32>,
    /// For a model's mesh, its positions, which the path tracer reads in place.
    positions: Option<Positions>,
    /// What the path tracer builds its hierarchy from, for such a mesh of a pass that keeps them
    /// ([`MeshPass::new`]), until the tracer takes it.
    source: Option<Box<Source>>,
}

impl GpuMesh {
    /// Mean LOD-0 triangle area in mesh space, or `0.0` for non-model meshes.
    pub(super) fn mean_tri_area(&self) -> f32 {
        self.positions.map_or(0.0, |p| p.mean_tri_area)
    }
}

/// What the pass holds for a mesh handle: nothing while it streams, what it draws with, or nothing
/// once removed.
enum Held<T> {
    Waiting,
    Ready(T),
    Removed,
}

impl<T> Held<T> {
    fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(ready) => Some(ready),
            Self::Waiting | Self::Removed => None,
        }
    }
}

impl MeshPass {
    /// A pass copying at most `budget` bytes a frame, with the pipelines of `shaders` made
    /// ([`Settings::shaders`](crate::Settings::shaders)).
    ///
    /// With `keeps_sources`, each model mesh keeps its [`Source`] from when it streams
    /// until [`drop_traced_source`](Self::drop_traced_source): for a renderer that traces paths
    /// without ray queries.
    pub(crate) fn new(
        device: &Arc<Device>,
        budget: u64,
        shaders: &[&str],
        keeps_sources: bool,
    ) -> Result<Self> {
        let early = Early::new(device, shaders)?;
        Ok(Self {
            device: device.clone(),
            shaders: Vec::new(),
            early,
            meshes: Vec::new(),
            textures: Vec::new(),
            free_gpu_textures: Vec::new(),
            staged_written: Vec::new(),
            pending_placed_slots: VecDeque::new(),
            reusable_placed_slots: Vec::new(),
            next_placed_slot: 0,
            texture_slots: TextureSlotTable::new(),
            stand_ins: StandIns::new(device)?,
            streaming: VecDeque::new(),
            materials: MaterialTable::default(),
            coat: CoatTables::new(device)?,
            budget,
            streamed_budget: budget,
            culling: cull::Culling::new(),
            shading: None,
            normals: None,
            motion: None,
            layered: None,
            scene: scene::Kept::default(),
            casters: casters::Casters::default(),
            kept_sprites: crate::kept_sprites::Table::default(),
            meshlet_table: MeshletTable::default(),
            skinned: Vec::new(),
            skinned_set: Vec::new(),
            lamp_casters: LampCasters::default(),
            uploaded: false,
            cpu_uploaded: false,
            changes: 0,
            mesh_changes: 0,
            meshes_gone: 0,
            surface_changes: 0,
            surface_writes: 0,
            scene_changes: 0,
            stirred: 0.0,
            regions: Vec::new(),
            surfaces_written: false,
            params_scratch: Vec::new(),
            removed_materials: Vec::new(),
            misfit_warned: AtomicBool::new(false),
            streaming_paused_warned: false,
            keeps_sources,
        })
    }

    pub(crate) fn has_cull_base(&self) -> bool {
        self.culling.has_base()
    }

    pub(crate) fn has_cull_meshlets(&self) -> bool {
        self.culling.has_meshlets()
    }

    pub(crate) fn install_cull_base(&mut self, base: CullBase) {
        self.culling.install_base(base);
    }

    pub(crate) fn install_cull_meshlets(&mut self, meshlets: ComputePipeline) {
        self.culling.install_meshlets(meshlets);
    }

    pub(crate) fn has_shading(&self) -> bool {
        self.shading.is_some()
    }

    pub(crate) fn has_normals(&self) -> bool {
        self.normals.is_some()
    }

    pub(crate) fn has_layered(&self) -> bool {
        self.layered.is_some()
    }

    pub(crate) fn has_motion(&self) -> bool {
        self.motion.is_some()
    }

    pub(crate) fn install_shading(&mut self, pipeline: ComputePipeline) {
        self.shading = Some(pipeline);
    }

    pub(crate) fn install_normals(&mut self, pipeline: ComputePipeline) {
        self.normals = Some(pipeline);
    }

    pub(crate) fn install_layered(&mut self, pipelines: visibility::Layered) {
        self.layered = Some(pipelines);
    }

    pub(crate) fn install_motion(&mut self, pipeline: ComputePipeline) {
        self.motion = Some(pipeline);
    }

    /// Skinned mesh `index`'s vertices and their count, if drawable. The address is the mesh's
    /// buffer's, which starts with its header, as its own draws read it.
    pub(crate) fn skinned_mesh(&self, index: u32) -> Option<(u64, u32)> {
        let mesh = self.meshes.get(index as usize)?.ready()?;
        Some((mesh.vertices.address(), mesh.skinned?))
    }

    /// Has this frame's draws of each mesh in `moved` read its vertices at the address beside it.
    ///
    /// The skin pass moved the vertices there, starting with the mesh's header. The other meshes'
    /// draws read their own vertices.
    pub(crate) fn set_skinned(&mut self, moved: impl Iterator<Item = (u32, u64)>) {
        for index in self.skinned_set.drain(..) {
            self.skinned[index as usize] = 0;
        }
        for (index, address) in moved {
            let at = index as usize;
            if self.skinned.len() <= at {
                self.skinned.resize(at + 1, 0);
            }
            self.skinned[at] = address;
            self.skinned_set.push(index);
        }
    }

    /// Where mesh `index`'s draws read its vertices this frame: where the skin pass moved them, or
    /// its own buffer.
    fn vertices_address(&self, index: u32, mesh: &GpuMesh) -> u64 {
        match self.skinned.get(index as usize) {
            Some(&moved) if moved != 0 => moved,
            _ => mesh.vertices.address(),
        }
    }

    /// Moves the scene's records into a frame whose origin is `by` past the last frame's
    /// ([`Kept::moved`](scene::Kept::moved)).
    pub(crate) fn moved(&mut self, by: Vec3) {
        if by != Vec3::ZERO {
            self.scene.moved(by);
            self.scene_changes += 1;
        }
    }

    /// Whether the last frame's uploads changed what's drawn: a mesh, texture or material came,
    /// changed or went.
    pub(crate) fn uploaded(&self) -> bool {
        self.uploaded
    }

    /// Whether they changed what surfaces give off or send on: as [`uploaded`](Self::uploaded) says, or by
    /// writing into a texture that a material samples.
    pub(crate) fn surfaces_uploaded(&self) -> bool {
        self.uploaded || self.surfaces_written
    }

    /// Whether any material has a clearcoat, which paths traced then trace.
    pub(crate) fn has_clearcoats(&self) -> bool {
        self.materials.entries.iter().any(model::Entry::is_coated)
    }

    /// Whether any material has a sheen or lets diffuse light through, which paths traced then trace.
    pub(crate) fn has_cloth(&self) -> bool {
        (self.materials.entries.iter()).any(|entry| entry.is_cloth() || entry.is_translucent())
    }

    /// How many uploads or shader changes have changed what's drawn: while it holds, so do the
    /// meshes, shaders, textures and materials.
    pub(crate) fn changes(&self) -> u64 {
        self.changes
    }

    /// How many meshes became drawable, or went.
    pub(crate) fn mesh_changes(&self) -> u64 {
        self.mesh_changes
    }

    /// How many meshes went, or were replaced.
    pub(crate) fn meshes_gone(&self) -> u64 {
        self.meshes_gone
    }

    /// How often what surfaces are made of changed: a material in use, or a texture that a material
    /// samples. Pages of glyphs, maps and other textures that only sprites show don't count. Nor does a
    /// write into one that frames wrote into lately, such as a screen that plays.
    pub(crate) fn surface_changes(&self) -> u64 {
        self.surface_changes
    }

    /// How often frames wrote into a texture that a material samples.
    pub(crate) fn surface_writes(&self) -> u64 {
        self.surface_writes
    }

    /// How many frames' shaders, scene updates, or origin moves have changed what's drawn.
    pub(crate) fn scene_changes(&self) -> u64 {
        self.scene_changes
    }

    /// Whether `changes` may swap most of the scene for something else.
    pub(crate) fn scene_may_be_replaced(&self, changes: &[SceneChange]) -> bool {
        self.scene.may_be_replaced(changes)
    }

    /// Whether the frame's changes did ([`scene::Kept::replaced`]).
    pub(crate) fn scene_replaced(&self) -> bool {
        self.scene.replaced()
    }

    /// The greatest radius, in world units, of the traced instances that they brought or took, or that
    /// left where they held still or came to rest, times [`Moved::One::stirs`](scene::Moved::One::stirs). 0
    /// for none. What goes on moving isn't among them.
    pub(crate) fn stirred(&self) -> f32 {
        self.stirred
    }

    /// A fingerprint of each of the scene's traced instances, in order: its mesh, shader, place and
    /// parameters, which name its material. The same prefab spawned again at the same place has the same.
    pub(crate) fn standing(&self) -> Vec<u64> {
        let instances = self.scene.instances();
        let traced = instances.filter(|(run, ..)| self.traced_shader(run.shader).is_some());
        let mut standing: Vec<u64> = traced
            .map(|(run, at, params)| {
                let what = [run.mesh, run.shader, u32::from(run.faces == Faces::Both)];
                let place = at.to_cols_array().map(f32::to_bits);
                let words = what
                    .iter()
                    .chain(&place)
                    .chain(bytemuck::cast_slice(params));
                // FNV-1a by words, whose high bits then mix into the low ones.
                words.fold(0xCBF2_9CE4_8422_2325, |hash: u64, &word| {
                    let hash = (hash ^ u64::from(word)).wrapping_mul(0x0000_0100_0000_01B3);
                    hash ^ hash >> 32
                })
            })
            .collect();
        standing.sort_unstable();
        standing
    }

    /// The per-frame byte budget for streaming buffers and textures to the GPU, as set for the run.
    pub(crate) fn upload_budget(&self) -> u64 {
        self.budget
    }

    /// Has frames stream at most `bytes` each of meshes and textures from now on.
    pub(crate) fn set_streamed_budget(&mut self, bytes: u64) {
        self.streamed_budget = bytes;
    }

    /// What the path tracer reads of drawable model mesh `index`.
    pub(crate) fn traced_mesh(&self, index: u32) -> Option<TracedMesh<'_>> {
        let mesh = self.meshes.get(index as usize)?.ready()?;
        let level = mesh.lods.levels.first()?;
        Some(TracedMesh {
            vertices: &mesh.vertices,
            indices: &mesh.indices,
            first_index: level.start,
            triangles: level.count / 3,
            positions: mesh.positions?,
            skinned: mesh.skinned.is_some(),
        })
    }

    /// Borrows drawable mesh `index`'s hierarchy source if it is still retained.
    pub(crate) fn traced_source(&self, index: u32) -> Option<&Source> {
        let mesh = self.meshes.get(index as usize)?.ready()?;
        mesh.source.as_deref()
    }

    /// Releases drawable mesh `index`'s hierarchy source once its hierarchy is built and copied.
    pub(crate) fn drop_traced_source(&mut self, index: u32) {
        if let Some(Held::Ready(mesh)) = self.meshes.get_mut(index as usize) {
            mesh.source = None;
        }
    }

    /// Whether any glass draw in `draws` or the retained scene uses a rough glass material after
    /// applying `pending` material changes.
    pub(crate) fn rough_glass(&self, draws: &Draws, pending: &[model::Change]) -> bool {
        let is_rough = |handle: u32| -> bool {
            for change in pending.iter().rev() {
                match change {
                    model::Change::Set(index, entry) if *index == handle => {
                        return entry.is_rough_glass();
                    }
                    model::Change::Removed(index) if *index == handle => return false,
                    _ => {}
                }
            }
            self.materials
                .entry(handle)
                .is_some_and(model::Entry::is_rough_glass)
        };
        let passes_light = |shader: u32| -> Option<&GpuShader> {
            self.shaders
                .get(shader as usize)
                .and_then(Option::as_ref)
                .filter(|s| s.passes_light())
        };
        for run in draws.runs.iter().filter(|run| run.particles.is_none()) {
            let Some(shader) = passes_light(run.shader) else {
                continue;
            };
            let stride = shader.params_size;
            let count = run.instances.len();
            if stride < 4 || run.params.len() != stride * count {
                continue;
            }
            let params = &draws.params[run.params.clone()];
            for i in 0..count {
                let at = i * stride;
                let handle = u32::from_ne_bytes(
                    params[at..at + 4]
                        .try_into()
                        .expect("glass params hold a 4-byte material handle"),
                );
                if is_rough(handle) {
                    return true;
                }
            }
        }
        for run in self.scene.runs() {
            let Some(shader) = passes_light(run.shader) else {
                continue;
            };
            if shader.params_size < 4 {
                continue;
            }
            if self.scene.params(run).any(|params| is_rough(params[0])) {
                return true;
            }
        }
        false
    }

    /// Returns shader `shader` if it is one of the engine's model shaders whose instances trace.
    fn traced_shader(&self, shader: u32) -> Option<&GpuShader> {
        (self.shaders.get(shader as usize))
            .and_then(Option::as_ref)
            .filter(|shader| shader.model)
    }

    /// Writes a byte fingerprint of `draws`'s traced model runs into `out`, and says how many instances
    /// they have.
    pub(crate) fn traced_draws(&self, draws: &Draws, out: &mut Vec<u8>) -> usize {
        out.clear();
        let mut instances = 0;
        for run in draws.runs.iter().filter(|run| run.particles.is_none()) {
            if self.traced_shader(run.shader).is_none() {
                continue;
            }
            let transforms = &draws.transforms[run.instances.clone()];
            let params = &draws.params[run.params.clone()];
            instances += transforms.len();
            let faces = u32::from(run.faces == Faces::Both);
            let counts = [transforms.len(), params.len()].map(|count| count as u32);
            let head = [run.mesh, run.shader, faces, counts[0], counts[1]];
            out.extend_from_slice(bytemuck::cast_slice(&head));
            out.extend_from_slice(bytemuck::cast_slice(transforms));
            out.extend_from_slice(params);
        }
        instances
    }

    /// Upper-bounds total traced model instances across the retained scene and `draws`.
    pub(crate) fn traced_instance_bound(&self, draws: &Draws) -> usize {
        let scene: usize = self
            .scene
            .runs()
            .iter()
            .filter(|run| self.traced_shader(run.shader).is_some())
            .map(|run| run.count as usize)
            .sum();
        let frame: usize = draws
            .runs
            .iter()
            .filter(|run| run.particles.is_none())
            .filter_map(|run| {
                let shader = self.traced_shader(run.shader)?;
                (run.params.len() == shader.params_size * run.instances.len())
                    .then_some(run.instances.len())
            })
            .sum();
        scene.saturating_add(frame)
    }

    /// Returns whether `pred` holds for any traced model mesh handle in the scene or `draws`.
    pub(crate) fn traced_mesh_handles(
        &self,
        draws: &Draws,
        mut pred: impl FnMut(u32) -> bool,
    ) -> bool {
        for run in self.scene.runs() {
            if self.traced_shader(run.shader).is_some() && pred(run.mesh) {
                return true;
            }
        }
        for run in draws.runs.iter().filter(|run| run.particles.is_none()) {
            let Some(shader) = self.traced_shader(run.shader) else {
                continue;
            };
            if run.params.len() != shader.params_size * run.instances.len() {
                continue;
            }
            if pred(run.mesh) {
                return true;
            }
        }
        false
    }

    /// Upper-bounds emitting triangles across `instances` for arena sizing.
    pub(crate) fn traced_instances_emitters(&self, instances: &[TracedInstance]) -> u64 {
        let mut total = 0u64;
        for inst in instances.iter().filter(|inst| inst.glows) {
            if let Some(mesh) = self.traced_mesh(inst.mesh) {
                total = total.saturating_add(u64::from(mesh.triangles));
            }
        }
        total
    }

    /// Remaps model runs' material handles in `draws.params` to their GPU table rows.
    ///
    /// Returns `&draws.params` without copying when no run uses a model shader. Otherwise copies
    /// into [`params_scratch`](Self::params_scratch) and patches bytes `0..4` of each model
    /// instance's parameters with its resolved material table row.
    pub(super) fn remap_draw_params<'a>(&'a mut self, draws: &'a Draws) -> &'a [u8] {
        let has_model = draws.runs.iter().any(|run| {
            run.particles.is_none()
                && self
                    .shaders
                    .get(run.shader as usize)
                    .and_then(Option::as_ref)
                    .is_some_and(|s| s.model)
        });
        if !has_model {
            return &draws.params;
        }
        self.params_scratch.clear();
        self.params_scratch.extend_from_slice(&draws.params);
        for run in &draws.runs {
            if run.particles.is_some() {
                continue;
            }
            let Some(shader) = self
                .shaders
                .get(run.shader as usize)
                .and_then(Option::as_ref)
                .filter(|s| s.model)
            else {
                continue;
            };
            let stride = shader.params_size;
            let count = run.instances.len();
            if stride < 4 || run.params.len() != stride * count {
                continue;
            }
            let slice = &mut self.params_scratch[run.params.clone()];
            for i in 0..count {
                let at = i * stride;
                let handle = u32::from_ne_bytes(
                    slice[at..at + 4]
                        .try_into()
                        .expect("model params hold a 4-byte material handle"),
                );
                let row = self.materials.row(handle);
                slice[at..at + 4].copy_from_slice(&row.to_ne_bytes());
            }
        }
        &self.params_scratch
    }

    /// Upper-bounds emitting triangles in the retained scene for arena sizing.
    pub(crate) fn traced_scene_emitters(&self) -> u64 {
        let glows = |material: u32| {
            let entry = self.materials.entry(material);
            entry.is_some_and(model::Entry::glows)
        };
        let mut total = 0u64;
        for (run, _, params) in self.scene.instances() {
            if self.traced_shader(run.shader).is_none() {
                continue;
            }
            let drawn = model::model_draw(params);
            if (glows(drawn.material) || drawn.emissive != Vec3::ZERO)
                && let Some(mesh) = self.traced_mesh(run.mesh)
            {
                total = total.saturating_add(u64::from(mesh.triangles));
            }
        }
        total
    }

    /// Upper-bounds emitting triangles in per-frame `draws` for arena sizing.
    pub(crate) fn traced_frame_emitters(&self, draws: &Draws) -> u64 {
        let glows = |material: u32| {
            let entry = self.materials.entry(material);
            entry.is_some_and(model::Entry::glows)
        };
        let mut total = 0u64;
        for run in draws.runs.iter().filter(|run| run.particles.is_none()) {
            let Some(shader) = self.traced_shader(run.shader) else {
                continue;
            };
            if run.params.len() != shader.params_size * run.instances.len() {
                continue;
            }
            let Some(mesh) = self.traced_mesh(run.mesh) else {
                continue;
            };
            let params = &draws.params[run.params.clone()];
            for i in 0..run.instances.len() {
                let drawn = model::model_draw(&params[i * shader.params_size..]);
                if glows(drawn.material) || drawn.emissive != Vec3::ZERO {
                    total = total.saturating_add(u64::from(mesh.triangles));
                }
            }
        }
        total
    }

    /// Builds a [`TracedInstance`] from a model run's shader, mesh, faces, transform, and params.
    fn traced_instance(
        &self,
        mesh: u32,
        shader: &GpuShader,
        faces: Faces,
        transform: Mat4,
        params: &[u8],
    ) -> TracedInstance {
        let drawn = model::model_draw(params);
        let entry = self.materials.entry(drawn.material);
        let through = entry.is_some_and(model::Entry::lets_light_through);
        let glows = entry.is_some_and(model::Entry::glows);
        // Rays leave a solid's glass through its back faces, whatever its sides.
        let solid = entry.is_some_and(model::Entry::is_solid);
        TracedInstance {
            mesh,
            transform,
            material: self.materials.row(drawn.material),
            tint: drawn.tint,
            emissive: drawn.emissive,
            both_faces: faces == Faces::Both || solid,
            tested: shader.masked || through,
            masked: shader.masked && !through,
            glows: glows || drawn.emissive != Vec3::ZERO,
        }
    }

    /// Fills `out` with traced model instances from the retained scene.
    pub(crate) fn traced_scene_instances(&self, out: &mut Vec<TracedInstance>) {
        out.clear();
        for (run, transform, params) in self.scene.instances() {
            if let Some(shader) = self.traced_shader(run.shader) {
                out.push(self.traced_instance(run.mesh, shader, run.faces, transform, params));
            }
        }
    }

    /// Fills `out` with traced model instances from per-frame `draws`.
    pub(crate) fn traced_frame_instances(&self, draws: &Draws, out: &mut Vec<TracedInstance>) {
        out.clear();
        for run in draws.runs.iter().filter(|run| run.particles.is_none()) {
            let Some(shader) = self.traced_shader(run.shader) else {
                continue;
            };
            // A run of other parameters draws nothing ([`drawable`]), so it isn't traced either.
            if run.params.len() != shader.params_size * run.instances.len() {
                continue;
            }
            let params = &draws.params[run.params.clone()];
            for (i, &transform) in draws.transforms[run.instances.clone()].iter().enumerate() {
                let at = i * shader.params_size;
                out.push(self.traced_instance(
                    run.mesh,
                    shader,
                    run.faces,
                    transform,
                    &params[at..],
                ));
            }
        }
    }
    /// Number of retained scene slots currently tracked (up to the last live slot).
    pub(crate) fn scene_slots(&self) -> usize {
        self.scene.slot_count()
    }
}

/// What the path tracer reads of a drawable model mesh: its buffers, its level 0's indices, its
/// positions, and whether it is skinned.
pub(crate) struct TracedMesh<'a> {
    pub(crate) vertices: &'a GpuBuffer,
    pub(crate) indices: &'a GpuBuffer,
    pub(crate) first_index: u32,
    pub(crate) triangles: u32,
    pub(crate) positions: Positions,
    pub(crate) skinned: bool,
}

/// An instance the path tracer traces: its mesh, transform, material, tint and emissive.
///
/// It also has whether rays find its back faces, and whether they test what they find of it, as
/// its material masks or lets light through. `masked` says whether that test is the mask alone,
/// and `glows` whether its material or its own emissive gives off light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TracedInstance {
    pub(crate) mesh: u32,
    pub(crate) transform: Mat4,
    pub(crate) material: u32,
    pub(crate) tint: Vec4,
    pub(crate) emissive: Vec3,
    pub(crate) both_faces: bool,
    pub(crate) tested: bool,
    pub(crate) masked: bool,
    pub(crate) glows: bool,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod staged_table_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gg_core::Error;

    use super::{StagedTable, TABLE_SHRINK_WINDOW};

    struct FakeBuf {
        bytes: u64,
        live: Rc<Cell<usize>>,
    }

    impl Drop for FakeBuf {
        fn drop(&mut self) {
            self.live.set(self.live.get() - 1);
        }
    }

    fn oom() -> Error {
        Error::new(gg_gpu::codes::GPU_OUT_OF_MEMORY, "simulated oom")
    }

    fn make_buf(live: &Rc<Cell<usize>>, peak: &Cell<usize>, bytes: u64) -> FakeBuf {
        let now = live.get() + 1;
        live.set(now);
        peak.set(peak.get().max(now));
        FakeBuf {
            bytes,
            live: Rc::clone(live),
        }
    }

    /// The next upload writes the chosen buffer, which has 16 bytes per slot.
    fn target(table: &mut StagedTable<FakeBuf>, slots: usize) {
        let (buffer, room) = table.target_mut().expect("a buffer to write");
        assert_eq!((room, buffer.bytes), (slots, slots as u64 * 16));
    }

    /// Growth over skipped frames keeps the last committed table and at most one replacement.
    #[test]
    fn skip_run_growth_never_holds_three_buffers() {
        let live = Rc::new(Cell::new(0));
        let peak = Cell::new(0);
        let alloc = |bytes| Ok(make_buf(&live, &peak, bytes));
        let mut table = StagedTable::new(64, 16);

        assert!(
            !table
                .prepare_with(0, |_| panic!("nothing to write"))
                .unwrap()
        );
        assert!(table.target_mut().is_none());
        assert!(table.needs_rewrite(32));
        assert!(table.prepare_with(32, alloc).unwrap());
        assert!(table.commit(32));
        target(&mut table, 64);
        assert_eq!(live.get(), 1);

        // A staged buffer up to twice the rounded request can be reused after a skipped frame.
        for (needed, slots, reuse) in [
            (100, 128, false),
            (120, 128, true),
            (500, 512, false),
            (200, 512, true),
            (100, 128, false),
        ] {
            let prepared = table.prepare_with(needed, |bytes| {
                assert!(!reuse, "the staged buffer fits {needed} slots");
                alloc(bytes)
            });
            assert!(prepared.unwrap());
            assert_eq!((table.active_room(), table.staged_room()), (64, slots));
            target(&mut table, slots);
            assert_eq!((live.get(), peak.get()), (2, 2));
        }

        // Returning to an ordinary frame and explicitly discarding a staging buffer both
        // leave the last committed buffer ready for writes.
        assert!(!table.prepare_with(40, |_| panic!("active fits")).unwrap());
        assert!(!table.needs_rewrite(40));
        assert!(!table.has_staged());
        target(&mut table, 64);
        assert_eq!(live.get(), 1);
        assert!(table.prepare_with(200, alloc).unwrap());
        assert_eq!(live.get(), 2);
        table.discard_staged();
        assert_eq!(live.get(), 1);
        target(&mut table, 64);

        // Unlike an optional shrink, a failed growth must fail the frame.
        let error = table.prepare_with(200, |_| Err(oom())).expect_err("growth");
        assert_eq!(error.code(), gg_gpu::codes::GPU_OUT_OF_MEMORY);
        assert_eq!(table.active_room(), 64);
        assert!(!table.has_staged());
        target(&mut table, 64);
    }

    /// Shrinking uses the highest demand in a full window of consecutive light frames.
    #[test]
    fn shrink_window_arms_and_swallows_oom() {
        let live = Rc::new(Cell::new(0));
        let peak = Cell::new(0);
        let alloc = |bytes| Ok(make_buf(&live, &peak, bytes));
        let mut table = StagedTable::new(64, 16);
        assert!(table.prepare_with(500, alloc).unwrap());
        assert!(table.commit(500));
        let frame = |table: &mut StagedTable<FakeBuf>, used| {
            assert!(
                !table
                    .prepare_with(used, |_| panic!("early shrink"))
                    .unwrap()
            );
            assert!(!table.commit(used));
        };

        // Just over half resets the window. Half counts toward it and sets the peak.
        for _ in 1..TABLE_SHRINK_WINDOW {
            frame(&mut table, 10);
        }
        frame(&mut table, 257);
        frame(&mut table, 256);
        for _ in 1..TABLE_SHRINK_WINDOW {
            frame(&mut table, 10);
        }
        let mut requested = None;
        let shrink = table.prepare_with(10, |bytes| {
            requested = Some(bytes);
            Err(oom())
        });
        assert_eq!(requested, Some(256 * 16));
        assert!(!shrink.unwrap());
        assert!(!table.has_staged());
        target(&mut table, 512);

        // The failed shrink waits a whole new window before trying again.
        for _ in 0..TABLE_SHRINK_WINDOW {
            frame(&mut table, 10);
        }
        assert!(table.prepare_with(10, alloc).unwrap());
        assert_eq!((table.active_room(), table.staged_room()), (512, 64));
        assert!(table.needs_rewrite(10));
        target(&mut table, 64);
        assert!(table.commit(10));
        assert!(!table.needs_rewrite(10));
        assert_eq!(table.active_room(), 64);
        assert_eq!(live.get(), 1);
    }
}
