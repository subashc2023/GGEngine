//! Models' meshes: the engine's vertex type and shaders for glTF materials, and the materials.
//!
//! Under the frame's lights, the shaders shade by glTF's metallic-roughness model or by
//! KHR_materials_pbrSpecularGlossiness's. Without lights, they draw unlit. The materials live in a
//! GPU table that each draw's parameters index.

use std::fmt;
use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::Error;
use gg_core::math::{Vec2, Vec3, Vec4, libm};
use gg_gpu::{Blend, Sampler, Wrap};

use crate::shader::Added;
use crate::{Mesh, MeshDraw, PackedVertex, ShaderData, Shaders, Texture, codes};

/// The model shaders, compiled by the build.
///
/// `shaders/model.slang` is for blending materials. The four files that include it are for opaque
/// ones, masked ones, glass, and glass that bends light or blurs it.
pub(crate) static BLENDED_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/model.spv"));
pub(crate) static OPAQUE_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_opaque.spv"));
pub(crate) static MASKED_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked.spv"));
pub(crate) static GLASS_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/model_glass.spv"));
pub(crate) static REFRACTING_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_refracting.spv"));
/// The blended, opaque and masked shaders again, for materials with layers over them
/// ([`Entry::is_layered`]).
///
/// The opaque and masked ones' modules that find normals or draw meshlets shaded follow. The rest of
/// their modules are the plain shaders'.
pub(crate) static BLENDED_LAYERED_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_layered.spv"));
pub(crate) static OPAQUE_LAYERED_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_opaque_layered.spv"));
pub(crate) static MASKED_LAYERED_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked_layered.spv"));
pub(crate) static OPAQUE_LAYERED_MESHLETS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_opaque_layered_meshlets.spv"
));
pub(crate) static MASKED_LAYERED_MESHLETS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_masked_layered_meshlets.spv"
));
pub(crate) static OPAQUE_LAYERED_NORMALS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_opaque_layered_normals.spv"
));
pub(crate) static MASKED_LAYERED_NORMALS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_masked_layered_normals.spv"
));
pub(crate) static OPAQUE_LAYERED_MESHLETS_NORMALS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_opaque_layered_meshlets_normals.spv"
));
pub(crate) static MASKED_LAYERED_MESHLETS_NORMALS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_masked_layered_meshlets_normals.spv"
));
/// The masked vertex shader again, with `shadow_main`, which draws its shadows cut out.
pub(crate) static MASKED_SHADOW_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked_shadow.spv"));
/// The glass vertex shader again, with `through_main`, multiplying what's behind by what passes,
/// and `front_main`, which draws the nearest glass's normals.
pub(crate) static GLASS_THROUGH_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_glass_through.spv"));
/// The vertex shader of glass that bends light again, with `back_main`, which draws its solids'
/// back faces' normals, `beyond_main`, which draws what its solids past those take of the light,
/// and `front_main`.
pub(crate) static REFRACTING_BACKS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_refracting_backs.spv"));
/// Each glass vertex shader again, with `passing_main`, which draws what the glass lets through of
/// the shadows' light into their maps of it.
pub(crate) static GLASS_PASSING_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_glass_passing.spv"));
pub(crate) static REFRACTING_PASSING_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_refracting_passing.spv"));

/// The opaque and masked shaders again, for devices without mesh shaders.
///
/// They draw a view's kept meshlets through vertex shaders (`meshlet_vertex_main`). The masked one
/// also draws its shadows.
pub(crate) static OPAQUE_MESHLETS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_opaque_meshlets.spv"));
pub(crate) static MASKED_MESHLETS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked_meshlets.spv"));
pub(crate) static MASKED_MESHLETS_SHADOW_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_masked_meshlets_shadow.spv"
));

/// The opaque and masked vertex shaders again, with `normal_main`, which draws normals for
/// reflections.
///
/// Each comes by indices and by meshlets.
pub(crate) static OPAQUE_NORMALS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_opaque_normals.spv"));
pub(crate) static MASKED_NORMALS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked_normals.spv"));
/// The opaque and masked vertex shaders again, with `lamp_main`, which cuts their shadows at a
/// light's own sphere.
pub(crate) static OPAQUE_LAMP_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_opaque_lamp.spv"));
pub(crate) static MASKED_LAMP_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked_lamp.spv"));
pub(crate) static OPAQUE_MESHLETS_NORMALS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_opaque_meshlets_normals.spv"
));
pub(crate) static MASKED_MESHLETS_NORMALS_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_masked_meshlets_normals.spv"
));

/// The same through only a mesh shader (`mesh_main`), for devices with mesh shaders.
///
/// Their pipelines take their fragment shaders from the modules above
/// ([`GraphicsDesc::mesh`](gg_gpu::GraphicsDesc::mesh)).
pub(crate) static OPAQUE_MESH_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_opaque_mesh.spv"));
pub(crate) static MASKED_MESH_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked_mesh.spv"));

/// The modules that draw the opaque and masked shaders' meshlets into the visibility buffer.
///
/// They draw through vertex shaders (`meshlet_visibility_main`, `visibility_main`), or through a
/// mesh shader (`mesh_visibility_main`) and its fragment shader (`visibility_primitive_main`).
/// Each is a module of its own; `build.rs` says why.
pub(crate) static OPAQUE_VISIBILITY_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_opaque_visibility.spv"));
pub(crate) static MASKED_VISIBILITY_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/model_masked_visibility.spv"));
pub(crate) static OPAQUE_VISIBILITY_MESH_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_opaque_visibility_mesh.spv"
));
pub(crate) static MASKED_VISIBILITY_MESH_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_masked_visibility_mesh.spv"
));
pub(crate) static OPAQUE_VISIBILITY_PRIMITIVE_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_opaque_visibility_primitive.spv"
));
pub(crate) static MASKED_VISIBILITY_PRIMITIVE_SPIRV: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/model_masked_visibility_primitive.spv"
));

/// The modules that draw a model shader's meshlets ([`Meshlets`](crate::shader::Meshlets)).
///
/// - Through vertex shaders, with cut-out shadows or empty.
/// - Through a mesh shader.
/// - Into the visibility buffer, each way.
/// - Normals, by indices and through vertex shaders.
pub(crate) struct MeshletSpirv {
    pub(crate) vertices: &'static [u8],
    pub(crate) vertices_shadow: &'static [u8],
    pub(crate) mesh: &'static [u8],
    pub(crate) visibility: &'static [u8],
    pub(crate) visibility_mesh: &'static [u8],
    pub(crate) visibility_primitive: &'static [u8],
    pub(crate) normals: &'static [u8],
    pub(crate) vertices_normals: &'static [u8],
    pub(crate) lamp: &'static [u8],
}

/// A model mesh's vertex.
///
/// It holds:
///
/// - its position in mesh space;
/// - its texture coordinates;
/// - a linear RGBA color that multiplies the material's;
/// - its unit normal;
/// - its unit tangent along the textures' X. The sign `w` makes the bitangent
///   `cross(normal, tangent) * w` run along their Y, like glTF's `TANGENT`.
///
/// A mesh without a normal map may leave tangents as anything.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, ShaderData)]
pub struct ModelVertex {
    pub position: Vec3,
    pub uv: Vec2,
    pub color: Vec4,
    pub normal: Vec3,
    pub tangent: Vec4,
}

/// How a material covers what's behind it: glTF's `alphaMode`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlphaMode {
    /// Wholly, at any alpha.
    Opaque,
    /// Wholly where alpha is at least `cutoff`, and not at all elsewhere.
    Mask { cutoff: f32 },
    /// By straight alpha, sorted with other blending draws by world z, but for glass
    /// ([`Material::transmission`]).
    Blend,
}

/// A texture a material samples, and how it samples it.
///
/// It samples the nearest texel of the nearest level when glTF's `magFilter` asks for NEAREST.
/// Otherwise it samples trilinearly, with up to 16 anisotropic samples. It wraps as `wrap` says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sampled {
    pub texture: Texture,
    pub nearest: bool,
    pub wrap: Wrap,
}

impl Sampled {
    /// The engine's white texture, leaving what it multiplies as is.
    pub const WHITE: Self = Self::of(Texture::WHITE);

