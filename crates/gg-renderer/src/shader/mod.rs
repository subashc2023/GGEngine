//! Shaders: Slang compiled to SPIR-V by slangc.
//!
//! slangc compiles games' shaders as they're added, and the engine's as it builds. Each shader
//! draws meshes of one vertex type in the game's view.

// `ShaderData` promises that a type's every byte is set, for the bytes the GPU is given.
#[allow(unsafe_code)]
mod data;
mod spirv;

use std::any::type_name;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Instant, SystemTime};

use gg_core::math::Vec2;
use gg_core::{Error, Result};
use gg_gpu::{Blend, SAMPLERS, TEXTURES};
use tracing::{debug, warn};

use crate::model::{self, AlphaMode};
use crate::packed::PackedVertex;
use crate::sprite::{self, Corner, Params};
use crate::{circle, codes, grid, line, panel, text};

pub use data::{DataField, DataLayout, ShaderData};

/// The slangc the build found and compiled the renderer's shaders with.
const SLANGC: &str = env!("GG_SLANGC");

/// A shader from [`Shaders::add`], drawing meshes of vertex type `V` with per-draw parameters `P`.
pub struct Shader<V, P = ()> {
    pub(crate) index: u32,
    /// Whether its draws are batched and culled ([`batched`]).
    pub(crate) batched: bool,
    types: PhantomData<fn() -> (V, P)>,
}

// By hand, so `V` and `P` needn't be `Clone` or `Debug`.
impl<V, P> Clone for Shader<V, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V, P> Copy for Shader<V, P> {}

impl<V, P> Shader<V, P> {
    pub(crate) const fn new(index: u32, batched: bool) -> Self {
        Self {
            index,
            batched,
            types: PhantomData,
        }
    }
}

/// Decorates the sampled images of `spirv`, an engine shader the build compiled, per
/// [`spirv::decorate_non_uniform`]. It's for a pipeline made apart from [`Shaders`].
pub(crate) fn non_uniform(spirv: &[u8]) -> Vec<u8> {
    spirv::decorate_non_uniform(spirv.to_vec())
}

/// Whether a shader blending as `blend` writes depth as well as testing it.
///
/// An opaque shader does, so what's behind it, drawn later, doesn't show. A shader that blends
/// doesn't, so what's behind shows through it, like through its transparent margins.
pub(crate) fn writes_depth(blend: Blend) -> bool {
    blend == Blend::Opaque
}

/// Whether the draws of a shader blending as `blend`, glass if `glass` ([`Added::through`],
/// [`Added::backs`]), are batched and culled: if it writes depth, as they hide by depth in any
/// order, or if it's glass, whose order barely shows (ARCHITECTURE.md's Glass).
pub(crate) fn batched(blend: Blend, glass: bool) -> bool {
    writes_depth(blend) || glass
}

impl<V, P> fmt::Debug for Shader<V, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Shader").field(&self.index).finish()
    }
}

/// The shaders a renderer draws meshes with, the engine's sprite shader first.
///
/// Each shader is compiled as it's added. Its SPIR-V is kept until
/// [`Uploads::take`](crate::Uploads::take) takes it, so a renderer can make its pipeline when it
/// next renders. A game's shader compiled again replaces its SPIR-V the same way. Removals go in
/// order with these changes. A renderer draws with only one `Shaders`' shaders.
pub struct Shaders {
    /// Added, replaced or removed since last taken, in order.
    pub(crate) changes: Vec<Change>,
    /// How many were ever added.
    count: u32,
    /// Removed indices, never handed out again.
    removed: HashSet<u32>,
    /// Handles of the engine's shaders added when first asked for, by [`LAZY`]'s slots.
    lazy: [Option<u32>; LAZY.len()],
    /// Games' shaders in the order added, except those removed.
    sources: Vec<ShaderSource>,
}

/// The names of the engine's shaders added when first asked for, by slot: the model shaders, then
/// circle, line, grid, text, the cut sprite shader and panel.
const LAZY: [&str; 15] = [
    "model",
    "model masked",
    "model blended",
    "model glass",
    "model refracting",
    "model layered",
    "model masked layered",
    "model blended layered",
    "circle",
    "line",
    "grid",
    "text",
    "sprite cut",
    "panel",
    "sprite kept",
];
/// How many of [`LAZY`]'s slots, the first, hold model shaders ([`Added::model`]).
const MODELS: usize = 8;

/// A change to a renderer's shaders, carried by [`Uploads::take`](crate::Uploads::take).
pub(crate) enum Change {
    /// Added, or compiled again in place of one: boxed, for its modules.
    Added(Box<Added>),
    /// By index.
    Removed(u32),
}

pub(crate) struct Added {
    pub(crate) index: u32,
    /// Whether it was compiled again in place of a shader a renderer has, rather than added after
    /// them.
    pub(crate) replacement: bool,
    pub(crate) name: String,
    pub(crate) spirv: Vec<u8>,
    /// In bytes.
    pub(crate) vertex_size: usize,
    /// In bytes.
    pub(crate) params_size: usize,
    pub(crate) blend: Blend,
    /// Whether it writes IDs. Every shader does except the engine's grid, which is for seeing by
    /// and leaves the IDs under it.
    pub(crate) ids: bool,
    /// The module that draws its shadows when it writes depth and its shadows are cut out like it.
    ///
    /// The module holds its vertex shader and `shadow_main`, a fragment shader that discards where
    /// the shader does. The engine's masked model shader has one. Other depth-writing shaders'
    /// shadows are whole triangles, drawn only by their vertex shaders.
    pub(crate) shadow: Option<Vec<u8>>,
    /// The module that draws it on the canvas: its vertex shader and `canvas_main`, whose output
    /// blends by [`Blend::Through`].
    ///
    /// The engine's sprites, circles, glyphs and panels have one. No other shader draws there.
    pub(crate) canvas: Option<Vec<u8>>,
    /// What draws first where it blends, multiplying the view's colors by what passes through it.
    ///
    /// It's a module of its vertex shader, `through_main` and `front_main`, which draws the nearest
    /// glass's normals for its rays. The engine's glass shader has one.
    pub(crate) through: Option<Vec<u8>>,
    /// What draws the back faces of its solids' glass, for its rays to find where they leave, and
    /// what its solids past those take of the light: a module of its vertex shader, `back_main`,
    /// `beyond_main` and `front_main`. Only the shader of glass that bends light has one, and only
    /// it writes depth while it blends.
    pub(crate) backs: Option<Vec<u8>>,
    /// What draws what it lets through of the shadows' light into their maps of it
    /// ([`crate::shadow`]): a module of its vertex shader and `passing_main`. Only the engine's
    /// glass shaders have one.
    pub(crate) passing: Option<Vec<u8>>,
    /// What draws the meshlets a view keeps of a mesh. Only the engine's opaque and masked model
    /// shaders have it, because views draw meshlet meshes with them.
    pub(crate) meshlets: Option<Box<Meshlets>>,
    /// Whether it's one of the engine's model shaders, whose draws' parameters are a
    /// [`model::Params`]: the path tracer traces their materials.
    pub(crate) model: bool,
    /// Whether it's one of those for materials with layers over them
    /// ([`Shaders::layered_model`]), whose pixels in the visibility buffer shade apart.
    pub(crate) layered: bool,
    /// Whether its fragment shaders scale their derivatives where specialized to
    /// (`SCALED` in shaders/shading.slang): only the engine's model shaders'.
    pub(crate) scales: bool,
    /// Whether its fragment shaders split what they draw at the view's nearest glass, by
    /// `split_away` in shaders/mesh.slang: the engine's shaders that blend, except the grid, which
    /// is for seeing by. A view draws its fragments behind glass before the glass, and the rest
    /// after ([`Part::BehindGlass`](crate::mesh::Part::BehindGlass)). Games' shaders draw whole,
    /// after glass.
    pub(crate) splits: bool,
    /// Whether `spirv`'s fragment shader contains a discard instruction (`OpKill`,
    /// `OpTerminateInvocation`, or `OpDemoteToHelperInvocation`).
    pub(crate) discards: bool,
}

/// A model shader's meshlet modules. Each module holds the entry points named:
///
/// - `vertices`: `meshlet_vertex_main` and `fragment_main`, through vertex shaders.
/// - `vertices_shadow`: those and `shadow_main`, for shadows cut out ([`Added::shadow`]).
/// - `mesh`: only `mesh_main`. Its pipelines take the shader's own fragment shaders, like
///   [`GraphicsDesc::mesh`](gg_gpu::GraphicsDesc::mesh) says.
/// - `visibility`: `meshlet_visibility_main` and `visibility_main`, into the visibility buffer
///   through vertex shaders.
/// - `visibility_mesh`, `visibility_primitive`: only `mesh_visibility_main` and only
///   `visibility_primitive_main`, into the visibility buffer through a mesh shader.
/// - `normals`: `vertex_main` and `normal_main`, by indices. It's for the view's reflections where
///   the view draws other than into the visibility buffer. Mesh shader pipelines take its fragment
///   shader too.
/// - `vertices_normals`: `meshlet_vertex_main` and `normal_main`: the same as `normals`, through
///   vertex shaders.
/// - `lamp`: `vertex_main` and `lamp_main`, by indices, for shadows from a light of some size.
pub(crate) struct Meshlets {
    pub(crate) vertices: Vec<u8>,
    pub(crate) vertices_shadow: Option<Vec<u8>>,
    pub(crate) mesh: Vec<u8>,
    pub(crate) visibility: Vec<u8>,
    pub(crate) visibility_mesh: Vec<u8>,
    pub(crate) visibility_primitive: Vec<u8>,
    pub(crate) normals: Vec<u8>,
    pub(crate) vertices_normals: Vec<u8>,
    pub(crate) lamp: Vec<u8>,
}

/// The engine's shaders that draw no models, as a [`Shaders`] gives them, except the grid, which is
/// a tool's.
pub(crate) fn flat() -> Vec<Arc<Added>> {
    // It gives the sprite shader first, unasked.
    let mut shaders = Shaders::default();
    for name in LAZY[MODELS..].iter().filter(|&&name| name != "grid") {
        shaders.add_engine(name);
    }
    let added = shaders
        .changes
        .into_iter()
        .filter_map(|change| match change {
            Change::Added(added) => Some(added.into()),
            Change::Removed(_) => None,
        });
    added.collect()
}

/// A shader's modules, as [`Added`] keeps them, and whether they scale ([`Added::scales`]).
struct Modules<'a> {
    spirv: &'a [u8],
    shadow: Option<&'a [u8]>,
    canvas: Option<&'a [u8]>,
    through: Option<&'a [u8]>,
    backs: Option<&'a [u8]>,
    passing: Option<&'a [u8]>,
    meshlets: Option<&'a model::MeshletSpirv>,
    layered: bool,
    scales: bool,
    splits: bool,
}

impl<'a> Modules<'a> {
    /// Only its own.
    fn of(spirv: &'a [u8]) -> Self {
        Self {
            spirv,
            shadow: None,
            canvas: None,
            through: None,
            backs: None,
            passing: None,
            meshlets: None,
            layered: false,
            scales: false,
            splits: false,
        }
    }

    /// Its own, and `canvas` for the canvas.
    fn with_canvas(spirv: &'a [u8], canvas: &'a [u8]) -> Self {
        Self {
            canvas: Some(canvas),
            ..Self::of(spirv)
        }
    }

    /// The engine's own of a shader that blends, splitting at glass ([`Added::splits`]).
    fn splitting(self) -> Self {
        Self {
            splits: true,
            ..self
        }
    }
}

/// The sizes, names and fields of a shader's vertex and parameter types. The contract's check
/// compares the shader's structs with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Types {
    vertex_size: usize,
    vertex_name: &'static str,
    vertex_layout: DataLayout,
    params_size: usize,
    params_name: &'static str,
    params_layout: DataLayout,
}

impl Types {
    fn of<V: ShaderData, P: ShaderData>() -> Self {
        Self {
            vertex_size: size_of::<V>(),
            vertex_name: type_name::<V>(),
            vertex_layout: V::LAYOUT,
            params_size: size_of::<P>(),
            params_name: type_name::<P>(),
            params_layout: P::LAYOUT,
        }
    }

    fn vertex(&self) -> (usize, &'static str) {
        (self.vertex_size, self.vertex_name)
    }

    fn params(&self) -> (usize, &'static str) {
        (self.params_size, self.params_name)
    }
}