    /// `texture`, filtered linearly, repeating.
    pub const fn of(texture: Texture) -> Self {
        Self {
            texture,
            nearest: false,
            wrap: Wrap::Repeat,
        }
    }

    fn sampler(self) -> u32 {
        match (self.nearest, self.wrap) {
            (true, Wrap::Clamp) => Sampler::NearestClamp.index(),
            (true, Wrap::Repeat) => Sampler::NearestRepeat.index(),
            (true, Wrap::Mirror) => Sampler::NearestMirror.index(),
            (false, wrap) => wrap.anisotropic(),
        }
    }
}

/// How a model's mesh looks, like glTF's metallic-roughness materials.
///
/// A lit material has a base color, reflection, normal map, occlusion and emission. An unlit one
/// (KHR_materials_unlit) has only its base color. Every material draws unlit in a frame without
/// lights. Each texture multiplies its factor and is sampled where the vertices say. `alpha` says
/// how the material covers what's behind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    /// Linear RGBA, straight alpha, multiplied by its texture's colors and the vertices'.
    ///
    /// For a [`Workflow::SpecularGlossiness`], it is the diffuse color.
    pub base_color: Vec4,
    pub base_color_texture: Sampled,
    /// How it reflects, multiplied by its metallic-roughness texture's texels.
    pub workflow: Workflow,
    /// A [`Map::MetallicRoughness`](crate::Map::MetallicRoughness), read as stored, for
    /// [`Workflow::MetallicRoughness`]. sRGB specular colors and glossiness for
    /// [`Workflow::SpecularGlossiness`].
    pub metallic_roughness_texture: Sampled,
    /// A [`Map::Normal`](crate::Map::Normal), X and Y scaled by `normal_scale`.
    ///
    /// Without one, the surface faces as its vertices' normals say.
    pub normal_texture: Option<Sampled>,
    pub normal_scale: f32,
    /// How far the normals under `normal_texture`'s texels spread, sampled as it is, where the
    /// metallic-roughness texture's levels don't hold it: `None` where they do.
    ///
    /// It widens the roughness, so that bumps too small to see blur highlights and don't sparkle.
    /// Models' textures come with theirs ([`normal_spread`](crate::normal_spread)).
    pub normal_spread: Option<Texture>,
    /// A [`Map::MetallicRoughness`](crate::Map::MetallicRoughness) whose red darkens ambient light
    /// by `occlusion_strength`.
    ///
    /// It doesn't darken the frame's lights. A strength of 0 darkens none, and 1 darkens all.
    pub occlusion_texture: Sampled,
    pub occlusion_strength: f32,
    /// Emitted light, linear RGB, multiplied by its emissive texture's colors.
    ///
    /// 1 gives off [`RenderData::emission_luminance`](crate::RenderData::emission_luminance), which
    /// by default shows white at the frame's given exposure, whatever else lights the surface.
    pub emissive: Vec3,
    pub emissive_texture: Sampled,
    pub alpha: AlphaMode,
    /// Whether both faces draw.
    ///
    /// Otherwise only fronts draw. A front is wound counterclockwise seen from in front, or
    /// clockwise under a mirroring transform.
    pub double_sided: bool,
    /// Whether it draws only its base color, at any lights the frame has.
    pub unlit: bool,
    /// The share of its dielectric that's glass, tinted by its color, as glTF's
    /// KHR_materials_transmission has it: 0 none, 1 all. Over 0, it blends whatever its alpha mode,
    /// batched and culled as opaque draws are; an unlit material passes none.
    ///
    /// Its glass is Cycles' Principled BSDF's, beside the dielectric's coat and base. Without a
    /// [`Material::volume`], it's a thin wall, as the Principled BSDF's Thin Wall: two faces, the
    /// light between them summed, which a smooth wall passes straight through and a rough one
    /// blurs.
    pub transmission: f32,
    /// What its glass holds, as KHR_materials_volume has it: `None` for a thin wall.
    ///
    /// Paths traced refract light into a solid's glass and out of it by [`Material::ior`], as
    /// Cycles' Principled BSDF's glass does, and darken it inside by the volume's attenuation. So
    /// does the raster, from the view as drawn before its glass that bends light
    /// (ARCHITECTURE.md's Glass).
    pub volume: Option<Volume>,
    /// The index of refraction of its dielectric, KHR_materials_ior's: 1.5 by default, glTF's.
    ///
    /// A [`Workflow::MetallicRoughness`]'s dielectric reflects by it, up to IOR 2.7, which higher
    /// ones reflect as. A solid's glass refracts by it, and a thin wall's faces reflect by it.
    pub ior: f32,
    /// How strongly a [`Workflow::MetallicRoughness`]'s dielectric reflects, as Blender's glTF
    /// importer reads KHR_materials_specular's factor: head-on, what its IOR does times this, and
    /// toward grazing as a dielectric of the IOR that reflects that head-on.
    ///
    /// 1 reflects as its IOR does, and 0 not at all: a dielectric of 0 is Lambertian diffuse alone.
    /// A specular-glossiness material ignores it.
    pub specular: f32,
    /// What colors its dielectric's reflection head-on, linear RGB, white toward grazing, as
    /// Blender's glTF importer reads KHR_materials_specular's color. White by default.
    ///
    /// Its channels can pass 1. The reflection's never do. A specular-glossiness material ignores
    /// it, and the raster's glass takes it as white. A color costs the raster more than white.
    pub specular_color: Vec3,
    /// A clear layer over all the rest, as KHR_materials_clearcoat has it: car paint's lacquer.
    /// `None` for none. The raster's glass doesn't show it.
    pub clearcoat: Option<Clearcoat>,
    /// The sheen of fibers standing off it, over all the rest, as KHR_materials_sheen has it:
    /// velvet's or cotton's. `None` for none. The raster's glass doesn't show it.
    pub sheen: Option<Sheen>,
    /// The light it lets through to its other side, scattered every way: a leaf's, a curtain's or a
    /// paper lampshade's. `None` for none. The raster's glass doesn't show it.
    pub translucency: Option<Translucency>,
}

impl Default for Material {
    /// glTF's default material: white, fully metallic and rough, opaque and single-sided.
    fn default() -> Self {
        Self {
            base_color: Vec4::ONE,
            base_color_texture: Sampled::WHITE,
            workflow: Workflow::default(),
            metallic_roughness_texture: Sampled::WHITE,
            normal_texture: None,
            normal_scale: 1.0,
            normal_spread: None,
            occlusion_texture: Sampled::WHITE,
            occlusion_strength: 1.0,
            emissive: Vec3::ZERO,
            emissive_texture: Sampled::WHITE,
            alpha: AlphaMode::Opaque,
            double_sided: false,
            unlit: false,
            transmission: 0.0,
            volume: None,
            ior: 1.5,
            specular: 1.0,
            specular_color: Vec3::ONE,
            clearcoat: None,
            sheen: None,
            translucency: None,
        }
    }
}

/// How a [`Material`] lets diffuse light through, as glTF's KHR_materials_diffuse_transmission has
/// it: a share of what it would diffuse leaves its other side instead, in a color of its own.
///
/// - It's a thin sheet's: light meets it at one point and leaves from there. A closed mesh's light
///   crosses its near face and its far one.
/// - What its coat and the layers over it reflect of light from behind doesn't come through, as
///   nothing of what they reflect from in front is diffused.
/// - A sheet whose back shows needs [`Material::double_sided`]. Its shadow is as dark as others'.
/// - An unlit material lets none through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Translucency {
    /// The share of its diffuse light it lets through, 0 to 1, multiplied by `texture`'s alpha. The
    /// base color diffuses the rest. A leaf's is about half.
    pub factor: f32,
    pub texture: Sampled,
    /// The color of the light let through, linear RGB, 0 to 1, multiplied by `color_texture`'s
    /// colors. The base color doesn't tint it.
    pub color: Vec3,
    pub color_texture: Sampled,
}

impl Default for Translucency {
    /// Half of its diffuse light, white.
    fn default() -> Self {
        Self {
            factor: 0.5,
            texture: Sampled::WHITE,
            color: Vec3::ONE,
            color_texture: Sampled::WHITE,
        }
    }
}

/// Cloth's sheen over a [`Material`], as glTF's KHR_materials_sheen has it: the light its fibers
/// scatter, most toward grazing.
///
/// Paths traced layer it as Cycles' Principled BSDF has its Sheen, over a clearcoat too, but what's
/// below reflects alike either way (ARCHITECTURE.md's Reference path tracer). An unlit material
/// shows none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sheen {
    /// Linear RGB, 0 to 1, multiplied by `color_texture`'s colors. Black is none.
    pub color: Vec3,
    pub color_texture: Sampled,
    /// 0 to 1, multiplied by `roughness_texture`'s alpha: how far the fibers stray from standing
    /// straight. Smooth ones show at grazing alone, and at 0 not at all.
    pub roughness: f32,
    pub roughness_texture: Sampled,
}

impl Default for Sheen {
    /// A white sheen of roughness 0.5.
    fn default() -> Self {
        Self {
            color: Vec3::ONE,
            color_texture: Sampled::WHITE,
            roughness: 0.5,
            roughness_texture: Sampled::WHITE,
        }
    }
}

/// A clear coat over a [`Material`], metal or dielectric, as glTF's KHR_materials_clearcoat has it:
/// a dielectric of IOR 1.5, which reflects white and lets the rest through to what's below.
///
/// The raster and paths traced layer it as Cycles' Principled BSDF has its Coat, but reflecting alike
/// either way where the material shares its normal (ARCHITECTURE.md's Reference path tracer). An unlit material
/// shows none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clearcoat {
    /// The share of the surface it covers, 0 to 1, multiplied by `texture`'s red.
    pub factor: f32,
    /// A [`Map::MetallicRoughness`](crate::Map::MetallicRoughness).
    pub texture: Sampled,
    /// Multiplied by `roughness_texture`'s green, and kept to 0.045 at least, as the material's is.
    pub roughness: f32,
    /// A [`Map::MetallicRoughness`](crate::Map::MetallicRoughness).
    pub roughness_texture: Sampled,
    /// A [`Map::Normal`](crate::Map::Normal), X and Y scaled by `normal_scale`.
    ///
    /// Without one, the coat faces as the vertices' normals say, whatever the material's own map.
    pub normal_texture: Option<Sampled>,
    pub normal_scale: f32,
}

impl Default for Clearcoat {
    /// A smooth coat over the whole of its material.
    fn default() -> Self {
        Self {
            factor: 1.0,
            texture: Sampled::WHITE,
            roughness: 0.0,
            roughness_texture: Sampled::WHITE,
            normal_texture: None,
            normal_scale: 1.0,
        }
    }
}

/// What a solid's glass holds, as glTF's KHR_materials_volume has it: how it darkens the light
/// passing through it.
///
/// A glTF material's volume of thickness 0 is a thin wall, `None` in [`Material::volume`]. Paths
/// traced take a solid's thickness from its mesh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Volume {
    /// The color white light takes on through `attenuation_distance` of it, linear RGB, by
    /// Beer and Lambert's law: each channel falls by that share each distance.
    pub attenuation_color: Vec3,
    /// In world units: infinite where it darkens nothing.
    pub attenuation_distance: f32,
}

impl Volume {
    /// What it absorbs per world unit, each channel's: ln(1 / color) / distance, 0 where it
    /// darkens nothing.
    ///
    /// A channel of color 0 absorbs as one of the least normal float's, 1.2e-38.
    pub fn absorption(&self) -> Vec3 {
        let color = self
            .attenuation_color
            .clamp(Vec3::splat(f32::MIN_POSITIVE), Vec3::ONE);
        let absorbed = -color.map(libm::logf) / self.attenuation_distance;
        if absorbed.is_finite() {
            absorbed
        } else {
            Vec3::ZERO
        }
    }
}

/// How a material's surface reflects light (its PBR workflow), with the factors its
/// metallic-roughness texture's texels multiply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Workflow {
    /// glTF's metallic-roughness.
    ///
    /// `metallic` runs from 0 (dielectric) to 1 (metal) and is multiplied by the metallic-roughness
    /// texture's blue. `roughness` runs from 0 (mirror) to 1 and is multiplied by its green.
    MetallicRoughness { metallic: f32, roughness: f32 },
    /// KHR_materials_pbrSpecularGlossiness.
    ///
    /// `specular` is the linear RGB reflected head-on, multiplied by the metallic-roughness
    /// texture's colors. `glossiness` runs from 0 (rough) to 1 (mirror) and is multiplied by its
    /// alpha. The material diffuses its base color times 1 less specular's strongest channel. It is
    /// shaded by the same BRDF, with roughness 1 less glossiness.
    SpecularGlossiness { specular: Vec3, glossiness: f32 },
}

impl Default for Workflow {
    /// glTF's default: fully metallic and rough.
    fn default() -> Self {
        Self::MetallicRoughness {
            metallic: 1.0,
            roughness: 1.0,
        }
    }
}

/// A handle [`Materials::add`] handed out: its place in the GPU's materials table.
///
/// A model draw's parameters carry it.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, ShaderData)]
pub struct MaterialId {
    index: u32,
}

impl MaterialId {
    /// The order [`Materials::add`] handed it out in, from 0.
    pub fn index(self) -> u32 {
        self.index
    }
}

/// A material registry change carried to the renderer by [`Uploads`](crate::Uploads).
#[derive(Clone, Copy, Debug, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "nearly all are sets, so a box each would save nothing"
)]
pub(crate) enum Change {
    Set(u32, Entry),
    Removed(u32),
}

/// The materials models' draws index, in a GPU table.
///
/// Each entry is written when added or replaced, not copied per draw per frame. Handles come at
/// once and are never reused; removed materials free their GPU table rows once in-flight frames
/// finish. [`Uploads::take`](crate::Uploads::take) takes the writes, and the frame makes them
/// before it draws. A renderer draws only one `Materials`' materials.
#[derive(Default)]
pub struct Materials {
    /// Changes since last taken, in order.
    pub(crate) changes: Vec<Change>,
    /// How each material draws. Its draws take their shader and faces from this.
    drawn: Vec<Drawn>,
}

/// What a material's draws take their shader and faces from.
#[derive(Clone, Copy)]
struct Drawn {
    alpha: AlphaMode,
    /// Lit, with transmission: it takes a glass shader whatever its alpha mode.
    glass: bool,
    /// Glass that bends light or blurs it, a solid's or a rough wall's: it takes the shader of
    /// glass that bends light ([`Shaders::refracting_glass`]).
    bends: bool,
    /// It has layers over it ([`Entry::is_layered`]): it takes a shader that draws them
    /// ([`Shaders::layered_model`]), unless it's glass.
    layered: bool,
    double_sided: bool,
    removed: bool,
}

impl Drawn {
    fn of(material: &Material) -> Self {
        let glass = material.transmission > 0.0 && !material.unlit;
        let rough = match material.workflow {
            Workflow::MetallicRoughness { roughness, .. } => roughness > 0.0,
            Workflow::SpecularGlossiness { glossiness, .. } => {
                glossiness < 1.0 || material.metallic_roughness_texture.texture != Texture::WHITE
            }
        };
        Self {
            alpha: material.alpha,
            glass,
            bends: glass && (material.volume.is_some() || rough),
            layered: Entry::new(material).is_layered(),
            double_sided: material.double_sided,
            removed: false,
        }
    }
}

impl Materials {
    /// Adds `material`.
    ///
    /// Draws from [`MeshDraw::with_material`] take it from the frame that writes it.
    pub fn add(&mut self, material: &Material) -> MaterialId {
        let index = u32::try_from(self.drawn.len()).expect("fewer than 2^32 materials");
        self.drawn.push(Drawn::of(material));
        self.changes.push(Change::Set(index, Entry::new(material)));
        MaterialId { index }
    }

    /// Puts `material` in place of `id`'s, replacing any writes still waiting.
    ///
    /// Draws take it from the frame that writes it. Existing draws keep their shader and faces, so
    /// a change of alpha mode or sidedness, into or out of glass, or to a first clearcoat, sheen,
    /// translucency or specular color or from the last, needs them made again. Does nothing if `id`
    /// was removed.
    ///
    /// # Panics
    ///
    /// - If `id` isn't one of these materials (another `Materials`' handles can be past them).
    pub fn replace(&mut self, id: MaterialId, material: &Material) {
        let Some(drawn) = self.drawn.get_mut(id.index as usize) else {
            panic!("material {} is one of another `Materials`", id.index);
        };
        if drawn.removed {
            return;
        }
        *drawn = Drawn::of(material);
        let entry = Entry::new(material);
        match self.changes.iter_mut().find_map(|change| match change {
            Change::Set(index, waiting) if *index == id.index => Some(waiting),
            _ => None,
        }) {
            Some(waiting) => *waiting = entry,
            None => self.changes.push(Change::Set(id.index, entry)),
        }
    }