impl Shaders {
    /// How many shaders it has handed out, counting the sprite shader and the engine's added ones.
    /// It's the next shader's index.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Compiles the Slang shader at `path`, which draws meshes of vertex type `V` with per-draw
    /// parameters `P`.
    ///
    /// `P` holds parameters such as a color (`()` for none). `name` names the shader in errors and
    /// GPU captures. `blend` ([`Blend`]) says how its color goes over what's drawn before it.
    ///
    /// Every shader tests the view's depth, drawing where it's as near as what's there or nearer. A
    /// [`Blend::Opaque`] shader writes depth too. A shader that blends doesn't, so what's behind
    /// shows through. What an opaque shader draws casts the shadow-casting light's shadows, of
    /// whole triangles as its vertex shader places them. For those shadows, the shader is pushed
    /// the shadow map's world-to-clip matrix and size in place of the view's. It's also pushed
    /// frame data without the sky, shadows, clusters, ambient occlusion or fog.
    ///
    /// Vulkan checks nothing about a shader, so the engine checks the SPIR-V slangc writes against
    /// this contract:
    ///
    /// - Entry points: `vertex_main`, a vertex shader, and `fragment_main`, a fragment shader
    ///   returning a struct of two or three outputs and nothing else:
    ///   - the color, `float4 : SV_Target0`, linear RGBA, which may pass 1 (the view is HDR);
    ///   - the ID, `uint2 : SV_Target1`, kept where the draw shows for [picks](crate::PixelPick):
    ///     `ids[instance]`, read by the vertex shader and passed on `nointerpolation`, or 0 for no
    ///     entity;
    ///   - optionally the motion, `float4 : SV_Target2`: how far the point moved in the world since
    ///     the last frame, in XYZ, 0 in W. That's `mul(transforms[instance], float4(position,
    ///     1.0))` less `mul(transforms[instance + previous], float4(position, 1.0))`, passed on
    ///     interpolated by the vertex shader.
    ///
    ///   TAA ([`Antialiasing::Taa`](crate::Antialiasing::Taa)) takes each pixel's history by the
    ///   motion of what's opaque there. A depth-writing shader returning no motion gets zeros
    ///   returned for it, so what it draws moves only with the camera. A blending shader's XYZ go
    ///   unused, because what's behind keeps its own. Its W, from 0 to 1, marks how much it covers
    ///   the pixel: TAA then takes more of each frame there, so what blends and moves or animates
    ///   leaves no trail. The engine's sprites, text, circles and particles return their alpha; a
    ///   shader returning no motion marks nothing. A blending shader should discard what's fully
    ///   transparent, after sampling, like the engine's do. Such a fragment changes no pixel, but
    ///   its ID would hide what's behind from picks.
    /// - Each run of consecutive draws of one mesh with it is one instanced draw, an instance per
    ///   draw. Its push constants are `struct { float4x4 clip_from_world; V* vertices; float4x4*
    ///   transforms; uint2* ids; P* params; float2 view; Frame* frame; uint2* meshlets; uint draw;
    ///   uint previous; }`, 128 bytes:
    ///   - `clip_from_world`: the camera's view and projection, from the world to Vulkan's clip
    ///     space, jittered a fraction of a pixel each frame by antialiasing.
    ///   - `vertices`: the mesh's vertices.
    ///   - `transforms`: each instance's, from the mesh's space to the world's, for
    ///     `mul(clip_from_world, mul(transforms[instance], float4(position, 1.0)))`.
    ///   - `ids`: each instance's, the low and high halves of a 64-bit number.
    ///   - `params`: one `P` per instance, back to back.
    ///   - `view`: the size in pixels the view is drawn at, across then down, for what's sized on
    ///     screen. The frame's `drawn_scale` is that over the size it's shown at.
    ///   - `frame`: the frame's data, below.
    ///   - `meshlets`, `draw`: the engine's model shaders' own, 0 for any other.
    ///   - `previous`: how many transforms past each instance's transform its last frame's
    ///     transform is, for the motion. It's set for the world's opaque meshes in the game's view.
    ///     It's 0 for the rest, which the engine knows none of (a layer's draws, made each frame),
    ///     so they read their own transform and stand still.
    ///
    ///   A shader without parameters leaves out `params` and so the fields after it. A shader may
    ///   end the struct after the last field it reads. A shader reading no field has no struct.
    ///
    ///   The frame's data is `struct Frame { float3 camera; float time; float exposure; uint
    ///   light_count; Light* lights; Material* materials; float4 eye; uint sky; uint irradiance;
    ///   uint specular; uint specular_levels; uint brdf; float sky_luminance; Shadows shadows;
    ///   Clusters clusters; uint ambient_occlusion; uint view_mode; Fog fog; Aerial aerial;
    ///   Reflected reflections; float mip_bias; float alpha; uint sky_noise; float4
    ///   shadow_places[5]; float* coat; uint radiance; uint radiance_size; Behind behind; Split
    ///   split; Probes probes; ReflectionPlanes reflection_planes; float2 sky_turn; uint
    ///   camera_moved; uint filter_tiles; LampFace* lamps; uint2 lamp_maps; float lamp_size; float
    ///   lamp_pixel; GlassFound glass; float drawn_scale; float emission_exposure;
    ///   float emission_shown; uint unused; }`, 1160 bytes. A shader may instead declare a struct of
    ///   only its first fields, because the engine adds fields at its end. `shaders/mesh.slang`
    ///   declares it and its structs, and says what each field holds and when it's 0. Beyond that:
    ///   - `lights` are [`RenderData`](crate::RenderData)'s: those lighting everywhere (directional
    ///     lights and those without a range) first, then the rest, each in given order.
    ///   - `ambient_occlusion` is the view's [`AmbientOcclusion`](crate::AmbientOcclusion). Opaque
    ///     fragments load it at `SV_Position`'s XY and darken the sky's light by it. It's 0 in
    ///     every pass except the view's own, including the canvas's pass.
    ///   - `fog`: the view fogs what opaque shaders draw, in its own pass after them. A blending
    ///     shader fogs itself if it likes, like `shaders/fog.slang` does, or draws unfogged.
    ///   - `aerial`'s `luminance` is 0 in the canvas's pass too.
    ///   - `reflections` are the view's [`Reflections`](crate::Reflections), which opaque fragments
    ///     sample at their pixel in place of the sky's specular light.
    ///   - `behind` and `glass` are all 0 except in the pass drawing the engine's glass.
    ///   - `split` is all 0 except in the two passes where the engine's shaders that blend draw
    ///     apart at glass. A game's shader draws whole, after glass, which doesn't cover it.
    ///   - `mip_bias` is below 0 in a view rendered below its size. A shader that samples with
    ///     `SampleBias` by it keeps its textures as sharp as the engine's, except through an
    ///     anisotropic sampler on Apple's GPUs, which ignore the bias. `SampleGrad` by the
    ///     derivatives times `exp2(mip_bias)` keeps them as sharp there.
    /// - It reads only the vertex at `SV_VulkanVertexID` and the instance at `SV_VulkanInstanceID`:
    ///   no vertex attributes, and not `SV_VertexID` or `SV_InstanceID`, which need a feature the
    ///   engine doesn't enable. A fragment shader reading its instance's parameters gets the
    ///   instance from the vertex shader, `nointerpolation`. It writes nothing through the
    ///   addresses, because writing needs features the engine doesn't enable either.
    /// - It may sample:
    ///   - the bindless set's `[[vk::binding(0, 0)]] Texture2D textures[]` by a
    ///     [`Texture`](crate::Texture) in its parameters, a `uint`, with `[[vk::binding(1, 0)]]
    ///     SamplerState samplers[]` by a [`Sampler`](crate::Sampler)'s index, a `uint` too, each
    ///     through `NonUniformResourceIndex`, because one draw's instances can differ;
    ///   - the cubes the frame's data names, through `[[vk::binding(0, 0)]] TextureCube cubes[]`,
    ///     the same binding;
    ///   - the fog's volume the frame's data names, through `[[vk::binding(0, 0)]] Texture3D
    ///     volumes[]`, the same binding, as `shaders/fog.slang` reads it;
    ///   - the shadow maps the frame's data names, only by comparison (`SampleCmp`), through
    ///     `[[vk::binding(1, 0)]] SamplerComparisonState comparisons[]`, the samplers' binding, at
    ///     [`COMPARISON_SAMPLER`](gg_gpu::COMPARISON_SAMPLER). That sampler samples nothing else,
    ///     because other textures hold no depth. A map is kept from frame to frame, so a cascade
    ///     is placed in it by `shadow_places`, as `shaders/shading.slang`'s `shadowed` reads it.
    ///
    ///   It indexes these arrays as `textures[i]` does, by one 32-bit integer, signed or not. The
    ///   engine bounds each index by its array's count, [`TEXTURES`] or [`SAMPLERS`]. An index at
    ///   or past it reads slot 0 instead: the white texture, or `LinearClamp`.
    ///
    ///   Plain custom shaders omit set 0, binding 3 and index `textures[handle]` directly with
    ///   monotonic [`Texture`](crate::Texture) handles: the engine routes each 2D `textures[]`
    ///   access through the bindless texture-slot table automatically. Shaders that read `Frame`
    ///   past `eye` (where raw unplaced 2D slots such as `sky`, `brdf`, `shadows.maps`,
    ///   `ambient_occlusion`, `reflections`, `aerial` and `probes` live) alongside 2D `textures[]`
    ///   must bind `[[vk::binding(3, 0)]] StructuredBuffer<uint> texture_slots;` and resolve user
    ///   texture handles explicitly (`texture_slots[handle]`, matching `shaders/mesh.slang`), so
    ///   raw `Frame` 2D slots index `textures[]` directly without indirection.
    ///
    ///   It uses no other resources, and nothing else needing a feature the engine doesn't enable,
    ///   such as `double`, `half`, 64-bit integers or wave operations.
    /// - Its `V` and `P` structs have the fields of Rust's ([`ShaderData`]) in order, of 32-bit
    ///   scalars, vectors and matrices. Slang lays out what a pointer points at like `#[repr(C)]`
    ///   does, without padding. `P` is whole 4-byte words even for a shader reading no parameters,
    ///   because each draw's parameters follow the last's, and other shaders read them by words.
    ///   glam's `Vec2`, `Vec3`, `Vec4`, `Quat`, `Mat3` and `Mat4` are `float2`, `float3`, `float4`,
    ///   `float4`, `float3x3` and `float4x4`. `Vec3A` and `Mat3A` aren't, because their columns
    ///   take 16 bytes to `float3`'s 12. The engine builds glam without SIMD, so each is 4-byte
    ///   aligned, like Slang's are.
    ///
    /// A draw's parameters may come from another run, such as a host's world or a server's states.
    /// So a shader bounds whatever else it indexes or loops by, beyond the bindless set.
    ///
    /// A struct of the right size but with other fields than Rust's warns `renderer.shader_fields`,
    /// with each field's type and place on both sides. The shader still draws, with wrong values.
    ///
    /// - It warns where only one side has a float, or where the other side has the field of that
    ///   name elsewhere. `base_color` and `baseColor` are one name.
    /// - It doesn't warn of a field only renamed, an `int` for a `uint`, a `uint` for bytes that
    ///   Rust packs, fields joined into one vector, or fields named as padding.
    /// - So two fields of one type, swapped, go unseen if their names differ on the two sides too.
    ///
    /// The check tells push constants apart only by place and type. So parameters of one `uint2`,
    /// declared where `ids` goes or swapped with it, read the IDs as their own. The check compares
    /// the frame's data only by size. It doesn't see a matrix's layout either, or whether an index
    /// that can differ across a draw goes through `NonUniformResourceIndex`.
    ///
    /// slangc writes the SPIR-V and the list of files the shader read (its own and its includes)
    /// to a directory of its own in the OS's temporary directory. [`ShaderSource`] keeps the list
    /// and the compile's start time, for hot reload.
    ///
    /// # Errors
    ///
    /// - `renderer.bad_shader`, with slangc's diagnostics: it doesn't compile.
    /// - `renderer.shader_mismatch`, with each breach: it breaks the contract.
    /// - `renderer.shader_files`: slangc's directory can't be made, or what it wrote can't be read.
    /// - `renderer.no_slangc`: slangc can't be run.
    pub fn add<V: ShaderData, P: ShaderData>(
        &mut self,
        name: &str,
        path: &Path,
        blend: Blend,
    ) -> Result<Shader<V, P>> {
        let types = Types::of::<V, P>();
        let compiled_at = SystemTime::now();
        let (spirv, files) = compile(Path::new(SLANGC), name, path)?;
        let spirv = checked(name, path, spirv, &types, false)?;
        let index = self.push(name, Modules::of(&spirv), blend, true, false, types);
        self.sources.push(ShaderSource {
            index,
            name: name.to_owned(),
            path: path.to_owned(),
            blend,
            types,
            files,
            compiled_at,
        });
        Ok(Shader::new(index, batched(blend, false)))
    }