    /// Removes `id`, freeing its GPU table row once in-flight frames finish.
    ///
    /// Stale draws still naming `id` fall back to the default material. Calling it again on an
    /// already removed handle does nothing. Its handle index is never reused, so [`count`](Self::count)
    /// stays monotonic.
    ///
    /// # Panics
    ///
    /// - If `id` isn't one of these materials (another `Materials`' handles can be past them).
    pub fn remove(&mut self, id: MaterialId) {
        let Some(drawn) = self.drawn.get_mut(id.index as usize) else {
            panic!("material {} is one of another `Materials`", id.index);
        };
        if drawn.removed {
            return;
        }
        drawn.removed = true;
        self.changes
            .retain(|change| !matches!(change, Change::Set(index, _) if *index == id.index));
        self.changes.push(Change::Removed(id.index));
    }

    /// How many it has handed out: the next index.
    pub fn count(&self) -> u32 {
        self.drawn.len() as u32
    }
}

/// A material as the table holds it: `Material` in `shaders/mesh.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
pub(crate) struct Entry {
    base_color: Vec4,
    emissive: Vec3,
    /// A [`Workflow::MetallicRoughness`]'s; 0 for the other.
    metallic: f32,
    roughness: f32,
    normal_scale: f32,
    occlusion_strength: f32,
    /// The alpha below which the masked shader discards; the others read none.
    cutoff: f32,
    /// [`UNLIT`], [`NORMAL_MAPPED`], [`SPECULAR_GLOSSINESS`], [`BLENDED`], [`SOLID`] and
    /// [`CLEARCOAT_NORMAL_MAPPED`].
    flags: u32,
    /// Each texture's index and sampler: base color, metallic-roughness, normal map, occlusion and
    /// emissive.
    textures: [[u32; 2]; 5],
    /// A [`Workflow::SpecularGlossiness`]'s; [`Material::specular_color`] for the other.
    specular: Vec3,
    glossiness: f32,
    /// 0 for an unlit material.
    transmission: f32,
    /// [`Material::specular`]; 1 for a specular-glossiness material.
    specular_factor: f32,
    /// [`Material::ior`].
    ior: f32,
    /// A [`SOLID`]'s [`Volume::absorption`]; 0 for the others.
    absorption: Vec3,
    /// [`Clearcoat::factor`]; 0 for none, and for an unlit material.
    clearcoat: f32,
    clearcoat_roughness: f32,
    clearcoat_normal_scale: f32,
    /// Its factor's, roughness's and normal map's textures, each by [`packed`].
    clearcoat_textures: [u32; 3],
    /// [`Sheen::color`]; 0 for none, and for an unlit material.
    sheen: Vec3,
    sheen_roughness: f32,
    /// Its color's and roughness's textures, each by [`packed`].
    sheen_textures: [u32; 2],
    /// [`Material::normal_spread`]'s texture with the normal map's sampler, by [`packed`]; 0 for
    /// none.
    normal_spread: u32,
    /// [`Translucency::factor`]; 0 for none, and for an unlit material.
    translucency: f32,
    translucent_color: Vec3,
    /// Its factor's and color's textures, each by [`packed`].
    translucent_textures: [u32; 2],
}

const _: () = {
    assert!(size_of::<Entry>() == 208);
    assert!(offset_of!(Entry, base_color) == 0);
    assert!(offset_of!(Entry, emissive) == 16);
    assert!(offset_of!(Entry, metallic) == 28);
    assert!(offset_of!(Entry, flags) == 48);
    assert!(offset_of!(Entry, textures) == 52);
    assert!(offset_of!(Entry, specular) == 92);
    assert!(offset_of!(Entry, absorption) == 120);
    assert!(offset_of!(Entry, clearcoat) == 132);
    assert!(offset_of!(Entry, clearcoat_textures) == 144);
    assert!(offset_of!(Entry, sheen) == 156);
    assert!(offset_of!(Entry, sheen_textures) == 172);
    assert!(offset_of!(Entry, normal_spread) == 180);
    assert!(offset_of!(Entry, translucency) == 184);
    assert!(offset_of!(Entry, translucent_color) == 188);
    assert!(offset_of!(Entry, translucent_textures) == 200);
};

/// `sampled`'s texture and sampler in a word: the texture's index in 28 bits, its sampler's in the
/// top 4.
fn packed(sampled: Sampled) -> u32 {
    const { assert!(Sampler::ALL.len() <= 16) };
    assert!(sampled.texture.index < 1 << 28, "fewer than 2^28 textures");
    sampled.texture.index | sampled.sampler() << 28
}

/// Drawn unlit.
const UNLIT: u32 = 1;
/// Has a normal map.
const NORMAL_MAPPED: u32 = 2;
/// Its surface is a [`Workflow::SpecularGlossiness`].
const SPECULAR_GLOSSINESS: u32 = 4;
/// It covers what's behind it by its alpha ([`AlphaMode::Blend`]), as paths traced read it. The
/// raster blends by its shader instead.
const BLENDED: u32 = 8;
/// Its glass is a solid's, a metallic-roughness material's with a [`Volume`]: paths traced refract
/// into it and out of it, where a thin wall passes light straight through.
const SOLID: u32 = 16;
/// Its clearcoat has a normal map.
const CLEARCOAT_NORMAL_MAPPED: u32 = 32;

impl Entry {
    /// Its base color's texture, by its handle.
    pub(crate) fn color_texture(&self) -> u32 {
        self.textures[0][0]
    }

    /// Whether it samples the texture of handle `texture`.
    pub(crate) fn samples(&self, texture: u32) -> bool {
        let mut packed = self.clearcoat_textures.iter().chain(&self.sheen_textures);
        self.textures.iter().any(|&[index, _]| index == texture)
            || packed.any(|word| word & 0x0FFF_FFFF == texture)
    }

    /// Whether paths traced pass light through it, so rays test what they find of it: it blends,
    /// or it's a thin wall's glass. Shadow rays pass no solid's glass, as Cycles' don't pass what
    /// refracts.
    pub(crate) fn lets_light_through(&self) -> bool {
        (self.transmission > 0.0 && self.flags & SOLID == 0) || self.flags & BLENDED != 0
    }

    /// Whether it's a solid's glass ([`SOLID`]), whose back faces paths traced find whatever its
    /// sides: they leave it through them.
    pub(crate) fn is_solid(&self) -> bool {
        self.transmission > 0.0 && self.flags & SOLID != 0
    }

    /// Whether paths traced find light it gives off: it's unlit, or it emits.
    pub(crate) fn glows(&self) -> bool {
        self.flags & UNLIT != 0 || self.emissive.max_element() > 0.0
    }

    /// Whether it has a clearcoat.
    pub(crate) fn is_coated(&self) -> bool {
        self.clearcoat > 0.0
    }

    /// Whether the raster draws it by a shader for layers over a material (shaders/layers.slang):
    /// it has a clearcoat or a sheen, lets diffuse light through, or its dielectric reflects a color.
    pub(crate) fn is_layered(&self) -> bool {
        let dielectric = self.flags & (SPECULAR_GLOSSINESS | UNLIT) == 0;
        let colored = dielectric && self.specular_factor > 0.0 && self.specular != Vec3::ONE;
        self.is_coated() || self.is_cloth() || self.is_translucent() || colored
    }

    /// Whether it has a sheen.
    pub(crate) fn is_cloth(&self) -> bool {
        self.sheen.max_element() > 0.0
    }

    /// Whether it lets diffuse light through.
    pub(crate) fn is_translucent(&self) -> bool {
        self.translucency > 0.0
    }