    /// Adds a game's shader `name` from `spirv`, which [`compile_shader`] compiled from `path` into
    /// a package (`tools/cook`).
    ///
    /// It's checked against the contract like [`add`](Self::add) checks. It lists no files, so it
    /// isn't compiled again as they change.
    ///
    /// # Errors
    ///
    /// - `renderer.shader_mismatch`, with each breach: it breaks the contract, or its SPIR-V can't
    ///   be read.
    pub fn add_compiled<V: ShaderData, P: ShaderData>(
        &mut self,
        name: &str,
        path: &Path,
        spirv: Vec<u8>,
        blend: Blend,
    ) -> Result<Shader<V, P>> {
        let types = Types::of::<V, P>();
        let spirv = checked(name, path, spirv, &types, false)?;
        let index = self.push(name, Modules::of(&spirv), blend, true, false, types);
        self.sources.push(ShaderSource {
            index,
            name: name.to_owned(),
            path: path.to_owned(),
            blend,
            types,
            files: Vec::new(),
            compiled_at: SystemTime::now(),
        });
        Ok(Shader::new(index, batched(blend, false)))
    }

    /// The shader [`add`](Self::add) gave for a file whose path `same` accepts, if any.
    ///
    /// The shader draws `V` with `P` and blends as `blend` says. Types match by name, size and
    /// fields. A snapshot's asset lines name a draw's types by the first two.
    pub fn find<V: ShaderData, P: ShaderData>(
        &self,
        blend: Blend,
        same: impl Fn(&Path) -> bool,
    ) -> Option<Shader<V, P>> {
        let types = Types::of::<V, P>();
        let source = (self.sources.iter())
            .find(|source| source.blend == blend && source.types == types && same(&source.path))?;
        Some(Shader::new(source.index, batched(blend, false)))
    }

    /// Games' shaders in order added, for hot reload to compile again as their files change. The
    /// engine's aren't among them.
    pub fn sources(&self) -> &[ShaderSource] {
        &self.sources
    }

    /// Puts `compiled` in place of its source shader, keeping its handle.
    ///
    /// A renderer makes the pipeline anew when it next renders, and draws with the old one until
    /// then. If it can't make the pipeline, it warns and keeps the old one. `compiled` replaces any
    /// of that shader's SPIR-V still waiting for a renderer. A removed shader stays removed: a
    /// shader compiled again from its source is dropped.
    ///
    /// # Panics
    ///
    /// - `compiled` wasn't compiled from one of these shaders. Another `Shaders`' handles can stand
    ///   for shaders of other types. Those shaders would read meshes as laid out like their types.
    pub fn replace(&mut self, compiled: Compiled) {
        let Compiled { source, spirv, .. } = compiled;
        if self.removed.contains(&source.index) {
            return;
        }
        assert!(
            self.sources.contains(&source),
            "shader {:?} was compiled from another `Shaders`' source than the one it replaces",
            source.name
        );
        let waiting = (self.changes.iter_mut()).find_map(|change| match change {
            Change::Added(added) if added.index == source.index => Some(added),
            _ => None,
        });
        let discards = spirv::discards(&spirv);
        if let Some(waiting) = waiting {
            waiting.spirv = spirv;
            waiting.discards = discards;
            return;
        }
        self.changes.push(Change::Added(Box::new(Added {
            index: source.index,
            replacement: true,
            name: source.name,
            spirv,
            vertex_size: source.types.vertex_size,
            params_size: source.types.params_size,
            blend: source.blend,
            ids: true,
            shadow: None,
            canvas: None,
            through: None,
            backs: None,
            passing: None,
            meshlets: None,
            model: false,
            layered: false,
            scales: false,
            splits: false,
            discards,
        })));
    }

    /// Removes `shader`.
    ///
    /// Its pipeline goes once the GPU is done with the frames using it. Its draws draw nothing
    /// from the frame that takes the removal on. A game's shader leaves
    /// [`sources`](Self::sources), so it isn't compiled again. Its handle is never given out again,
    /// so a stale handle, in a world or a snapshot, never draws with another shader. Removing it
    /// again does nothing.
    ///
    /// # Panics
    ///
    /// - `shader` isn't one of these: another `Shaders`' handles can be past them.
    pub fn remove<V, P>(&mut self, shader: Shader<V, P>) {
        assert!(
            shader.index < self.count,
            "shader {} is one of another `Shaders`",
            shader.index
        );
        if self.removed.insert(shader.index) {
            self.sources.retain(|source| source.index != shader.index);
            self.changes.push(Change::Removed(shader.index));
        }
    }

    /// Takes shader `name` and gives its handle's index.
    ///
    /// Its own module draws meshes of `types` and is made [`prepared`]. The others get their
    /// sampled images decorated per [`spirv::decorate_non_uniform`]. It also takes `blend`, `ids`
    /// ([`Added::ids`]) and `model` ([`Added::model`]).
    fn push(
        &mut self,
        name: &str,
        modules: Modules<'_>,
        blend: Blend,
        ids: bool,
        model: bool,
        types: Types,
    ) -> u32 {
        let module = |spirv: &[u8]| spirv::decorate_non_uniform(spirv.to_vec());
        let index = self.count;
        self.count += 1;
        let spirv = prepared(modules.spirv.to_vec(), blend);
        let discards = spirv::discards(&spirv);
        self.changes.push(Change::Added(Box::new(Added {
            index,
            replacement: false,
            name: name.to_owned(),
            spirv,
            vertex_size: types.vertex_size,
            params_size: types.params_size,
            blend,
            ids,
            model,
            layered: modules.layered,
            shadow: modules.shadow.map(module),
            canvas: modules.canvas.map(module),
            through: modules.through.map(module),
            backs: modules.backs.map(module),
            passing: modules.passing.map(module),
            meshlets: modules.meshlets.map(|meshlets| {
                let shadow = meshlets.vertices_shadow;
                Box::new(Meshlets {
                    vertices: module(meshlets.vertices),
                    // Empty for a shadow that isn't cut out.
                    vertices_shadow: (!shadow.is_empty()).then(|| module(shadow)),
                    mesh: module(meshlets.mesh),
                    visibility: module(meshlets.visibility),
                    visibility_mesh: module(meshlets.visibility_mesh),
                    visibility_primitive: module(meshlets.visibility_primitive),
                    normals: module(meshlets.normals),
                    vertices_normals: module(meshlets.vertices_normals),
                    lamp: module(meshlets.lamp),
                })
            }),
            scales: modules.scales,
            splits: modules.splits,
            discards,
        })));
        index
    }

    /// The engine's model shader for materials covering what's behind as `alpha` says.
    ///
    /// It's added like a game's shader, when first asked for. So a renderer without models makes no
    /// pipeline for it, and games' handles come where they would have.
    pub(crate) fn model(&mut self, alpha: AlphaMode) -> Shader<PackedVertex, model::Params> {
        self.model_by(alpha, false)
    }

    /// The engine's model shader for materials covering what's behind as `alpha` says, with layers
    /// over them ([`Entry::is_layered`](model::Entry::is_layered)), added like
    /// [`model`](Self::model) adds those without.
    pub(crate) fn layered_model(
        &mut self,
        alpha: AlphaMode,
    ) -> Shader<PackedVertex, model::Params> {
        self.model_by(alpha, true)
    }

    /// [`model`](Self::model), or [`layered_model`](Self::layered_model) if `layered`.
    fn model_by(&mut self, alpha: AlphaMode, layered: bool) -> Shader<PackedVertex, model::Params> {
        let (slot, spirv, blend) = match alpha {
            AlphaMode::Opaque if layered => (5, model::OPAQUE_LAYERED_SPIRV, Blend::Opaque),
            AlphaMode::Mask { .. } if layered => (6, model::MASKED_LAYERED_SPIRV, Blend::Opaque),
            AlphaMode::Blend if layered => (7, model::BLENDED_LAYERED_SPIRV, Blend::Alpha),
            AlphaMode::Opaque => (0, model::OPAQUE_SPIRV, Blend::Opaque),
            AlphaMode::Mask { .. } => (1, model::MASKED_SPIRV, Blend::Opaque),
            AlphaMode::Blend => (2, model::BLENDED_SPIRV, Blend::Alpha),
        };
        let shadow = matches!(alpha, AlphaMode::Mask { .. }).then_some(model::MASKED_SHADOW_SPIRV);
        // Blended draws go in order, by indices.
        let meshlets = match alpha {
            AlphaMode::Opaque => Some(model::MeshletSpirv {
                vertices: model::OPAQUE_MESHLETS_SPIRV,
                vertices_shadow: &[],
                mesh: model::OPAQUE_MESH_SPIRV,
                visibility: model::OPAQUE_VISIBILITY_SPIRV,
                visibility_mesh: model::OPAQUE_VISIBILITY_MESH_SPIRV,
                visibility_primitive: model::OPAQUE_VISIBILITY_PRIMITIVE_SPIRV,
                normals: model::OPAQUE_NORMALS_SPIRV,
                vertices_normals: model::OPAQUE_MESHLETS_NORMALS_SPIRV,
                lamp: model::OPAQUE_LAMP_SPIRV,
            }),
            AlphaMode::Mask { .. } => Some(model::MeshletSpirv {
                vertices: model::MASKED_MESHLETS_SPIRV,
                vertices_shadow: model::MASKED_MESHLETS_SHADOW_SPIRV,
                mesh: model::MASKED_MESH_SPIRV,
                visibility: model::MASKED_VISIBILITY_SPIRV,
                visibility_mesh: model::MASKED_VISIBILITY_MESH_SPIRV,
                visibility_primitive: model::MASKED_VISIBILITY_PRIMITIVE_SPIRV,
                normals: model::MASKED_NORMALS_SPIRV,
                vertices_normals: model::MASKED_MESHLETS_NORMALS_SPIRV,
                lamp: model::MASKED_LAMP_SPIRV,
            }),
            AlphaMode::Blend => None,
        };
        // Those with layers shade and find normals their own way, and draw all else alike.
        let meshlets = meshlets.map(|plain| match alpha {
            AlphaMode::Opaque if layered => model::MeshletSpirv {
                vertices: model::OPAQUE_LAYERED_MESHLETS_SPIRV,
                normals: model::OPAQUE_LAYERED_NORMALS_SPIRV,
                vertices_normals: model::OPAQUE_LAYERED_MESHLETS_NORMALS_SPIRV,
                ..plain
            },
            AlphaMode::Mask { .. } if layered => model::MeshletSpirv {
                vertices: model::MASKED_LAYERED_MESHLETS_SPIRV,
                normals: model::MASKED_LAYERED_NORMALS_SPIRV,
                vertices_normals: model::MASKED_LAYERED_MESHLETS_NORMALS_SPIRV,
                ..plain
            },
            _ => plain,
        });
        let modules = Modules {
            shadow,
            meshlets: meshlets.as_ref(),
            layered,
            scales: true,
            splits: alpha == AlphaMode::Blend,
            ..Modules::of(spirv)
        };
        self.lazy(slot, modules, blend, true)
    }

    /// The engine's model shader for glass, whatever its alpha mode, added like [`model`](Self::model)
    /// adds those.
    ///
    /// It draws twice where it blends: first multiplying what's behind by what passes through
    /// ([`Added::through`]), then adding its own light, premultiplied. It casts what it lets
    /// through of the shadows' light ([`Added::passing`]).
    pub(crate) fn glass(&mut self) -> Shader<PackedVertex, model::Params> {
        let modules = Modules {
            through: Some(model::GLASS_THROUGH_SPIRV),
            passing: Some(model::GLASS_PASSING_SPIRV),
            scales: true,
            ..Modules::of(model::GLASS_SPIRV)
        };
        self.lazy(3, modules, Blend::PremultipliedAlpha, true)
    }

    /// The engine's model shader for glass that bends light or blurs it, a solid's or a rough
    /// wall's, whatever its alpha mode, added like [`model`](Self::model) adds those.
    ///
    /// It draws once, its own light over what it lets through of the view as drawn before it, and
    /// writes depth, so only the nearest such glass shows (ARCHITECTURE.md's Glass). It draws its
    /// solids' back faces apart first ([`Added::backs`]), and casts what it lets through of the
    /// shadows' light ([`Added::passing`]).
    pub(crate) fn refracting_glass(&mut self) -> Shader<PackedVertex, model::Params> {
        let modules = Modules {
            backs: Some(model::REFRACTING_BACKS_SPIRV),
            passing: Some(model::REFRACTING_PASSING_SPIRV),
            scales: true,
            ..Modules::of(model::REFRACTING_SPIRV)
        };
        self.lazy(4, modules, Blend::PremultipliedAlpha, true)
    }

    /// Whether shader `index` is one of the engine's model shaders, whose draws take
    /// [`model::Params`]: the first [`MODELS`] of [`LAZY`]'s slots.
    pub(crate) fn is_model(&self, index: u32) -> bool {
        self.lazy[..MODELS].contains(&Some(index))
    }

    /// The bytes of parameters shader `index` takes, if it's a game's: one of
    /// [`sources`](Self::sources).
    pub(crate) fn game_params(&self, index: u32) -> Option<usize> {
        // Sources stay in the order added, so in order of index.
        let at = (self.sources).binary_search_by_key(&index, |source| source.index);
        at.ok().map(|at| self.sources[at].types.params_size)
    }

    /// Whether shader `index` was removed.
    pub(crate) fn is_removed(&self, index: u32) -> bool {
        self.removed.contains(&index)
    }

    /// Adds the engine's model shader for each alpha mode, with layers and without, and for glass,
    /// not yet asked for.
    ///
    /// [`MeshDraw::with_material`](crate::MeshDraw::with_material) does the same on first use.
    /// After this, a material made later, such as by a model read again, adds no shader. Adding one
    /// would shift the indices of what's added after it.
    pub fn add_model_shaders(&mut self) {
        let modes = [
            AlphaMode::Opaque,
            AlphaMode::Mask { cutoff: 0.5 },
            AlphaMode::Blend,
        ];
        for alpha in modes {
            self.model(alpha);
        }
        self.glass();
        self.refracting_glass();
        for alpha in modes {
            self.layered_model(alpha);
        }
    }

    /// Added when first asked for, as the model shaders are.
    pub(crate) fn circle(&mut self) -> Shader<Corner, circle::Params> {
        let modules = Modules::with_canvas(circle::SPIRV, circle::CANVAS_SPIRV);
        self.lazy(8, modules.splitting(), Blend::Alpha, true)
    }

    /// Added when first asked for, as the model shaders are.
    pub(crate) fn line(&mut self) -> Shader<Corner, line::Params> {
        self.lazy(9, Modules::of(line::SPIRV).splitting(), Blend::Alpha, true)
    }

    /// Added when first asked for, as the model shaders are.
    pub(crate) fn grid(&mut self) -> Shader<Vec2, grid::Params> {
        self.lazy(10, Modules::of(grid::SPIRV), Blend::Alpha, false)
    }

    /// Added when first asked for, as the model shaders are.
    pub(crate) fn text(&mut self) -> Shader<Corner, text::Params> {
        let modules = Modules::with_canvas(text::SPIRV, text::CANVAS_SPIRV);
        self.lazy(11, modules.splitting(), Blend::Alpha, true)
    }

    /// The sprite shader for sprites drawn opaque, cut out below their cutoffs, with their shadows
    /// cut out alike. Added when first asked for, as the model shaders are.
    pub(crate) fn sprite_cut(&mut self) -> Shader<Corner, sprite::CutParams> {
        let modules = Modules {
            shadow: Some(sprite::CUT_SHADOW_SPIRV),
            ..Modules::of(sprite::CUT_SPIRV)
        };
        self.lazy(12, modules, Blend::Opaque, true)
    }

    /// Added when first asked for, as the model shaders are.
    pub(crate) fn panel(&mut self) -> Shader<Corner, panel::Params> {
        let modules = Modules::with_canvas(panel::SPIRV, panel::CANVAS_SPIRV);
        self.lazy(13, modules.splitting(), Blend::Alpha, true)
    }

    /// The sprite shader for kept sprites ([`KeptSprites`](crate::KeptSprites)), each instance a
    /// slot of the renderer's table. Added when first asked for, as the model shaders are.
    pub(crate) fn sprite_kept(&mut self) -> Shader<Corner, u32> {
        let modules = Modules::of(sprite::KEPT_SPIRV).splitting();
        self.lazy(14, modules, Blend::Alpha, true)
    }

    /// The engine's shaders added so far when first asked for, each with its name and index.
    ///
    /// They come in the order added. Each one added later takes the next index, shifting the
    /// indices of games' shaders added after it. So a restored run adds them again in place
    /// ([`add_engine`](Self::add_engine)).
    pub fn engine(&self) -> impl Iterator<Item = (&'static str, u32)> + use<> {
        let mut added: [_; LAZY.len()] =
            std::array::from_fn(|slot| self.lazy[slot].map(|index| (index, LAZY[slot])));
        added.sort_unstable();
        let added = added.into_iter().flatten();
        added.map(|(index, name)| (name, index))
    }

    /// Adds the engine's shader `name` (as [`engine`](Self::engine) names it), unless it's added
    /// already.
    ///
    /// It adds the shader like a draw first asking for it would. Gives its index, or `None` for no
    /// such name.
    pub fn add_engine(&mut self, name: &str) -> Option<u32> {
        let shader = match LAZY.iter().position(|&lazy| lazy == name)? {
            0 => self.model(AlphaMode::Opaque).index,
            1 => self.model(AlphaMode::Mask { cutoff: 0.5 }).index,
            2 => self.model(AlphaMode::Blend).index,
            3 => self.glass().index,
            4 => self.refracting_glass().index,
            5 => self.layered_model(AlphaMode::Opaque).index,
            6 => (self.layered_model(AlphaMode::Mask { cutoff: 0.5 })).index,
            7 => self.layered_model(AlphaMode::Blend).index,
            8 => self.circle().index,
            9 => self.line().index,
            10 => self.grid().index,
            11 => self.text().index,
            12 => self.sprite_cut().index,
            13 => self.panel().index,
            _ => self.sprite_kept().index,
        };
        Some(shader)
    }

    /// The engine's shader in `lazy`'s `slot`, added when first asked for and the same after.
    ///
    /// `ids` is as [`Added::ids`] says.
    fn lazy<V: ShaderData, P: ShaderData>(
        &mut self,
        slot: usize,
        modules: Modules<'_>,
        blend: Blend,
        ids: bool,
    ) -> Shader<V, P> {
        let glass = modules.through.is_some() || modules.backs.is_some();
        let index = match self.lazy[slot] {
            Some(index) => index,
            None => {
                let types = Types::of::<V, P>();
                let model = slot < MODELS;
                let index = self.push(LAZY[slot], modules, blend, ids, model, types);
                *self.lazy[slot].insert(index)
            }
        };
        Shader::new(index, batched(blend, glass))
    }
}

impl Default for Shaders {
    fn default() -> Self {
        let mut shaders = Self {
            changes: Vec::new(),
            count: 0,
            removed: HashSet::new(),
            lazy: [None; LAZY.len()],
            sources: Vec::new(),
        };
        let types = Types::of::<Corner, Params>();
        let index = shaders.push(
            "sprite",
            Modules::with_canvas(sprite::SPIRV, sprite::CANVAS_SPIRV).splitting(),
            Blend::Alpha,
            true,
            false,
            types,
        );
        assert_eq!(index, sprite::SHADER.index, "the sprite shader comes first");
        shaders
    }
}

/// A game's shader as [`Shaders::add`] added it.
///
/// [`ShaderSource::compile`] compiles it again. Hot reload calls it when the shader's files change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderSource {
    index: u32,
    name: String,
    path: PathBuf,
    blend: Blend,
    types: Types,
    files: Vec<PathBuf>,
    compiled_at: SystemTime,
}

impl ShaderSource {
    /// The name it was added with.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The Slang file it was added from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The files it read as added: its own first, then its includes, as slangc found them.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// When the compile adding it began. Its files may have changed since.
    pub fn compiled_at(&self) -> SystemTime {
        self.compiled_at
    }

    /// Compiles it again and checks it against the contract for its types, like [`Shaders::add`]
    /// did.
    ///
    /// It runs on the calling thread, and slangc takes about a tenth of a second. Its [`Compiled`]
    /// lists the files read this time.
    ///
    /// Fails like `Shaders::add` does.
    pub fn compile(&self) -> Result<Compiled> {
        let (spirv, files) = compile(Path::new(SLANGC), &self.name, &self.path)?;
        let spirv = checked(&self.name, &self.path, spirv, &self.types, true)?;
        Ok(Compiled {
            source: self.clone(),
            spirv: prepared(spirv, self.blend),
            files,
        })
    }
}

/// Prepares `spirv` for a renderer to make pipelines from.
///
/// Its sampled images are decorated per [`spirv::decorate_non_uniform`]. A fragment shader
/// returning no motion is made to return zeros, per [`spirv::return_no_motion`], and one returning
/// no lit-pixel mask is made to return unlit per [`spirv::return_unlit`] for `blend`.
fn prepared(spirv: Vec<u8>, blend: Blend) -> Vec<u8> {
    spirv::return_unlit(
        spirv::return_no_motion(spirv::decorate_non_uniform(spirv)),
        blend,
    )
}

/// A game's shader compiled again, for [`Shaders::replace`].
#[derive(Debug)]
pub struct Compiled {
    source: ShaderSource,
    /// As [`prepared`] makes it.
    spirv: Vec<u8>,
    files: Vec<PathBuf>,
}

impl Compiled {
    pub fn source(&self) -> &ShaderSource {
        &self.source
    }

    /// The files read this time, ordered as in [`ShaderSource::files`].
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }
}

/// `spirv`, a game's shader `name` at `path`, checked against [`Shaders::add`]'s contract for
/// `types`, with its indices into the bindless set bounded ([`spirv::bound_indices`]). Warns of
/// fields it reads that aren't its types' ([`spirv::misread`]).
///
/// `again` if a run compiled it again as its files changed. Its types are then as the run's code has
/// them, which an edit to both sides changes only later.
///
/// The engine's own shaders stay as built. A world's draw never reaches them with indices the
/// engine didn't check ([`MeshDraw::check`](crate::MeshDraw::check)).
fn checked(name: &str, path: &Path, spirv: Vec<u8>, types: &Types, again: bool) -> Result<Vec<u8>> {
    let _zone = gg_core::zone!();
    let mut breaches = spirv::breaches(&spirv, types);
    if breaches.is_empty() {
        let later = if again {
            ". If you changed the Rust type too, the game checks them again as its code reloads"
        } else {
            ""
        };
        for misread in spirv::misread(&spirv, types) {
            warn!(
                code = codes::RENDERER_SHADER_FIELDS.as_str(),
                shader = name,
                path = %path.display(),
                "shader {name:?} at {} {misread}{later}",
                path.display()
            );
        }
        match spirv::bound_indices(spirv, TEXTURES, SAMPLERS) {
            Ok(bounded) => return Ok(bounded),
            Err(breach) => breaches.push(breach),
        }
    }
    let message = format!(
        "shader {name:?} at {} doesn't keep to the contract that `Shaders::add` describes:\n{}",
        path.display(),
        breaches.join("\n")
    );
    Err(Error::new(codes::RENDERER_SHADER_MISMATCH, message))
}

/// Compiles a game's shader `name` at `path` to SPIR-V with the build's slangc, unchecked.
///
/// It acts like [`Shaders::add`] does, except it doesn't check, because the check needs its types.
/// It's for `tools/cook`: a run adds the package's SPIR-V through [`Shaders::add_compiled`], which
/// checks it. Gives the files read too: its own first, then its includes.
///
/// Fails like `Shaders::add` does, except for the contract.
pub fn compile_shader(name: &str, path: &Path) -> Result<(Vec<u8>, Vec<PathBuf>)> {
    compile(Path::new(SLANGC), name, path)
}

/// Compiled shaders kept by `(slangc, path)` while every file read holds the same bytes.
static CACHE: LazyLock<Mutex<HashMap<(PathBuf, PathBuf), Cached>>> = LazyLock::new(Mutex::default);

#[derive(Clone)]
struct Cached {
    inputs: Vec<(PathBuf, Vec<u8>)>,
    spirv: Vec<u8>,
    files: Vec<PathBuf>,
    diagnostics: String,
    #[cfg(test)]
    hits: usize,
}

impl Cached {
    fn capture(
        path: &Path,
        root_before: Option<&[u8]>,
        files: &[PathBuf],
        spirv: &[u8],
        diagnostics: &str,
    ) -> Option<Self> {
        let root_before = root_before?;
        let mut inputs = Vec::with_capacity(files.len() + 1);
        if !files.iter().any(|file| file == path) {
            let now = fs::read(path).ok()?;
            if now != root_before {
                return None;
            }
            inputs.push((path.to_path_buf(), now));
        }
        for file in files {
            let now = fs::read(file).ok()?;
            if file == path && now != root_before {
                return None;
            }
            inputs.push((file.clone(), now));
        }
        (!inputs.is_empty()).then(|| Self {
            inputs,
            spirv: spirv.to_vec(),
            files: files.to_vec(),
            diagnostics: diagnostics.to_owned(),
            #[cfg(test)]
            hits: 0,
        })
    }

    fn is_fresh(&self) -> bool {
        !self.inputs.is_empty()
            && (self.inputs.iter())
                .all(|(file, saved)| fs::read(file).is_ok_and(|now| now == *saved))
    }
}

fn warn_diagnostics(name: &str, path: &Path, diagnostics: &str) {
    if !diagnostics.is_empty() {
        warn!(
            code = codes::RENDERER_SHADER_WARNING.as_str(),
            shader = name,
            path = %path.display(),
            "{diagnostics}"
        );
    }
}