    /// Whether it's lit glass whose roughness may be above 0, needing the behind-glass mip
    /// pyramid (`shaders/behind.slang`).
    pub(crate) fn is_rough_glass(&self) -> bool {
        if self.transmission <= 0.0 || self.flags & UNLIT != 0 {
            return false;
        }
        if self.flags & SPECULAR_GLOSSINESS != 0 {
            self.glossiness < 1.0 || self.textures[1][0] != Texture::WHITE.index
        } else {
            self.roughness > 0.0
        }
    }

    /// Whether its draws take model shader `added`, as [`MeshDraw::with_material`] picks one.
    pub(crate) fn takes(&self, added: &Added) -> bool {
        if self.transmission > 0.0 {
            let bends = self.flags & SOLID != 0 || self.is_rough_glass();
            return added.passing.is_some() && added.backs.is_some() == bends;
        }
        let blends = self.flags & BLENDED != 0;
        added.passing.is_none()
            && added.layered == self.is_layered()
            && (added.blend != Blend::Opaque) == blends
            && added.shadow.is_some() == (self.cutoff > 0.0)
    }

    pub(crate) fn new(material: &Material) -> Self {
        let cutoff = match material.alpha {
            AlphaMode::Mask { cutoff } => cutoff,
            AlphaMode::Opaque | AlphaMode::Blend => 0.0,
        };
        let (metallic, roughness, specular, glossiness) = match material.workflow {
            Workflow::MetallicRoughness {
                metallic,
                roughness,
            } => (metallic, roughness, material.specular_color, 0.0),
            Workflow::SpecularGlossiness {
                specular,
                glossiness,
            } => (0.0, 0.0, specular, glossiness),
        };
        let specular_glossiness = matches!(material.workflow, Workflow::SpecularGlossiness { .. });
        let transmission = if material.unlit {
            0.0
        } else {
            material.transmission
        };
        let volume = material
            .volume
            .filter(|_| transmission > 0.0 && !specular_glossiness);
        let bare = Clearcoat {
            factor: 0.0,
            ..Clearcoat::default()
        };
        let clearcoat = (material.clearcoat.filter(|_| !material.unlit)).unwrap_or(bare);
        let sheen = (material.sheen.filter(|_| !material.unlit)).unwrap_or(Sheen {
            color: Vec3::ZERO,
            ..Sheen::default()
        });
        let translucency =
            (material.translucency.filter(|_| !material.unlit)).unwrap_or(Translucency {
                factor: 0.0,
                ..Translucency::default()
            });
        let flags = (u32::from(material.unlit) * UNLIT)
            | (u32::from(material.normal_texture.is_some()) * NORMAL_MAPPED)
            | (u32::from(specular_glossiness) * SPECULAR_GLOSSINESS)
            | (u32::from(matches!(material.alpha, AlphaMode::Blend)) * BLENDED)
            | (u32::from(volume.is_some()) * SOLID)
            | (u32::from(clearcoat.normal_texture.is_some()) * CLEARCOAT_NORMAL_MAPPED);
        let sampled = |sampled: Sampled| [sampled.texture.index, sampled.sampler()];
        Self {
            base_color: material.base_color,
            emissive: material.emissive,
            metallic,
            roughness,
            specular,
            glossiness,
            normal_scale: material.normal_scale,
            occlusion_strength: material.occlusion_strength,
            cutoff,
            flags,
            textures: [
                sampled(material.base_color_texture),
                sampled(material.metallic_roughness_texture),
                sampled(material.normal_texture.unwrap_or(Sampled::WHITE)),
                sampled(material.occlusion_texture),
                sampled(material.emissive_texture),
            ],
            transmission,
            specular_factor: if specular_glossiness {
                1.0
            } else {
                material.specular
            },
            ior: material.ior,
            absorption: volume.map_or(Vec3::ZERO, |volume| volume.absorption()),
            clearcoat: clearcoat.factor,
            clearcoat_roughness: clearcoat.roughness,
            clearcoat_normal_scale: clearcoat.normal_scale,
            clearcoat_textures: [
                packed(clearcoat.texture),
                packed(clearcoat.roughness_texture),
                packed(clearcoat.normal_texture.unwrap_or(Sampled::WHITE)),
            ],
            sheen: sheen.color,
            sheen_roughness: sheen.roughness,
            sheen_textures: [packed(sheen.color_texture), packed(sheen.roughness_texture)],
            normal_spread: (material.normal_texture.zip(material.normal_spread))
                .map_or(0, |(normals, texture)| {
                    packed(Sampled { texture, ..normals })
                }),
            translucency: translucency.factor,
            translucent_color: translucency.color,
            translucent_textures: [
                packed(translucency.texture),
                packed(translucency.color_texture),
            ],
        }
    }
}

/// The model shaders' parameters: `Params` in model.slang.
///
/// It is public only for its name and size. A snapshot's assets give them as what a model's draws
/// hold.
#[doc(hidden)]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, ShaderData)]
pub struct Params {
    material: MaterialId,
    /// Linear RGBA multiplying the base color, alpha included.
    ///
    /// It is scalars, not a `Vec4`, so the struct stays 4-byte aligned and 32 bytes. That matches
    /// how Slang lays out `float tint[4]` and `float emissive[3]` after a `uint`.
    tint: [f32; 4],
    /// Linear RGB added to the material's emission, in its unit.
    emissive: [f32; 3],
}

const _: () = {
    assert!(size_of::<Params>() == 32);
    assert!(offset_of!(Params, material) == 0);
    assert!(offset_of!(Params, tint) == 4);
    assert!(offset_of!(Params, emissive) == 20);
};

/// Where a model draw's tint and emissive start in its parameters' bytes.
const TINT: usize = offset_of!(Params, tint);
const EMISSIVE: usize = offset_of!(Params, emissive);

/// What of a model draw's parameters `words` says how it glows: its material and its emissive.
pub(crate) fn glow(words: &[u32]) -> (u32, &[u32]) {
    (words[0], &words[EMISSIVE / 4..][..3])
}

impl MeshDraw {
    /// A draw of `mesh` with `material`, one of `materials`, with its faces, untinted and not
    /// emissive.
    ///
    /// It draws through the engine's model shader for the material's alpha mode, or for glass, or
    /// for glass that bends light or blurs it: a solid's or a rough wall's. A material with a
    /// clearcoat, a sheen, translucency or a dielectric's specular color takes its alpha mode's
    /// shader that draws them.
    /// `shaders` adds that shader when first asked.
    ///
    /// # Panics
    ///
    /// - If `material` isn't one of `materials`.
    pub fn with_material(
        mesh: Mesh<PackedVertex>,
        material: MaterialId,
        materials: &Materials,
        shaders: &mut Shaders,
    ) -> Self {
        let Some(&drawn) = materials.drawn.get(material.index as usize) else {
            panic!("material {} is one of another `Materials`", material.index);
        };
        let shader = if drawn.bends {
            shaders.refracting_glass()
        } else if drawn.glass {
            shaders.glass()
        } else if drawn.layered {
            shaders.layered_model(drawn.alpha)
        } else {
            shaders.model(drawn.alpha)
        };
        let params = Params {
            material,
            tint: [1.0; 4],
            emissive: [0.0; 3],
        };
        let mut draw = Self::new(mesh, shader, params);
        draw.culls = !drawn.double_sided;
        draw
    }

    /// The same draw with its tint multiplied by `tint`, linear RGBA.
    ///
    /// Only a draw through one of `shaders`' model shaders changes; any other draw stays as it is.
    /// The tint multiplies the base color, alpha included.
    ///
    /// Only its shader's index says what its parameters hold. The parameters are bytes, and a
    /// game's shader may take as many.
    pub fn tinted(&self, tint: Vec4, shaders: &Shaders) -> Self {
        let mut draw = *self;
        if draw.is_model(shaders) {
            let own = model_draw(self.params()).tint;
            draw.write(TINT, &(own * tint).to_array());
        }
        draw
    }

    /// The same draw with `emissive`, linear RGB, added to its emissive.
    ///
    /// Only a draw through one of `shaders`' model shaders changes, as in
    /// [`tinted`](Self::tinted). The emissive adds to its material's emission, in its unit
    /// ([`Material::emissive`]): by default an emissive of 1 shows white, and more blooms.
    pub fn emitting(&self, emissive: Vec3, shaders: &Shaders) -> Self {
        let mut draw = *self;
        if draw.is_model(shaders) {
            let own = model_draw(self.params()).emissive;
            draw.write(EMISSIVE, &(own + emissive).to_array());
        }
        draw
    }