/// Compiles shader `name` at `path` with `slangc`, giving the files read too, its own first.
fn compile(slangc: &Path, name: &str, path: &Path) -> Result<(Vec<u8>, Vec<PathBuf>)> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let key = (slangc.to_path_buf(), path.to_path_buf());
    let cached = {
        let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.get(&key).cloned()
    };
    if let Some(cached) = cached
        && cached.is_fresh()
    {
        #[cfg(test)]
        {
            let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = cache.get_mut(&key) {
                entry.hits += 1;
            }
        }
        warn_diagnostics(name, path, &cached.diagnostics);
        return Ok((cached.spirv, cached.files));
    }
    let root_before = fs::read(path).ok();
    let start = Instant::now();
    // slangc lists the files it read only beside SPIR-V it writes to a file.
    let written = Written::new().map_err(|error| {
        let temporary = std::env::temp_dir();
        Error::new(
            codes::RENDERER_SHADER_FILES,
            format!(
                "can't make a directory in {} for slangc to compile shader {name:?} at {} into",
                temporary.display(),
                path.display()
            ),
        )
        .with_source(error)
    })?;
    let mut command = Command::new(slangc);
    command
        .arg(path)
        .args(["-target", "spirv", "-fvk-use-entrypoint-name"])
        // Unoptimized, because of an AMD driver bug. slangc's optimizer turns a struct read through
        // an address, like `*push.frame`, into reads of the fields used (2026.20 always, the Vulkan
        // SDK's 2025.23.2 where few are). AMD's driver (25.10.30.02) compiles those as reads
        // through the wrong address, losing the device. Unoptimized, slangc reads the whole struct,
        // which AMD compiles right. Drop it once AMD's driver does.
        .arg("-O0")
        // Like glam lays matrices out. It's slangc's default too, but per Slang's docs only for
        // legacy reasons: elsewhere the default is row-major.
        .arg("-matrix-layout-column-major")
        // A function marked for one stage but compiled as the other.
        .args(["-warnings-as-errors", "38006"])
        // Parameters sharing a binding, like the bindless set's 2D textures and cubes do. Vulkan
        // allows it, and reads each slot as what it holds.
        .args(["-warnings-disable", "39001"])
        .args(["-entry", "vertex_main", "-stage", "vertex"])
        .args(["-entry", "fragment_main", "-stage", "fragment"])
        .arg("-o")
        .arg(&written.spirv)
        .arg("-depfile")
        .arg(&written.depfile);
    let output = command.output().map_err(|error| {
        Error::new(
            codes::RENDERER_NO_SLANGC,
            format!(
                "can't run slangc, {}, to compile shader {name:?}; run `gg setup` (`cargo gg \
                 setup` in the engine's workspace), or set SLANGC to slangc's path, and rebuild",
                slangc.display()
            ),
        )
        .with_source(error)
    })?;
    // One per line, without the carriage returns slangc adds on Windows.
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    let diagnostics = diagnostics.lines().collect::<Vec<_>>().join("\n");
    let diagnostics = diagnostics.trim_end();
    if !output.status.success() {
        return Err(Error::new(
            codes::RENDERER_BAD_SHADER,
            format!(
                "shader {name:?} at {} doesn't compile ({}):\n{diagnostics}",
                path.display(),
                output.status
            ),
        ));
    }
    warn_diagnostics(name, path, diagnostics);
    let unreadable = |file: &Path, error: io::Error| {
        Error::new(
            codes::RENDERER_SHADER_FILES,
            format!(
                "can't read {}, which slangc wrote as it compiled shader {name:?} at {}",
                file.display(),
                path.display()
            ),
        )
        .with_source(error)
    };
    let depfile =
        fs::read(&written.depfile).map_err(|error| unreadable(&written.depfile, error))?;
    let Some(files) = depfile_files(&depfile) else {
        let named = io::Error::other("it names a file whose name isn't UTF-8");
        return Err(unreadable(&written.depfile, named));
    };
    if files.is_empty() {
        let listed = io::Error::other("it lists no files");
        return Err(unreadable(&written.depfile, listed));
    }
    let spirv = fs::read(&written.spirv).map_err(|error| unreadable(&written.spirv, error))?;
    if let Some(entry) = Cached::capture(path, root_before.as_deref(), &files, &spirv, diagnostics)
    {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.insert(key, entry);
    }
    debug!(
        shader = name,
        path = %path.display(),
        ms = gg_core::log::millis(start.elapsed()),
        "Shader compiled"
    );
    Ok((spirv, files))
}

/// Where slangc writes a compile's SPIR-V and file list.
///
/// It's a directory of its own in the OS's temporary directory, removed on drop. The temporary
/// directory is shared on Unix, so the name is random and only the user can write in it. So no one
/// else can have made it, or planted anything slangc would write through or this would read.
struct Written {
    dir: PathBuf,
    spirv: PathBuf,
    depfile: PathBuf,
}

impl Written {
    /// Fails if anything is at its name.
    fn new() -> io::Result<Self> {
        static COMPILES: AtomicU64 = AtomicU64::new(0);
        let compile = COMPILES.fetch_add(1, Ordering::Relaxed);
        let random = RandomState::new().hash_one(compile);
        let name = format!("gg-shader-{}-{compile}-{random:016x}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700).create(&dir)?;
        #[cfg(not(unix))]
        fs::create_dir(&dir)?;
        Ok(Self {
            spirv: dir.join("shader.spv"),
            depfile: dir.join("shader.d"),
            dir,
        })
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a temporary directory left behind is only clutter"
        )]
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The files `depfile` (slangc's) lists as its output's sources, each once, in order.
///
/// `None` if a name isn't a path here, because non-UTF-8 isn't a path outside Unix. The depfile is
/// a Makefile rule, `target: prerequisites`:
///
/// - A backslash escapes a colon, a space, a `#` or a backslash.
/// - `$$` is `$`.
/// - A backslash ending a line continues the rule.
///
/// Names are bytes, as on Unix, which slangc writes as given.
fn depfile_files(depfile: &[u8]) -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut word = Vec::new();
    let mut targets_done = false;
    let mut bytes = depfile.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => match bytes.peek() {
                Some(&next @ (b':' | b' ' | b'#' | b'\\')) => {
                    word.push(next);
                    bytes.next();
                }
                Some(b'\r' | b'\n') => {
                    // A continued line: a space between words.
                    if bytes.next() == Some(b'\r') && bytes.peek() == Some(&b'\n') {
                        bytes.next();
                    }
                    end_word(&mut word, targets_done, &mut files)?;
                }
                _ => word.push(b'\\'),
            },
            b'$' if bytes.peek() == Some(&b'$') => {
                word.push(b'$');
                bytes.next();
            }
            // The rule's targets end at the first colon that isn't escaped.
            b':' if !targets_done => {
                targets_done = true;
                word.clear();
            }
            b'\n' => {
                end_word(&mut word, targets_done, &mut files)?;
                targets_done = false;
            }
            byte if byte.is_ascii_whitespace() => end_word(&mut word, targets_done, &mut files)?,
            byte => word.push(byte),
        }
    }
    end_word(&mut word, targets_done, &mut files)?;
    Some(files)
}

/// Ends `word`, adding it to `files` once the targets are done, unless already there.
fn end_word(word: &mut Vec<u8>, targets_done: bool, files: &mut Vec<PathBuf>) -> Option<()> {
    let word = std::mem::take(word);
    if targets_done && !word.is_empty() {
        let file = path(word)?;
        if !files.contains(&file) {
            files.push(file);
        }
    }
    Some(())
}

/// The files slangc's diagnostics in `message` name, each once, in order: each file a diagnostic
/// is in, and each include it couldn't find.
///
/// A failed compile writes no depfile, so a file watcher watches these instead.
///
/// - A location is ` --> path:line:column`, or in older slangc releases `path(line): error`
///   (or another severity).
/// - A missing include, `failed to find include file 'name'`, is from the directory of the file
///   naming it. slangc gives that file's location first.
/// - A path is as slangc found it: relative to the current directory if the shader's was.
pub fn files_slangc_named(message: &str) -> Vec<PathBuf> {
    const MISSING: &str = "failed to find include file '";
    let mut files: Vec<PathBuf> = Vec::new();
    let mut at: Option<PathBuf> = None;
    for line in message.lines() {
        if let Some(file) = location(line) {
            if !files.contains(&file) {
                files.push(file.clone());
            }
            at = Some(file);
        }
        let Some((_, rest)) = line.split_once(MISSING) else {
            continue;
        };
        let Some((name, _)) = rest.split_once('\'') else {
            continue;
        };
        let dir = at
            .as_deref()
            .and_then(Path::parent)
            .unwrap_or(Path::new(""));
        let file = dir.join(name);
        if !files.contains(&file) {
            files.push(file);
        }
    }
    files
}

/// The file a line of slangc's diagnostics locates, if it locates one.
fn location(line: &str) -> Option<PathBuf> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if let Some(rest) = line.trim_start().strip_prefix("--> ") {
        let (rest, column) = rest.trim_end().rsplit_once(':')?;
        let (path, line) = rest.rsplit_once(':')?;
        return (digits(line) && digits(column) && !path.is_empty()).then(|| PathBuf::from(path));
    }
    let (before, rest) = line.split_once("): ")?;
    let (path, line) = before.rsplit_once('(')?;
    let severity = ["error", "warning", "note", "fatal"];
    let diagnostic = severity.iter().any(|severity| rest.starts_with(severity));
    (diagnostic && digits(line) && !path.is_empty()).then(|| PathBuf::from(path))
}

/// `bytes` as a path: any bytes on Unix, UTF-8 elsewhere, because slangc writes names on Windows as
/// UTF-8.
#[cfg(unix)]
fn path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes).into())
}

#[cfg(not(unix))]
fn path(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use gg_core::math::{Mat3, Vec3, Vec4};

    use super::*;
    use crate::Texture;

    fn fixture(file: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/shaders")
            .join(file)
    }

    /// File names, without directories.
    fn names(files: &[PathBuf]) -> Vec<Option<&str>> {
        (files.iter())
            .map(|file| file.file_name().and_then(|name| name.to_str()))
            .collect()
    }

    /// Added or replaced, waiting to be taken, in order.
    fn adds(shaders: &Shaders) -> Vec<&Added> {
        (shaders.changes.iter())
            .filter_map(|change| match change {
                Change::Added(added) => Some(&**added),
                Change::Removed(_) => None,
            })
            .collect()
    }

    /// The test's own directory, emptied, and removed as the test ends, failed or not.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("gg-shader-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("a directory");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_shader_that_doesnt_compile_names_itself_and_takes_no_handle() {
        let mut shaders = Shaders::default();
        for file in ["no_fragment.slang", "missing.slang"] {
            let path = fixture(file);
            let error = shaders
                .add::<[f32; 3], ()>("broken", &path, Blend::Opaque)
                .expect_err("a shader that doesn't compile");
            assert_eq!(error.code(), codes::RENDERER_BAD_SHADER, "{file}");
            let message = error.to_string();
            assert!(
                message.contains("\"broken\"") && message.contains(&path.display().to_string()),
                "{message}"
            );
        }
        let mut flat = || {
            shaders.add::<[f32; 3], [f32; 4]>("flat", &fixture("flat_color.slang"), Blend::Opaque)
        };
        // After the engine's sprite shader.
        assert_eq!(flat().map(|shader| shader.index).ok(), Some(1));
        assert_eq!(flat().map(|shader| shader.index).ok(), Some(2));
    }

    /// Adds shader `file`, drawing `V` with `P`, to `shaders`.
    fn keeps_to_it<V: ShaderData, P: ShaderData>(shaders: &mut Shaders, file: &str) {
        let added = shaders.add::<V, P>(file, &fixture(file), Blend::Opaque);
        added.unwrap_or_else(|error| panic!("{file}: {error:#}"));
        assert_eq!(misread::<V, P>(file), [""; 0], "{file}");
    }

    /// What shader `file`, drawing `V` with `P`, warns that it reads other fields for.
    fn misread<V: ShaderData, P: ShaderData>(file: &str) -> Vec<String> {
        let (spirv, _) = compile(Path::new(SLANGC), file, &fixture(file)).expect(file);
        let types = Types::of::<V, P>();
        assert_eq!(spirv::breaches(&spirv, &types), [""; 0], "{file}");
        spirv::misread(&spirv, &types)
    }

    /// Why shader `file`, drawing `V` with `P`, is refused for breaking the contract. The refused
    /// shader takes no handle.
    fn refusal<V: ShaderData, P: ShaderData>(file: &str) -> String {
        let mut shaders = Shaders::default();
        let path = fixture(file);
        let error = (shaders.add::<V, P>(file, &path, Blend::Opaque)).expect_err(file);
        assert_eq!(error.code(), codes::RENDERER_SHADER_MISMATCH, "{error:#}");
        assert!(shaders.sources().is_empty(), "{file}");
        assert_eq!(shaders.changes.len(), 1, "{file}: the sprite shader alone");
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        message
    }

    #[test]
    fn the_engines_shaders_and_the_fixtures_keep_to_the_contract() {
        let models = Types::of::<PackedVertex, model::Params>();
        let engines = [
            (sprite::SPIRV, Types::of::<Corner, Params>()),
            (grid::SPIRV, Types::of::<Vec2, grid::Params>()),
            (text::SPIRV, Types::of::<Corner, text::Params>()),
            (panel::SPIRV, Types::of::<Corner, panel::Params>()),
            (model::OPAQUE_SPIRV, models),
            (model::MASKED_SPIRV, models),
            (model::BLENDED_SPIRV, models),
        ];
        for (spirv, types) in engines {
            assert!(spirv::breaches(spirv, &types).is_empty(), "{types:?}");
            assert_eq!(spirv::misread(spirv, &types), [""; 0]);
        }
        // `circle` and `line` are built-in engine shaders (never rewritten by `bound_indices`)
        // whose only 2D `textures[]` access is `Frame::split.depth`, so slangc strips the unused
        // `texture_slots` binding from their SPIR-V.
        for (spirv, types) in [
            (circle::SPIRV, Types::of::<Corner, circle::Params>()),
            (line::SPIRV, Types::of::<Corner, line::Params>()),
        ] {
            assert!(
                spirv::engine_breaches(spirv, &types).is_empty(),
                "{types:?}"
            );
            assert_eq!(spirv::misread(spirv, &types), [""; 0]);
        }
        let mut shaders = Shaders::default();
        keeps_to_it::<[f32; 3], [f32; 4]>(&mut shaders, "flat_color.slang");
        keeps_to_it::<[f32; 5], [u32; 2]>(&mut shaders, "textured.slang");
        // Raw words, one of which it reads as a float.
        keeps_to_it::<[f32; 5], [u32; 3]>(&mut shaders, "level.slang");
        keeps_to_it::<[f32; 7], ()>(&mut shaders, "vertex_color.slang");
        // Given parameters it doesn't read, and reading no push constants at all.
        keeps_to_it::<[f32; 7], [f32; 4]>(&mut shaders, "vertex_color.slang");
        keeps_to_it::<[f32; 3], ()>(&mut shaders, "no_push_constants.slang");
        keeps_to_it::<[f32; 3], [f32; 4]>(&mut shaders, "moving.slang");
        assert_eq!(shaders.sources().len(), 7);
    }

    /// What `fields.slang` reads its vertices as.
    #[repr(C)]
    #[derive(Clone, Copy, ShaderData)]
    struct Drawn {
        position: Vec3,
        uv: Vec2,
    }

    #[repr(C)]
    #[derive(Clone, Copy, ShaderData)]
    struct Lamp {
        color: Vec3,
        power: f32,
    }

    #[expect(dead_code, reason = "its size alone matters")]
    #[repr(u32)]
    #[derive(Clone, Copy, ShaderData)]
    enum Kind {
        Flat,
        Lit,
    }

    /// `fields.slang`'s `Params`, with the types of three pairs of its fields that a test changes.
    macro_rules! params {
        ($name:ident { $($first:tt)* } { $($kinds:tt)* } { $($lamps:tt)* }) => {
            #[repr(C)]
            #[derive(Clone, Copy, ShaderData)]
            struct $name {
                $($first)*
                $($kinds)*
                size: Vec2,
                turn: Mat3,
                place: [Vec3; 4],
                points: [Vec2; 3],
                $($lamps)*
                wrapped: Vec4,
            }
        };
    }

    #[test]
    fn a_shader_that_reads_other_fields_than_rust_writes_says_which() {
        const FILE: &str = "fields.slang";
        params!(Same
            { base_color: Vec4, speed: f32, cells: f32, texture: Texture, }
            { packed: u32, offset: i32, kind: Kind, shown: u32, }
            { lamps: [Lamp; 2], sun: Lamp, pad: [f32; 2], });
        assert_eq!(misread::<Drawn, Same>(FILE), [""; 0]);
        // Renamed, joined, split, packed, of the other sign, and with fillers elsewhere.
        params!(Alike
            { _pad: Vec3, alpha: f32, rate_and_count: Vec2, image: i32, }
            { packed: [u8; 4], shift: u32, mode: u16, kind: u16, visible: [bool; 4], }
            { lights: [Vec4; 2], sun_color: [f32; 3], sun_power: f32, _pad1: [u32; 2], });
        assert_eq!(misread::<[f32; 5], Alike>(FILE), [""; 0]);

        // Two floats swapped, and two integers.
        params!(Swapped
            { base_color: Vec4, cells: f32, speed: f32, texture: Texture, }
            { offset: i32, packed: u32, kind: Kind, shown: u32, }
            { sun: Lamp, lamps: [Lamp; 2], pad: [f32; 2], });
        let swapped = type_name::<Swapped>();
        let [says] = &misread::<Drawn, Swapped>(FILE)[..] else {
            panic!("one struct is wrong")
        };
        let lines: Vec<&str> = says.lines().collect();
        assert_eq!(
            lines[..3],
            [
                &*format!(
                    "has other fields in `Params` than Rust has in `{swapped}`, so it draws \
                     with wrong values:"
                ),
                "`cells`, f32 at byte 16 of `Swapped`, is float at byte 20 of `Params`, which has \
                 `speed`, float at byte 16",
                "`speed`, f32 at byte 20 of `Swapped`, is float at byte 16 of `Params`, which has \
                 `cells`, float at byte 20",
            ]
        );
        assert!(says.contains("`offset`, i32 at byte 28"), "{says}");
        assert!(
            says.contains("`lamps[0].power`, f32 at byte 188 of `Swapped`, is float at byte 172"),
            "{says}"
        );
        assert!(says.contains("\nDeclare the same fields"), "{says}");

        // Of another type, in a vertex too.
        #[repr(C)]
        #[derive(Clone, Copy, ShaderData)]
        struct Packed {
            position: Vec3,
            uv: [u32; 2],
        }
        params!(Retyped
            { base_color: Vec4, speed: f32, cells: u32, texture: f32, }
            { packed: u32, offset: i32, kind: Kind, shown: u32, }
            { lamps: [Lamp; 2], sun: Lamp, pad: [f32; 2], });
        let says = misread::<Packed, Retyped>(FILE);
        assert_eq!(says.len(), 2, "{says:?}");
        assert!(
            says[0].contains(
                "`uv`, [u32; 2] at byte 12 of `Packed`, is read as `uv`, float2 at byte 12 of \
                 `Vertex`"
            ),
            "{}",
            says[0]
        );
        for line in [
            "`cells`, u32 at byte 20 of `Retyped`, is read as `cells`, float at byte 20 of `Params`",
            "`texture`, f32 at byte 24 of `Retyped`, is read as `texture`, uint at byte 24 of",
        ] {
            assert!(says[1].contains(line), "{}", says[1]);
        }
    }

    /// A shader returning no motion returns zeros there, whether it writes depth or blends. A
    /// shader returning its own motion keeps it. Each keeps to the contract.
    #[test]
    fn shaders_return_motion() {
        let mut shaders = Shaders::default();
        let (flat, moving) = (fixture("flat_color.slang"), fixture("moving.slang"));
        let added = [
            ("opaque", &flat, Blend::Opaque),
            ("blended", &flat, Blend::Alpha),
            ("moving", &moving, Blend::Opaque),
        ];
        for (name, path, blend) in added {
            (shaders.add::<[f32; 3], [f32; 4]>(name, path, blend)).expect("a shader");
        }
        let types = Types::of::<[f32; 3], [f32; 4]>();
        let locations: Vec<(&str, Vec<u32>)> = (adds(&shaders).into_iter().skip(1))
            .map(|added| {
                let breaches = spirv::breaches(&added.spirv, &types);
                assert!(breaches.is_empty(), "{}: {breaches:?}", added.name);
                (added.name.as_str(), spirv::fragment_locations(&added.spirv))
            })
            .collect();
        assert_eq!(
            locations,
            [
                ("opaque", vec![0, 1, 2, 3]),
                ("blended", vec![0, 1, 2, 3]),
                ("moving", vec![0, 1, 2, 3]),
            ]
        );
        // One that returns its own motion keeps it untouched by `return_no_motion`, and receives
        // only the unlit mask at location 3.
        let compiled = |path| {
            compile(Path::new(SLANGC), "again", path)
                .expect("compiles")
                .0
        };
        let as_added = |name: &str| {
            let added = adds(&shaders).into_iter().find(|added| added.name == name);
            added.expect("added").spirv.clone()
        };
        let moving_spirv = spirv::decorate_non_uniform(compiled(&moving));
        assert_eq!(
            as_added("moving"),
            spirv::return_unlit(moving_spirv.clone(), Blend::Opaque)
        );
        assert_eq!(spirv::return_no_motion(moving_spirv.clone()), moving_spirv);
    }

    /// The engine's shaders drawing into the game's view without writing depth still return
    /// something at the motion and lit-mask locations. Their pipelines don't write motion, but
    /// lavapipe may: see `GraphicsDesc::format` in gg-gpu.
    #[test]
    fn the_engines_shaders_that_draw_into_the_view_return_motion() {
        let shaders: [(&str, &[u8]); 3] = [
            (
                "particles",
                include_bytes!(concat!(env!("OUT_DIR"), "/particles.spv")),
            ),
            ("sky", include_bytes!(concat!(env!("OUT_DIR"), "/sky.spv"))),
            (
                "atmosphere's sky",
                include_bytes!(concat!(env!("OUT_DIR"), "/atmosphere_sky.spv")),
            ),
        ];
        for (name, spirv) in shaders {
            assert_eq!(spirv::fragment_locations(spirv), [0, 1, 2, 3], "{name}");
        }
    }

    #[test]
    fn a_shader_that_breaks_the_contract_says_each_way_and_takes_no_handle() {
        type Vertex = [f32; 3];
        type Color = [f32; 4];
        let says = |message: String, ways: &[&str]| {
            for way in ways {
                assert!(message.contains(way), "doesn't say {way:?}: {message}");
            }
        };
        says(
            refusal::<Color, Color>("flat_color.slang"),
            &["its vertices, Vertex, take 12 bytes, where its vertex type, [f32; 4], takes 16"],
        );
        says(
            refusal::<Vertex, Vertex>("flat_color.slang"),
            &["its parameters, Params, take 16 bytes, where its type of parameters, [f32; 3]"],
        );
        says(
            refusal::<Vertex, ()>("flat_color.slang"),
            &["it reads parameters through params, but it's added without them"],
        );
        // Unread parameters of part of a word. They would put every later draw's off their words.
        says(
            refusal::<[f32; 7], [u16; 3]>("vertex_color.slang"),
            &["its type of parameters, [u16; 3], takes 6 bytes, not a whole number of 4-byte"],
        );
        says(
            refusal::<Vertex, Color>("push_reordered.slang"),
            &[
                "its push constants' vertices isn't a float4x4",
                "it reads clip_from_world from its push constants at byte 16",
            ],
        );
        says(
            refusal::<Vertex, Color>("push_extra.slang"),
            &[
                "its push constants' view isn't a float2",
                "its frame's data, Frame, take 1172 bytes, past the 1160 the engine's take",
                "it reads brightness from its push constants, past the 128 bytes",
            ],
        );
        says(
            refusal::<Vertex, Color>("float_ids.slang"),
            &["its push constants' ids isn't the address of uint2s"],
        );
        // 8-byte parameters where the IDs go, and IDs where the parameters go. These would pass for
        // each other.
        says(
            refusal::<Vertex, [u32; 2]>("ids_after_params.slang"),
            &["its push constants' params isn't the address of uint2s"],
        );
        says(
            refusal::<Vertex, Color>("writes_vertices.slang"),
            &["it writes through an address the engine pushes"],
        );
        says(
            refusal::<Vertex, Color>("other_resources.slang"),
            &[
                "it binds a buffer, tints, at set 0, binding 2",
                "it binds a storage image, canvas, at set 1, binding 0",
            ],
        );
        says(
            refusal::<[f32; 5], [u32; 2]>("wrong_bindings.slang"),
            &[
                "it binds textures of integers, textures, at set 0, binding 0",
                "it binds samplers, samplers, at set 0, binding 2",
            ],
        );
        says(
            refusal::<Vertex, Color>("vertex_inputs.slang"),
            &[
                "its vertex stage reads BaseVertex",
                "its vertex stage reads offset at location 0 as a vertex attribute",
                "DrawParameters",
            ],
        );
        says(
            refusal::<Vertex, Color>("outputs.slang"),
            &[
                "its fragment stage returns its color, color, as what isn't a float4",
                "its fragment stage returns its motion, motion, as what isn't a float4",
                "its fragment stage writes glow at location 4",
            ],
        );
        says(
            refusal::<Vertex, Color>("no_id.slang"),
            &["its fragment stage writes no entity ID at location 1"],
        );
        says(
            refusal::<Vertex, Color>("signed_id.slang"),
            &["its fragment stage writes its ID, id, as int2: write uint2"],
        );
        says(
            refusal::<Vertex, Color>("doubles.slang"),
            &["Float64, for `double`"],
        );
    }

    #[test]
    fn shaders_sample_through_the_bindless_set_non_uniformly() {
        let mut shaders = Shaders::default();
        for alpha in [
            AlphaMode::Opaque,
            AlphaMode::Mask { cutoff: 0.5 },
            AlphaMode::Blend,
        ] {
            shaders.model(alpha);
        }
        let textured = fixture("textured.slang");
        (shaders.add::<[f32; 5], [u32; 2]>("textured", &textured, Blend::Alpha)).expect("a shader");
        let level = fixture("level.slang");
        (shaders.add::<[f32; 5], [u32; 3]>("level", &level, Blend::Alpha)).expect("a shader");
        // The sprite shader, three model shaders and two games'. Each samples a texture by an
        // instance's index. The model shaders sample the sky's light too, by the frame's indices,
        // which are uniform across a draw.
        assert_eq!(shaders.changes.len(), 6);
        let non_uniform = |name: &str, spirv: &[u8]| {
            let sampled = spirv::sampled_images(spirv);
            assert!(
                sampled.iter().any(|&(_, decorated, _)| decorated)
                    && (sampled.iter()).all(|&(_, decorated, of)| decorated || !of),
                "{name}: {sampled:?}"
            );
        };
        for added in adds(&shaders) {
            non_uniform(&added.name, &added.spirv);
        }
        // Shading the view from its visibility buffer, each pixel taking its own material.
        let shading = super::non_uniform(crate::mesh::VISIBILITY_SPIRV);
        non_uniform("visibility shading", &shading);
    }

    /// A game's shader indexes the bindless set only within it, however it's added: from its
    /// source, from a package, or compiled again.
    ///
    /// Its indices come from a draw's parameters, which can come from another run. Each, unsigned
    /// or signed, is bounded by its array's count: 65,536 for textures and cubes, 10 for samplers
    /// and comparisons. A bounded index is `NonUniform` like the index it bounds. The engine's own
    /// shaders stay as built.
    #[test]
    fn games_shaders_index_the_bindless_set_only_within_it() {
        type Vertex = [f32; 5];
        type Indices = [u32; 2];
        let unbounded = |spirv: &[u8]| {
            let indices = spirv::bindless_indices(spirv);
            let none = indices.iter().all(|(_, bound, _)| bound.is_none());
            assert!(!indices.is_empty() && none, "{indices:?}");
            indices
        };
        // The indices of `raw`, each bounded by its array's count.
        let bounded = |raw: &[u8]| -> Vec<(String, Option<u32>, bool)> {
            let count = |array: &str| match array {
                "textures" | "cubes" => gg_gpu::TEXTURES,
                _ => gg_gpu::SAMPLERS,
            };
            (unbounded(raw).into_iter())
                .map(|(array, _, non_uniform)| {
                    let count = count(&array);
                    (array, Some(count), non_uniform)
                })
                .collect()
        };
        let spirv_of = |shaders: &Shaders, index| {
            let added = adds(shaders).into_iter().find(|added| added.index == index);
            added.expect("added").spirv.clone()
        };
        let (types, blend) = (Types::of::<Vertex, Indices>(), Blend::Opaque);
        let mut shaders = Shaders::default();
        for file in ["textured.slang", "signed_indices.slang"] {
            let path = fixture(file);
            let (raw, _) = compile_shader(file, &path).expect("compiles");
            let arrays = ["textures", "samplers"].map(|array| (array.to_owned(), None, true));
            assert_eq!(unbounded(&raw), arrays, "{file} as slangc compiles it");
            let added = shaders.add::<Vertex, Indices>(file, &path, blend);
            let added = added.expect(file).index;
            let packaged = shaders.add_compiled::<Vertex, Indices>(file, &path, raw.clone(), blend);
            let packaged = packaged.expect(file).index;
            let again = (shaders.sources().last()).expect("a source").compile();
            let again = again.expect(file).spirv;
            let expected = bounded(&raw);
            for (how, spirv) in [
                ("added", spirv_of(&shaders, added)),
                ("from a package", spirv_of(&shaders, packaged)),
                ("compiled again", again),
            ] {
                assert_eq!(spirv::bindless_indices(&spirv), expected, "{file} {how}");
                let breaches = spirv::breaches(&spirv, &types);
                assert!(breaches.is_empty(), "{file} {how}: {breaches:?}");
            }
        }
        // The model shader's source as a game's, which also reads cubes and comparisons, by its
        // frame's indices and by constants, uniform across a draw.
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("shaders/model_opaque.slang");
        let (raw, _) = compile_shader("model", &source).expect("compiles");
        let added = shaders.add::<PackedVertex, model::Params>("model", &source, blend);
        let added = spirv_of(&shaders, added.expect("a shader").index);
        let indices = spirv::bindless_indices(&added);
        assert_eq!(indices, bounded(&raw));
        let arrays: HashSet<&str> = indices.iter().map(|(array, ..)| array.as_str()).collect();
        let all = HashSet::from(["textures", "cubes", "samplers", "comparisons"]);
        assert_eq!(arrays, all);
        assert!(indices.iter().any(|&(_, _, non_uniform)| !non_uniform));
        // The engine's sprite shader samples by its parameters' indices, unbounded.
        unbounded(&adds(&shaders)[0].spirv);
    }

    /// The model shaders load the whole frame's data, unoptimized (`compile` says why). Reaching in
    /// for only its lights' or materials' address makes a pointer to a pointer in buffer memory.
    #[test]
    fn the_model_shaders_load_the_frame_whole() {
        let shaders = [
            ("opaque", model::OPAQUE_SPIRV),
            ("masked", model::MASKED_SPIRV),
            ("masked shadows", model::MASKED_SHADOW_SPIRV),
            ("opaque normals", model::OPAQUE_NORMALS_SPIRV),
            ("masked normals", model::MASKED_NORMALS_SPIRV),
            ("opaque lamp shadows", model::OPAQUE_LAMP_SPIRV),
            ("masked lamp shadows", model::MASKED_LAMP_SPIRV),
            ("blended", model::BLENDED_SPIRV),
            ("masked visibility", model::MASKED_VISIBILITY_SPIRV),
            (
                "masked visibility",
                model::MASKED_VISIBILITY_PRIMITIVE_SPIRV,
            ),
            ("visibility shading", crate::mesh::VISIBILITY_SPIRV),
        ];
        for (name, spirv) in shaders {
            assert_eq!(spirv::buffer_pointers_to_pointers(spirv), 0, "{name}");
        }
    }

    /// The cull, gather and depth pyramid shaders take every address from push constants (they say
    /// why), none from buffer memory. The model shaders' frame holds some, so the check would find
    /// them.
    #[test]
    fn the_cull_shader_holds_no_addresses_in_buffers() {
        let culling = [
            crate::mesh::CULL_SPIRV,
            crate::mesh::GATHER_SPIRV,
            crate::mesh::PYRAMID_SPIRV,
        ];
        for spirv in culling {
            assert_eq!(spirv::buffer_structs_holding_pointers(spirv), 0);
        }
        let frame = spirv::buffer_structs_holding_pointers(model::OPAQUE_SPIRV);
        assert!(frame > 0, "the model shader's frame holds addresses");
    }

    /// The path tracer's modules for devices without ray queries declare neither ray queries nor
    /// 64-bit integers, which a device enables only with ray queries (gg-gpu). The other modules
    /// declare both, so the check would find them.
    #[test]
    fn the_walked_tracer_needs_nothing_ray_queries_bring() {
        // SPIR-V's Int64 and RayQueryKHR.
        let brought = [11, 4472];
        for walked in [crate::trace::WALKED, crate::trace::WALKED_IN_AIR] {
            let walked = spirv::capabilities(walked);
            assert!(brought.iter().all(|c| !walked.contains(c)), "{walked:?}");
        }
        for queried in [crate::trace::QUERIED, crate::trace::QUERIED_IN_AIR] {
            let queried = spirv::capabilities(queried);
            assert!(brought.iter().all(|c| queried.contains(c)), "{queried:?}");
        }
    }

    /// Single-workgroup reductions write their buffer results from the block that returns, without
    /// a `thread == 0` branch around the store, which drops the pushed pointer on AMD 25.10.30.02
    /// under slangc 2026.20.
    #[test]
    fn the_reduction_shaders_store_without_branching() {
        let (stores, returning, returns) =
            spirv::buffer_stores_in_return_block(crate::exposure::SPIRV, "average_main");
        assert_eq!((stores, returning, returns), (1, 1, 1), "exposure");
    }

    /// No SPIR-V the build compiled passes a ray query to a function: the RTX 4090's driver 621.24
    /// ignores opacity micromaps for such a query, finding the same hits slower, which no image
    /// shows (trace.slang's `proceed`). 621.47 doesn't. The tracer's SPIR-V declares some, which
    /// the check would find.
    #[test]
    fn no_shader_passes_a_ray_query_to_a_function() {
        let mut declared = 0;
        for entry in std::fs::read_dir(env!("OUT_DIR")).expect("the build's SPIR-V") {
            let path = entry.expect("an entry").path();
            if path.extension().is_some_and(|extension| extension == "spv") {
                let spirv = std::fs::read(&path).expect("SPIR-V");
                let (queries, passed) = spirv::ray_queries(&spirv);
                assert_eq!(passed, 0, "{}", path.display());
                declared += queries;
            }
        }
        assert!(declared > 0, "no shader declares a ray query");
    }

    /// No shader copies a constant array of more than 64 entries into a variable. slangc,
    /// unoptimized, copies a `static const` array into a new variable at each read, and llvmpipe
    /// took seconds to compile each lit pipeline that read GGX's albedo so. Such tables go in a
    /// buffer, as ggx_albedo.slang's do.
    #[test]
    fn no_shader_copies_a_large_array() {
        let mut read = 0;
        for entry in std::fs::read_dir(env!("OUT_DIR")).expect("the build's SPIR-V") {
            let path = entry.expect("an entry").path();
            if path.extension().is_some_and(|extension| extension == "spv") {
                let copied = spirv::copied_constant_arrays(&std::fs::read(&path).expect("SPIR-V"));
                let large = copied.iter().any(|&length| length > 64);
                assert!(!large, "{} copies arrays of {copied:?}", path.display());
                read += 1;
            }
        }
        assert!(read > 0, "no SPIR-V");
    }

    /// Every kernel that both loads and writes at one address, by any load or store that isn't
    /// volatile, is listed here. Under [`gg_gpu::QUICK_LOADS`], one that loads what its own dispatch
    /// wrote may find what was there before, on macOS alone and now and then, which no picture shows.
    ///
    /// Before you list a kernel, read it. It belongs here if each word it loads was written by
    /// an earlier dispatch, or is loaded before it's written. Otherwise it needs trace.slang's
    /// `reread` and `rewrite`.
    #[test]
    fn kernels_that_load_what_they_write_are_known() {
        const KNOWN: [&str; 24] = [
            // What the view's first pass kept, in its second. A run's counts, each before its sum.
            "cull choose_main",
            "cull offsets_main",
            // Particles of the frame before, and each one's own place before it moves.
            "emit emit_main",
            "emit moved_main",
            // The level below, which has a dispatch of its own.
            "pose pose_nodes_main",
            "pyramid reduce_main",
            "reflections reduce_main",
            // The count of rays, beside the groups made of it.
            "reflections prepare_dispatch_main",
            // Each pixel's own ray before what it found takes its place.
            "reflections trace_main",
            "trace rt_reflections_main",
            // Each point's depth and normal, and each way aimed round lamps, beside what rays find.
            "trace near_main",
            "trace probes_main",
            // Each pair's own row before its flags. `irradiance_main` sets a bit that only a later
            // pass reads.
            "probes irradiance_main",
            "probes states_main",
            // Other parts of the emitters' tree than they write, or by `reread`.
            "trace emitters_leaves_main",
            "trace emitters_morton_main",
            "trace emitters_partition_main",
            "trace emitters_radix_hist_main",
            "trace emitters_radix_scan_main",
            "trace emitters_radix_scatter_main",
            "trace emitters_subtrees_main",
            "trace emitters_topology_main",
            "trace emitters_trunk_main",
            // The weights before the shares take their place, and the shares by `reread`.
            "trace sky_main",
        ];
        let mut found = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(env!("OUT_DIR")).expect("the build's SPIR-V") {
            let path = entry.expect("an entry").path();
            if path.extension().is_none_or(|extension| extension != "spv") {
                continue;
            }
            let file = path.file_stem().expect("a name").to_string_lossy();
            // `trace_walked` and its like are one source, compiled with other macros.
            let source = ["trace", "reflections"].into_iter();
            let mut source = source.filter(|source| file.starts_with(source));
            let source = source.next().unwrap_or(&file);
            for kernel in gg_gpu::kernels::kernels(&std::fs::read(&path).expect("SPIR-V"), None) {
                let name = format!("{source} {}", kernel.name);
                assert!(
                    kernel.reads_back < 2,
                    "{name} loads what it writes in two buffers"
                );
                if kernel.reads_back > 0 {
                    found.insert(name);
                }
            }
        }
        let known = KNOWN.map(str::to_owned).into();
        let new: Vec<&String> = found.difference(&known).collect();
        assert!(new.is_empty(), "read these, as the test says: {new:?}");
        let gone: Vec<&String> = known.difference(&found).collect();
        assert!(gone.is_empty(), "no longer load what they write: {gone:?}");
    }

    #[test]
    fn a_shader_compiled_again_lists_its_files_and_replaces_itself() {
        let dir = Scratch::new("compiled-again");
        let shaders_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("shaders");
        let files = [
            "model_opaque.slang",
            "model.slang",
            "shading.slang",
            "common.slang",
            "mesh.slang",
            "bounce.slang",
            "aerial.slang",
            "ggx_albedo.slang",
            "dielectric.slang",
            "lobe.slang",
            "clearcoat.slang",
            "fog.slang",
        ];
        for file in files {
            fs::copy(shaders_dir.join(file), dir.0.join(file)).expect("a copy");
        }
        let path = dir.0.join("model_opaque.slang");
        let mut shaders = Shaders::default();
        let shader = (shaders.add::<PackedVertex, model::Params>("copy", &path, Blend::Opaque))
            .expect("a shader");
        let [source] = shaders.sources() else {
            panic!("one source");
        };
        assert_eq!((source.name(), source.path()), ("copy", path.as_path()));
        let read = files.map(Some);
        assert_eq!(names(source.files()), read, "as it was added");

        // A change to the file it includes.
        let include = dir.0.join("model.slang");
        let text = fs::read_to_string(&include).expect("the include");
        let dimmer = text.replace("* input.color", "* input.color * 0.5");
        fs::write(&include, dimmer).expect("the include changed");
        let compiled = source.compile().expect("the shader compiles again");
        assert_eq!(names(compiled.files()), read);
        let exist = compiled.files().iter().all(|file| file.exists());
        assert!(exist, "{compiled:?}");
        assert_eq!(compiled.source(), source);

        // Before a renderer takes the first compile, the second takes its place. After, the second
        // is queued, and the next takes its place in turn.
        let first_spirv = adds(&shaders)[1].spirv.clone();
        let source = source.clone();
        shaders.replace(compiled);
        assert_eq!(shaders.changes.len(), 2, "the sprite shader and the copy");
        assert_eq!(adds(&shaders)[1].index, shader.index);
        assert_ne!(adds(&shaders)[1].spirv, first_spirv);
        assert!(
            !adds(&shaders)[1].replacement,
            "still the shader added, which comes next"
        );
        shaders.changes.clear();
        shaders.replace(source.compile().expect("the shader compiles again"));
        shaders.replace(source.compile().expect("the shader compiles again"));
        assert_eq!(shaders.changes.len(), 1);
        assert_eq!(adds(&shaders)[0].index, shader.index);
        assert_eq!(adds(&shaders)[0].blend, Blend::Opaque);
        assert!(
            adds(&shaders)[0].replacement,
            "in place of the one a renderer has"
        );

        // A removed shader leaves the sources, so it isn't compiled again. A shader already
        // compiled from its source is dropped. Removing it again does nothing.
        shaders.changes.clear();
        let compiled = source.compile().expect("the shader compiles again");
        shaders.remove(shader);
        shaders.remove(shader);
        assert!(shaders.sources().is_empty());
        assert!(matches!(shaders.changes[..], [Change::Removed(1)]));
        shaders.replace(compiled);
        assert_eq!(shaders.changes.len(), 1, "the replacement was dropped");
        let found = shaders.find::<PackedVertex, model::Params>(Blend::Opaque, |_| true);
        assert!(found.is_none(), "a removed shader isn't found");

        // A change that doesn't compile, and one that breaks the contract.
        fs::write(&include, "struct Vertex {").expect("the include broken");
        let error = source.compile().expect_err("the include doesn't compile");
        assert_eq!(error.code(), codes::RENDERER_BAD_SHADER);
        // Makes the packed vertex, the first struct with a color, a word wider than its type.
        fs::write(&include, &text).expect("the include as it was");
        let shading = dir.0.join("shading.slang");
        let shading_text = fs::read_to_string(&shading).expect("the include's include");
        let wider = shading_text.replacen("uint color;", "uint color;\n    uint extra;", 1);
        assert_ne!(wider, shading_text, "the vertex is wider");
        fs::write(&shading, wider).expect("the include's include changed");
        let error = source.compile().expect_err("a vertex too wide");
        assert_eq!(error.code(), codes::RENDERER_SHADER_MISMATCH);
    }

    #[test]
    #[should_panic(expected = "compiled from another `Shaders`' source")]
    fn a_shader_compiled_from_another_shaders_source_replaces_nothing() {
        let mut other = Shaders::default();
        let colored = fixture("vertex_color.slang");
        (other.add::<[f32; 7], ()>("colored", &colored, Blend::Opaque)).expect("a shader");
        let compiled = other.sources()[0].compile().expect("a shader");
        let mut shaders = Shaders::default();
        let flat = fixture("flat_color.slang");
        (shaders.add::<[f32; 3], [f32; 4]>("flat", &flat, Blend::Opaque)).expect("a shader");
        shaders.replace(compiled);
    }

    /// Both of slangc's forms of location name their files, and a missing include is from the
    /// directory of the file naming it.
    #[test]
    fn diagnostics_name_the_files_they_are_in_and_the_includes_missing() {
        let broken = "shader \"own\" at shaders/own.slang doesn't compile (exit status: 1):\n\
                      error[E30015]: undefined identifier\n --> shaders/lib/new.slang:1:21\n  |\n\
                      1 | float4 f() { return oops; }\n  |                     ^^^^ undefined \
                      identifier 'oops'.\n--'\n\
                      error[E15300]: include file not found\n --> shaders/lib/new.slang:2:10\n  \
                      |\n2 | #include \"deep/gone.slang\"\n  |          ^^^^ failed to find \
                      include file 'deep/gone.slang'\n--'";
        assert_eq!(
            files_slangc_named(broken),
            ["shaders/lib/new.slang", "shaders/lib/deep/gone.slang"].map(PathBuf::from)
        );
        let older = "C:/game/own.slang(1): error 15300: failed to find include file 'lib/x.slang'\n\
                     C:/game/lib/y.slang(3): error 30015: undefined identifier 'oops'.";
        assert_eq!(
            files_slangc_named(older),
            [
                "C:/game/own.slang",
                "C:/game/lib/x.slang",
                "C:/game/lib/y.slang"
            ]
            .map(PathBuf::from)
        );
        assert!(files_slangc_named("can't run slangc (exit status: 1)").is_empty());
    }

    #[test]
    fn depfiles_list_the_files_their_rules_name() {
        let files = |depfile: &[u8]| depfile_files(depfile).expect("names that are paths");
        // Like slangc writes them on Windows: a drive's colon and every backslash escaped.
        let windows = br"C\:\\Temp\\out.spv: C\:\\dev\\a\ dir\\main.slang C\:\\dev\\shared.slang";
        assert_eq!(
            files(windows),
            [r"C:\dev\a dir\main.slang", r"C:\dev\shared.slang"].map(PathBuf::from)
        );
        let unix = b"/tmp/out.spv: /src/main.slang \\\n  /src/a\\#b.slang /src/cost$$.slang \\\r\n  /src/main.slang\n";
        assert_eq!(
            files(unix),
            ["/src/main.slang", "/src/a#b.slang", "/src/cost$.slang"].map(PathBuf::from)
        );
        // A rule per line, and a line without one.
        let rules = b"a.spv: one.slang\nb.spv: two.slang\nstray\n";
        assert_eq!(files(rules), ["one.slang", "two.slang"].map(PathBuf::from));
        assert!(files(b"").is_empty());
        // Names in UTF-8, like slangc writes them on Windows, and one that isn't UTF-8. On Unix,
        // that one is a name like any other.
        let japanese = files("out.spv: 日本.slang".as_bytes());
        assert_eq!(japanese, [PathBuf::from("日本.slang")]);
        let latin1 = b"out.spv: caf\xe9.slang\n";
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let file = Path::new(std::ffi::OsStr::from_bytes(b"caf\xe9.slang"));
            assert_eq!(files(latin1), [file.to_owned()]);
        }
        #[cfg(not(unix))]
        assert_eq!(depfile_files(latin1), None);
    }

    #[test]
    fn a_missing_slangc_is_its_own_error() {
        let flat = fixture("flat_color.slang");
        let error = compile(Path::new("no-such-slangc"), "flat", &flat).expect_err("no slangc");
        assert_eq!(error.code(), codes::RENDERER_NO_SLANGC);
    }

    #[test]
    fn unchanged_shaders_hit_the_cache_until_any_source_changes() {
        let dir = Scratch::new("cache");
        let deep = dir.0.join("deep.slang");
        let part = dir.0.join("part.slang");
        let main = dir.0.join("main.slang");
        fs::write(&deep, "static const float SCALE = 0.5;\n").expect("deep");
        fs::write(
            &part,
            "#include \"deep.slang\"\nfloat4 tint() { return float4(SCALE, 0.25, 0.75, 1.0); }\n",
        )
        .expect("part");
        let root_source = |factor: &str| {
            format!(
                "#include \"part.slang\"\n\
                 [shader(\"vertex\")]\n\
                 float4 vertex_main(uint index: SV_VulkanVertexID) : SV_Position {{\n\
                     float2 corner = float2((index << 1) & 2, index & 2);\n\
                     return float4(corner * 2.0 - 1.0, 0.0, 1.0);\n\
                 }}\n\
                 struct Targets {{ float4 color : SV_Target0; uint2 id : SV_Target1; }};\n\
                 [shader(\"fragment\")]\n\
                 Targets fragment_main() {{\n\
                     Targets out;\n\
                     out.color = tint() * {factor};\n\
                     out.id = uint2(0, 0);\n\
                     return out;\n\
                 }}\n"
            )
        };
        fs::write(&main, root_source("1.0")).expect("main");

        let hits = |path: &Path| {
            let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            cache
                .get(&(PathBuf::from(SLANGC), path.to_path_buf()))
                .map(|entry| entry.hits)
        };

        let (first_spirv, first_files) = compile_shader("main", &main).expect("first compile");
        assert_eq!(
            names(&first_files),
            [Some("main.slang"), Some("part.slang"), Some("deep.slang")]
        );
        assert_eq!(hits(&main), Some(0));

        // Repeat compiles of unchanged files hit the cache without running slangc again.
        let (cached_spirv, cached_files) = compile_shader("main", &main).expect("cached compile");
        assert_eq!((&cached_spirv, &cached_files), (&first_spirv, &first_files));
        assert_eq!(hits(&main), Some(1));
        let mut shaders = Shaders::default();
        (shaders.add::<[f32; 3], ()>("main", &main, Blend::Opaque)).expect("added from cache");
        assert_eq!(hits(&main), Some(2));

        // Editing a direct include invalidates the cache and recompiles.
        fs::write(
            &part,
            "#include \"deep.slang\"\nfloat4 tint() { return float4(SCALE, 0.75, 0.25, 1.0); }\n",
        )
        .expect("part edited");
        let (part_spirv, _) = compile_shader("main", &main).expect("include recompiled");
        assert_ne!(part_spirv, first_spirv);
        assert_eq!(hits(&main), Some(0));
        assert_eq!(compile_shader("main", &main).expect("cached").0, part_spirv);
        assert_eq!(hits(&main), Some(1));

        // Editing a transitive include invalidates the cache and recompiles.
        fs::write(&deep, "static const float SCALE = 0.125;\n").expect("deep edited");
        let (deep_spirv, _) = compile_shader("main", &main).expect("transitive include recompiled");
        assert_ne!(deep_spirv, part_spirv);
        assert_eq!(hits(&main), Some(0));
        assert_eq!(compile_shader("main", &main).expect("cached").0, deep_spirv);
        assert_eq!(hits(&main), Some(1));

        // Editing the root shader invalidates the cache and recompiles.
        fs::write(&main, root_source("0.5")).expect("main edited");
        let (root_spirv, _) = compile_shader("main", &main).expect("root recompiled");
        assert_ne!(root_spirv, deep_spirv);
        assert_eq!(hits(&main), Some(0));
        assert_eq!(compile_shader("main", &main).expect("cached").0, root_spirv);
        assert_eq!(hits(&main), Some(1));

        // Failed compiles are never cached.
        fs::write(&main, "broken").expect("main broken");
        let err = compile_shader("main", &main).expect_err("broken shader");
        assert_eq!(err.code(), codes::RENDERER_BAD_SHADER);
        let err = compile_shader("main", &main).expect_err("still broken");
        assert_eq!(err.code(), codes::RENDERER_BAD_SHADER);
    }
}