    /// Checks that a world's draw names only what a world may: a game's or a model shader of
    /// `shaders`, with the parameters it takes, and for a model draw, one of the `materials` a
    /// run's [`Materials`] handed out ([`Materials::count`]).
    ///
    /// A world's text, from a peer, a server or a snapshot, can name any shader and parameters.
    /// The engine's other shaders, such as the sprite shader, read texture and sampler indices from
    /// their parameters, and the model shaders read a material, all unchecked on the GPU. So a
    /// world's draw must pass this before it's drawn. Only the engine draws through its other
    /// shaders, never from a world.
    ///
    /// - A draw through a removed shader passes, because it draws nothing.
    /// - What a game's shader's parameters name goes unchecked. The engine bounds the shader's
    ///   indices into the bindless set, and the shader bounds the rest ([`Shaders::add`]).
    /// - The renderer checks the rest: a run whose mesh it wasn't given, or whose sizes don't fit,
    ///   draws nothing.
    /// - Only more shaders handed out ([`Shaders::count`]), more `materials` and removals change the
    ///   answer. A removal changes nothing drawn, so a draw kept as checked is checked again only
    ///   as either count grows.
    ///
    /// # Errors
    ///
    /// A [`BadDraw`], whose error is `renderer.bad_draw`, if:
    ///
    /// - its shader isn't one `shaders` handed out, or is one of the engine's other than the model
    ///   shaders;
    /// - its parameters aren't the size its shader takes;
    /// - it's a model draw naming a material past `materials`.
    pub fn check(&self, shaders: &Shaders, materials: u32) -> Result<(), BadDraw> {
        let shader = self.shader;
        let bad = |problem| BadDraw { shader, problem };
        let model = shaders.is_model(shader);
        let takes = match shaders.game_params(shader) {
            _ if model => size_of::<Params>(),
            Some(takes) => takes,
            None if shaders.is_removed(shader) => return Ok(()),
            None if shader >= shaders.count() => return Err(bad(Problem::Unknown)),
            None => return Err(bad(Problem::Engine)),
        };
        let len = usize::from(self.len);
        if len != takes {
            return Err(bad(Problem::Params { takes, len }));
        }
        let material = model.then(|| model_draw(self.params()).material);
        if let Some(material) = material.filter(|&material| material >= materials) {
            return Err(bad(Problem::Material {
                material,
                materials,
            }));
        }
        Ok(())
    }

    /// Whether it draws through one of `shaders`' model shaders, with their parameters.
    fn is_model(&self, shaders: &Shaders) -> bool {
        shaders.is_model(self.shader) && usize::from(self.len) == size_of::<Params>()
    }

    /// Writes `values` into its parameters from byte `at`.
    fn write<const N: usize>(&mut self, at: usize, values: &[f32; N]) {
        let bytes = bytemuck::bytes_of(values);
        self.params[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

/// Why a world's draw fails [`MeshDraw::check`].
///
/// Making one allocates nothing, because frames check draws again. Its text is written only as
/// it's shown, or made into its error ([`error`](Self::error)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadDraw {
    shader: u32,
    problem: Problem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    Unknown,
    Engine,
    Params { takes: usize, len: usize },
    Material { material: u32, materials: u32 },
}

impl fmt::Display for BadDraw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "its shader, {}, ", self.shader)?;
        match self.problem {
            Problem::Unknown => f.write_str("isn't one the run has handed out"),
            Problem::Engine => {
                f.write_str("is one of the engine's own, which no world's draw names")
            }
            Problem::Params { takes, len } => {
                write!(f, "takes {takes} bytes of parameters, not the draw's {len}")
            }
            Problem::Material {
                material,
                materials,
            } => write!(f, "reads material {material}, past the run's {materials}"),
        }
    }
}

impl BadDraw {
    /// The `renderer.bad_draw` error that says why.
    pub fn error(&self) -> Error {
        Error::new(codes::RENDERER_BAD_DRAW, self.to_string())
    }
}

/// What a model draw's parameters hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ModelDraw {
    pub(crate) material: u32,
    pub(crate) tint: Vec4,
    pub(crate) emissive: Vec3,
}

/// A model draw's material index, tint and emissive, from its parameters' bytes.
pub(crate) fn model_draw(params: &[u8]) -> ModelDraw {
    let tint: [f32; 4] = bytemuck::pod_read_unaligned(&params[TINT..TINT + 16]);
    let emissive: [f32; 3] = bytemuck::pod_read_unaligned(&params[EMISSIVE..EMISSIVE + 12]);
    ModelDraw {
        material: bytemuck::pod_read_unaligned(&params[..4]),
        tint: Vec4::from_array(tint),
        emissive: Vec3::from_array(emissive),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Meshes;

    fn corner() -> ModelVertex {
        ModelVertex {
            position: Vec3::ZERO,
            uv: Vec2::ZERO,
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::X,
        }
    }

    #[test]
    fn a_material_draws_with_the_model_shader_for_its_alpha_or_glass_added_once() {
        let mut meshes = Meshes::default();
        let mut shaders = Shaders::default();
        let mut materials = Materials::default();
        let packed = crate::ModelMesh::pack("a", &[corner(); 3], vec![0, 1, 2], Vec::new());
        let packed = packed.unwrap();
        let mesh = meshes.add_model("a", &packed).unwrap();
        let mut draw = |material: Material| {
            let id = materials.add(&material);
            MeshDraw::with_material(mesh, id, &materials, &mut shaders)
        };
        let of = |alpha, double_sided| Material {
            alpha,
            double_sided,
            ..Material::default()
        };
        let opaque = draw(of(AlphaMode::Opaque, false));
        let masked = draw(of(AlphaMode::Mask { cutoff: 0.25 }, true));
        let blended = draw(of(AlphaMode::Blend, false));
        let opaque_again = draw(of(AlphaMode::Opaque, true));
        // Glass, whatever its alpha mode; but an unlit material passes no light.
        let glass = |alpha| Material {
            transmission: 0.5,
            ..of(alpha, false)
        };
        let opaque_glass = draw(glass(AlphaMode::Opaque));
        let masked_glass = draw(glass(AlphaMode::Mask { cutoff: 0.25 }));
        let unlit_glass = draw(Material {
            unlit: true,
            ..glass(AlphaMode::Opaque)
        });
        // After the engine's sprite shader, each when first asked for.
        let shader = |draw: &MeshDraw| draw.shader;
        let draws = [&opaque, &masked, &blended, &opaque_again];
        assert_eq!(draws.map(shader), [1, 2, 3, 1]);
        let draws = [&opaque_glass, &masked_glass, &unlit_glass];
        assert_eq!(draws.map(shader), [4, 4, 1]);
        assert_eq!(
            shaders.changes.len(),
            5,
            "the sprite shader and four model ones"
        );
        // Masked materials write depth where they draw, like opaque ones. Glass blends, but is
        // batched, unlike what else blends.
        assert!(opaque.batch().is_some() && masked.batch().is_some());
        assert_eq!(blended.batch(), None);
        assert!(opaque_glass.batch().is_some() && masked_glass.batch().is_some());
        assert_eq!((opaque.culls, masked.culls), (true, false));
        // Each draw's parameters are its material's table index, then its tint, white, then its
        // emissive, none.
        let plain = |material| ModelDraw {
            material,
            tint: Vec4::ONE,
            emissive: Vec3::ZERO,
        };
        assert_eq!(model_draw(masked.params()), plain(1));
        assert_eq!(model_draw(opaque_again.params()), plain(3));
        assert_eq!(masked.params().len(), 32);
    }

    /// A model draw takes a tint and an emissive after its material; a game's draw with as many bytes
    /// of parameters keeps its own.
    #[test]
    fn only_model_draws_take_a_tint_and_a_glow() {
        let mut meshes = Meshes::default();
        let mut shaders = Shaders::default();
        let mut materials = Materials::default();
        let packed = crate::ModelMesh::pack("a", &[corner(); 3], vec![0, 1, 2], Vec::new());
        let mesh = meshes.add_model("a", &packed.unwrap()).unwrap();
        let material = materials.add(&Material::default());
        let draw = MeshDraw::with_material(mesh, material, &materials, &mut shaders);
        let red = Vec4::new(1.0, 0.0, 0.0, 0.5);
        let tinted = draw.tinted(red, &shaders);
        let read = model_draw(tinted.params());
        assert_eq!(
            (read.material, read.tint, read.emissive),
            (0, red, Vec3::ZERO)
        );
        assert_eq!(tinted.with_mesh(mesh), tinted);
        let twice = tinted.tinted(Vec4::splat(0.5), &shaders);
        assert_eq!(model_draw(twice.params()).tint, red * 0.5, "tints multiply");
        let orange = Vec3::new(2.0, 1.0, 0.0);
        let emitting = twice.emitting(orange, &shaders).emitting(orange, &shaders);
        let read = model_draw(emitting.params());
        assert_eq!(
            (read.tint, read.emissive),
            (red * 0.5, orange * 2.0),
            "emissives add"
        );
        // Another shader of the same vertex type, taking 32 bytes too.
        let other = crate::shader::Shader::<PackedVertex, [f32; 8]>::new(shaders.count(), true);
        let own = MeshDraw::new(mesh, other, [2.0; 8]);
        assert_eq!(own.tinted(red, &shaders), own);
        assert_eq!(own.emitting(orange, &shaders), own);
    }

    /// A model draw passes the check only with a model draw's parameters naming one of the run's
    /// materials.
    #[test]
    fn model_draws_check_their_materials_against_the_runs() {
        let mut meshes = Meshes::default();
        let mut shaders = Shaders::default();
        let mut materials = Materials::default();
        let packed = crate::ModelMesh::pack("a", &[corner(); 3], vec![0, 1, 2], Vec::new());
        let mesh = meshes.add_model("a", &packed.unwrap()).unwrap();
        let material = materials.add(&Material::default());
        let draw = MeshDraw::with_material(mesh, material, &materials, &mut shaders);
        assert!(draw.check(&shaders, 1).is_ok());
        let (mesh, shader, opaque, culls, params) = draw.parts();
        let past = |material: u32| {
            let mut params = params.to_vec();
            params[..4].copy_from_slice(&material.to_ne_bytes());
            MeshDraw::from_parts(mesh, shader, opaque, culls, &params).unwrap()
        };
        let short = MeshDraw::from_parts(mesh, shader, opaque, culls, &params[..4]).unwrap();
        let bad = [past(1), past(u32::MAX), short];
        for draw in bad {
            let error = draw.check(&shaders, 1).unwrap_err().error();
            assert_eq!(error.code(), codes::RENDERER_BAD_DRAW, "{draw:?}");
        }
        assert!(past(1).check(&shaders, 2).is_ok(), "once the run has two");
    }

    /// A world's draw passes the check only through a game's shader or a model shader, with the
    /// parameters that shader takes.
    ///
    /// The engine's other shaders read texture and sampler indices from their parameters, so a
    /// draw through one of them fails whatever its bytes. So does one through a shader not handed
    /// out. One through a game's shader that was removed passes, because it draws nothing.
    #[test]
    fn world_draws_name_only_games_and_model_shaders() {
        use std::path::Path;

        use gg_gpu::Blend;

        use crate::shader::Shader;

        let mut shaders = Shaders::default();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/flat_color.slang");
        let flat = shaders.add::<[f32; 3], Vec4>("flat", &fixture, Blend::Opaque);
        let flat = flat.expect("the shader compiles");
        // Each as wide as its shader takes, or as a draw holds, of bytes that index past every
        // table.
        fn through<V, P>(shader: Shader<V, P>) -> MeshDraw {
            let params = vec![0xff; size_of::<P>().min(MeshDraw::MAX_PARAMS)];
            MeshDraw::from_parts(0, shader.index, false, false, &params).expect("64 bytes at most")
        }
        let engine = [
            through(crate::sprite::SHADER),
            through(shaders.circle()),
            through(shaders.line()),
            through(shaders.grid()),
            through(shaders.text()),
            through(shaders.sprite_cut()),
        ];
        let unknown = MeshDraw::from_parts(0, shaders.count(), false, false, &[]).unwrap();
        let narrow = MeshDraw::from_parts(0, flat.index, false, false, &[0; 4]).unwrap();
        for draw in engine.into_iter().chain([unknown, narrow]) {
            let error = draw.check(&shaders, u32::MAX).unwrap_err().error();
            assert_eq!(error.code(), codes::RENDERER_BAD_DRAW, "{draw:?}");
        }
        let game = MeshDraw::new(Mesh::new(0), flat, Vec4::ONE);
        assert!(game.check(&shaders, 0).is_ok(), "a game's shader's");
        shaders.remove(flat);
        assert!(narrow.check(&shaders, 0).is_ok(), "a removed shader's");
    }

    /// Each material's entry is written when added and replaced.
    ///
    /// The last waiting write replaces earlier ones. Each texture samples as it says. A material
    /// without a normal map is flagged so, and so is one that blends. An unlit one passes no light.
    #[test]
    fn materials_are_written_as_they_are_added_and_replaced() {
        let mut materials = Materials::default();
        let (white, other) = (Texture::WHITE, Texture { index: 7 });
        let first = materials.add(&Material::default());
        let nearest = Sampled {
            texture: other,
            nearest: true,
            wrap: Wrap::Clamp,
        };
        let mapped = Material {
            base_color_texture: nearest,
            normal_texture: Some(Sampled::of(other)),
            unlit: true,
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..Material::default()
        };
        let second = materials.add(&mapped);
        assert_eq!([first.index(), second.index()], [0, 1]);
        materials.replace(first, &mapped);
        let changed: Vec<u32> = materials
            .changes
            .iter()
            .map(|change| match *change {
                Change::Set(index, _) | Change::Removed(index) => index,
            })
            .collect();
        assert_eq!(changed, [0, 1], "the replacement took the add's place");
        let Change::Set(_, entry) = materials.changes[0] else {
            panic!("expected Change::Set");
        };
        assert_eq!(entry, Entry::new(&mapped));
        assert_eq!(entry.flags, UNLIT | NORMAL_MAPPED);
        assert_eq!(entry.cutoff, 0.5);
        let anisotropic = Wrap::Repeat.anisotropic();
        assert_eq!(entry.textures[0], [7, Sampler::NearestClamp.index()]);
        assert_eq!(entry.textures[2], [7, anisotropic]);
        assert_eq!(entry.textures[1], [white.index, anisotropic]);
        let plain = Entry::new(&Material::default());
        assert_eq!(plain.flags, 0, "lit, without a normal map");
        let surface = (
            plain.metallic,
            plain.roughness,
            plain.specular,
            plain.glossiness,
        );
        assert_eq!(surface, (1.0, 1.0, Vec3::ONE, 0.0));
        assert_eq!(plain.clearcoat, 0.0, "without a clearcoat");
        let coat = Clearcoat {
            factor: 0.5,
            roughness: 0.25,
            normal_texture: Some(Sampled {
                nearest: true,
                wrap: Wrap::Clamp,
                texture: Texture { index: 9 },
            }),
            ..Clearcoat::default()
        };
        let coated = Entry::new(&Material {
            clearcoat: Some(coat),
            ..Material::default()
        });
        assert_eq!(coated.flags, CLEARCOAT_NORMAL_MAPPED);
        assert_eq!((coated.clearcoat, coated.clearcoat_roughness), (0.5, 0.25));
        let [factor, _, normals] = coated.clearcoat_textures;
        assert_eq!(factor, white.index | anisotropic << 28);
        assert_eq!(normals, 9 | Sampler::NearestClamp.index() << 28);
        let unlit = Entry::new(&Material {
            clearcoat: Some(coat),
            unlit: true,
            ..Material::default()
        });
        assert_eq!((unlit.clearcoat, unlit.flags), (0.0, UNLIT));
        assert!(!plain.is_cloth(), "without a sheen");
        let sheen = Sheen {
            color: Vec3::new(0.5, 0.25, 0.0),
            roughness: 0.75,
            roughness_texture: Sampled {
                nearest: true,
                wrap: Wrap::Clamp,
                texture: Texture { index: 9 },
            },
            ..Sheen::default()
        };
        let cloth = Material {
            sheen: Some(sheen),
            ..Material::default()
        };
        let velvet = Entry::new(&cloth);
        assert!(velvet.is_cloth());
        assert_eq!((velvet.sheen, velvet.sheen_roughness), (sheen.color, 0.75));
        let textures = [
            white.index | anisotropic << 28,
            9 | Sampler::NearestClamp.index() << 28,
        ];
        assert_eq!(velvet.sheen_textures, textures);
        let unlit = Entry::new(&Material {
            unlit: true,
            ..cloth
        });
        assert!(!unlit.is_cloth(), "an unlit material's sheen shows");
        assert!(!plain.is_translucent(), "nothing passes light by default");
        let translucency = Translucency {
            factor: 0.25,
            color: Vec3::new(0.5, 1.0, 0.0),
            color_texture: sheen.roughness_texture,
            ..Translucency::default()
        };
        let leaf = Material {
            translucency: Some(translucency),
            ..Material::default()
        };
        let green = Entry::new(&leaf);
        assert!(green.is_translucent() && green.is_layered());
        assert_eq!(
            (green.translucency, green.translucent_color),
            (0.25, translucency.color)
        );
        assert_eq!(green.translucent_textures, textures);
        let unlit = Entry::new(&Material {
            unlit: true,
            ..leaf
        });
        assert!(
            !unlit.is_translucent(),
            "an unlit material lets light through"
        );
        let glossy = Entry::new(&Material {
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::splat(0.5),
                glossiness: 0.25,
            },
            ..Material::default()
        });
        assert_eq!(glossy.flags, SPECULAR_GLOSSINESS);
        let surface = (
            glossy.metallic,
            glossy.roughness,
            glossy.specular,
            glossy.glossiness,
        );
        assert_eq!(surface, (0.0, 0.0, Vec3::splat(0.5), 0.25));
        materials.changes.clear();
        materials.replace(second, &Material::default());
        assert_eq!(materials.changes, [Change::Set(1, plain)]);
    }

    /// Removing a material strips pending writes, emits one `Removed` change, keeps `count`
    /// monotonic, and makes later removes and replacements no-ops.
    #[test]
    fn removing_a_material_is_idempotent_and_drops_pending_writes() {
        let mut materials = Materials::default();
        let red = Material {
            base_color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..Material::default()
        };
        let blue = Material {
            base_color: Vec4::new(0.0, 0.0, 1.0, 1.0),
            ..Material::default()
        };
        // Add and remove in the same frame: pending `Set` is stripped.
        let a = materials.add(&red);
        let b = materials.add(&blue);
        materials.remove(a);
        assert_eq!(
            materials.changes,
            [Change::Set(1, Entry::new(&blue)), Change::Removed(0)]
        );
        assert_eq!(materials.count(), 2, "count stays monotonic");

        // Double remove is a no-op.
        materials.changes.clear();
        materials.remove(a);
        assert!(materials.changes.is_empty());

        // Replace after remove is a no-op.
        materials.replace(a, &blue);
        assert!(materials.changes.is_empty());

        // Removing a previously uploaded material emits `Removed` and ignores later replaces.
        materials.remove(b);
        assert_eq!(materials.changes, [Change::Removed(1)]);
        materials.changes.clear();
        materials.replace(b, &red);
        assert!(materials.changes.is_empty());

        // New adds continue monotonically after removed handles.
        let c = materials.add(&red);
        assert_eq!(c.index(), 2);
        assert_eq!(materials.count(), 3);
    }

    #[test]
    #[should_panic(expected = "is one of another `Materials`")]
    fn another_materials_material_cant_be_removed() {
        Materials::default().remove(MaterialId { index: 0 });
    }

    #[test]
    fn a_sampled_texture_at_its_nearest_texel_wraps_as_it_says() {
        let nearest = [
            (Wrap::Clamp, Sampler::NearestClamp),
            (Wrap::Repeat, Sampler::NearestRepeat),
            (Wrap::Mirror, Sampler::NearestMirror),
        ];
        for (wrap, sampler) in nearest {
            let sampled = Sampled {
                nearest: true,
                wrap,
                ..Sampled::WHITE
            };
            assert_eq!(sampled.sampler(), sampler.index(), "{wrap:?}");
        }
        let filtered = Sampled {
            wrap: Wrap::Mirror,
            ..Sampled::WHITE
        };
        assert_eq!(filtered.sampler(), Wrap::Mirror.anisotropic());
    }

    /// Of the model shaders, a material's entry takes the one its draws take.
    #[test]
    fn a_materials_entry_takes_its_draws_shader() {
        let alphas = [
            AlphaMode::Opaque,
            AlphaMode::Mask { cutoff: 0.5 },
            AlphaMode::Blend,
        ];
        let smooth = Workflow::MetallicRoughness {
            metallic: 0.0,
            roughness: 0.0,
        };
        let pane = Material {
            transmission: 1.0,
            workflow: smooth,
            ..Material::default()
        };
        let looks = [
            Material::default(),
            Material {
                clearcoat: Some(Clearcoat::default()),
                ..Material::default()
            },
            pane,
            Material {
                volume: Some(Volume {
                    attenuation_color: Vec3::ONE,
                    attenuation_distance: 1.0,
                }),
                ..pane
            },
            Material {
                unlit: true,
                ..pane
            },
        ];
        let mut shaders = Shaders::default();
        shaders.add_model_shaders();
        let mut meshes = crate::Meshes::default();
        let packed = crate::ModelMesh::pack("a", &[corner(); 3], vec![0, 1, 2], Vec::new());
        let mesh = (meshes.add_model("a", &packed.expect("a mesh"))).expect("a mesh");
        for (look, alpha) in (looks.into_iter()).flat_map(|look| alphas.map(|alpha| (look, alpha)))
        {
            let material = Material { alpha, ..look };
            let mut materials = Materials::default();
            let id = materials.add(&material);
            let drawn = MeshDraw::with_material(mesh, id, &materials, &mut shaders).shader;
            let entry = Entry::new(&material);
            let taken = shaders.changes.iter().filter_map(|change| match change {
                crate::shader::Change::Added(added) if added.model && entry.takes(added) => {
                    Some(added.index)
                }
                _ => None,
            });
            assert_eq!(taken.collect::<Vec<_>>(), [drawn], "{material:?}");
        }
    }

    #[test]
    fn rough_glass_predicate_matches_workflow_and_drawn_routing() {
        let map = Sampled::of(Texture { index: 5 });
        let smooth_mr = Material {
            transmission: 1.0,
            workflow: Workflow::MetallicRoughness {
                metallic: 0.0,
                roughness: 0.0,
            },
            metallic_roughness_texture: map,
            ..Material::default()
        };
        assert!(!Entry::new(&smooth_mr).is_rough_glass());
        assert!(!Drawn::of(&smooth_mr).bends);

        let rough_mr = Material {
            workflow: Workflow::MetallicRoughness {
                metallic: 0.0,
                roughness: 0.25,
            },
            ..smooth_mr
        };
        assert!(Entry::new(&rough_mr).is_rough_glass());
        assert!(Drawn::of(&rough_mr).bends);

        let smooth_sg = Material {
            transmission: 1.0,
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::splat(0.04),
                glossiness: 1.0,
            },
            metallic_roughness_texture: Sampled::WHITE,
            ..Material::default()
        };
        assert!(!Entry::new(&smooth_sg).is_rough_glass());
        assert!(!Drawn::of(&smooth_sg).bends);

        let mapped_sg = Material {
            metallic_roughness_texture: map,
            ..smooth_sg
        };
        assert!(Entry::new(&mapped_sg).is_rough_glass());
        assert!(Drawn::of(&mapped_sg).bends);

        let rough_sg = Material {
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::splat(0.04),
                glossiness: 0.8,
            },
            ..smooth_sg
        };
        assert!(Entry::new(&rough_sg).is_rough_glass());
        assert!(Drawn::of(&rough_sg).bends);

        let unlit_rough = Material {
            unlit: true,
            ..rough_mr
        };
        assert!(!Entry::new(&unlit_rough).is_rough_glass());

        let opaque_rough = Material {
            transmission: 0.0,
            ..rough_mr
        };
        assert!(!Entry::new(&opaque_rough).is_rough_glass());
    }
}
