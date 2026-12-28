//! Per-variant graphics pipelines for each shader, built lazily on first use or recompiled on
//! hot reload.

use std::ffi::{CStr, CString};
use std::mem;
use std::sync::Arc;
use std::thread;

use gg_core::Result;
use gg_core::math::Mat4;
use gg_gpu::{Blend, Device, Format, GraphicsDesc, Pipeline};

use super::casters::sphere_of;
use super::cull::CullPlan;
use super::{Casting, GpuShader, Held, MeshPass, Part, Way, scene};
use crate::ahead::Drawing;
use crate::parallel::{self, Making};
use crate::{Draws, Shaders, Uploads, shader, shadow};

/// Every graphics pipeline variant a [`GpuShader`] can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Variant {
    Shaded = 0,
    ShadedScaled = 1,
    Shadow = 2,
    Depth = 3,
    DepthScaled = 4,
    Normals = 5,
    NormalsScaled = 6,
    Motion = 7,
    MotionScaled = 8,
    Through = 9,
    ThroughScaled = 10,
    Backs = 11,
    Passing = 12,
    GlassDepth = 13,
    MeshletShaded = 14,
    MeshletShadedScaled = 15,
    MeshletShadow = 16,
    MeshletDepth = 17,
    MeshletDepthScaled = 18,
    MeshletNormals = 19,
    MeshletNormalsScaled = 20,
    MeshletMotion = 21,
    MeshletMotionScaled = 22,
    Visibility = 23,
    Canvas = 24,
    ShadedEqual = 25,
    ShadedEqualScaled = 26,
    MeshletShadedEqual = 27,
    MeshletShadedEqualScaled = 28,
    LampShadow = 29,
    Beyond = 30,
    GlassFront = 31,
}

impl Variant {
    pub(crate) const COUNT: usize = 32;

    /// Whether it shades, or finds normals, only where the depth drawn before it is as near, as
    /// [`make_variant`] makes it.
    pub(super) fn shades_nearest(self) -> bool {
        matches!(
            self,
            Self::ShadedEqual
                | Self::ShadedEqualScaled
                | Self::Normals
                | Self::NormalsScaled
                | Self::MeshletShadedEqual
                | Self::MeshletShadedEqualScaled
                | Self::MeshletNormals
                | Self::MeshletNormalsScaled
        )
    }

    fn from_index(index: u8) -> Self {
        match index {
            0 => Self::Shaded,
            1 => Self::ShadedScaled,
            2 => Self::Shadow,
            3 => Self::Depth,
            4 => Self::DepthScaled,
            5 => Self::Normals,
            6 => Self::NormalsScaled,
            7 => Self::Motion,
            8 => Self::MotionScaled,
            9 => Self::Through,
            10 => Self::ThroughScaled,
            11 => Self::Backs,
            12 => Self::Passing,
            13 => Self::GlassDepth,
            14 => Self::MeshletShaded,
            15 => Self::MeshletShadedScaled,
            16 => Self::MeshletShadow,
            17 => Self::MeshletDepth,
            18 => Self::MeshletDepthScaled,
            19 => Self::MeshletNormals,
            20 => Self::MeshletNormalsScaled,
            21 => Self::MeshletMotion,
            22 => Self::MeshletMotionScaled,
            23 => Self::Visibility,
            24 => Self::Canvas,
            25 => Self::ShadedEqual,
            26 => Self::ShadedEqualScaled,
            27 => Self::MeshletShadedEqual,
            28 => Self::MeshletShadedEqualScaled,
            29 => Self::LampShadow,
            30 => Self::Beyond,
            31 => Self::GlassFront,
            _ => unreachable!("variant index out of range"),
        }
    }
}

/// A compact bitset of [`Variant`]s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VariantMask(u32);

impl VariantMask {
    pub(crate) const EMPTY: Self = Self(0);
    pub(crate) const SHADED: Self = Self::of(Variant::Shaded);

    pub(crate) const fn of(variant: Variant) -> Self {
        Self(1u32 << (variant as u8))
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) fn insert(&mut self, variant: Variant) {
        self.0 |= 1u32 << (variant as u8);
    }

    pub(crate) const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub(crate) const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub(crate) fn iter(self) -> VariantIter {
        VariantIter(self.0)
    }
}

/// Iterates set [`Variant`] bits of a [`VariantMask`] in ascending order.
pub(crate) struct VariantIter(u32);

impl Iterator for VariantIter {
    type Item = Variant;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0 == 0 {
            return None;
        }
        let bit = self.0.trailing_zeros() as u8;
        self.0 &= self.0 - 1;
        Some(Variant::from_index(bit))
    }
}

/// The constants that specialize a model shader to scale its derivatives: `SCALED`, constant 0, as
/// true (shaders/shading.slang).
const SCALED: [u32; 1] = [1];

/// Geometry modules and entry point shared across a group of [`Variant`]s (either vertex geometry
/// or meshlet geometry).
struct Geometry<'a> {
    spirv: &'a [u8],
    /// The module of its shadows' fragment shader, if they have one, and the shader's name.
    shadow: Option<&'a [u8]>,
    shadow_entry: &'static CStr,
    normals: Option<&'a [u8]>,
    entry: &'a CStr,
    mesh: Option<&'a [u8]>,
}

/// Returns every [`Variant`] that `added` supports on `device`.
pub(super) fn available_mask(added: &shader::Added, device: &Device) -> VariantMask {
    let mut mask = VariantMask::of(Variant::Shaded);
    let writes_depth = shader::writes_depth(added.blend);
    let scaled = added.scales && device.ignores_anisotropic_bias();
    let has_shadow = added.shadow.is_some();
    let prepass_depth = writes_depth && (!added.discards || has_shadow);
    let has_meshlets = added.meshlets.is_some();
    let has_normals = has_meshlets && writes_depth;
    let glass = added.through.is_some() || added.backs.is_some();

    if scaled {
        mask.insert(Variant::ShadedScaled);
    }
    if writes_depth {
        mask.insert(Variant::Shadow);
    }
    if prepass_depth {
        mask.insert(Variant::Depth);
        mask.insert(Variant::ShadedEqual);
        if scaled {
            mask.insert(Variant::ShadedEqualScaled);
            if has_shadow {
                mask.insert(Variant::DepthScaled);
            }
        }
    }
    if has_meshlets && writes_depth {
        mask.insert(Variant::LampShadow);
    }
    if has_normals {
        mask.insert(Variant::Normals);
        mask.insert(Variant::Motion);
        if scaled {
            mask.insert(Variant::NormalsScaled);
            if has_shadow {
                mask.insert(Variant::MotionScaled);
            }
        }
    }
    if added.through.is_some() {
        mask.insert(Variant::Through);
        if scaled {
            mask.insert(Variant::ThroughScaled);
        }
    }
    if added.backs.is_some() {
        mask.insert(Variant::Backs);
        mask.insert(Variant::Beyond);
    }
    if added.passing.is_some() {
        mask.insert(Variant::Passing);
    }
    if glass {
        mask.insert(Variant::GlassDepth);
        mask.insert(Variant::GlassFront);
    }
    if has_meshlets {
        mask.insert(Variant::MeshletShaded);
        mask.insert(Variant::Visibility);
        if scaled {
            mask.insert(Variant::MeshletShadedScaled);
        }
        if writes_depth {
            mask.insert(Variant::MeshletShadow);
            mask.insert(Variant::MeshletNormals);
            mask.insert(Variant::MeshletMotion);
            if scaled {
                mask.insert(Variant::MeshletNormalsScaled);
                if has_shadow {
                    mask.insert(Variant::MeshletMotionScaled);
                }
            }
        }
        if prepass_depth {
            mask.insert(Variant::MeshletDepth);
            mask.insert(Variant::MeshletShadedEqual);
            if scaled {
                mask.insert(Variant::MeshletShadedEqualScaled);
                if has_shadow {
                    mask.insert(Variant::MeshletDepthScaled);
                }
            }
        }
    }
    if added.canvas.is_some() {
        mask.insert(Variant::Canvas);
    }
    mask
}

/// Builds a single graphics [`Pipeline`] for `variant` of `added` on `device`.
///
/// # Panics
///
/// - If `variant` is not in [`available_mask(added, device)`](available_mask).
pub(crate) fn make_variant(
    device: &Arc<Device>,
    added: &shader::Added,
    variant: Variant,
) -> Result<Pipeline> {
    let writes_depth = shader::writes_depth(added.blend);
    // Glass that bends light writes depth while it blends, so only the nearest shows.
    let shaded_depth = writes_depth || added.backs.is_some();
    let name = added.name.as_str();

    let vertex_geo = || Geometry {
        spirv: &added.spirv,
        shadow: added.shadow.as_deref(),
        shadow_entry: c"shadow_main",
        normals: (added.meshlets.as_deref()).map(|m| m.normals.as_slice()),
        entry: c"vertex_main",
        mesh: None,
    };
    let meshlet_geo = || {
        let meshlets = added
            .meshlets
            .as_deref()
            .expect("meshlet variant requires meshlet modules");
        if device.mesh_shaders() {
            Geometry {
                spirv: &added.spirv,
                shadow: added.shadow.as_deref(),
                shadow_entry: c"shadow_main",
                normals: Some(meshlets.normals.as_slice()),
                entry: c"mesh_main",
                mesh: Some(meshlets.mesh.as_slice()),
            }
        } else {
            Geometry {
                spirv: meshlets.vertices.as_slice(),
                shadow: meshlets.vertices_shadow.as_deref(),
                shadow_entry: c"shadow_main",
                normals: Some(meshlets.vertices_normals.as_slice()),
                entry: c"meshlet_vertex_main",
                mesh: None,
            }
        }
    };

    let shaded = |geo: Geometry<'_>,
                  label: &str,
                  depth_write: bool,
                  depth_equal: bool,
                  constants: &[u32]| {
        Pipeline::graphics(
            device,
            &GraphicsDesc {
                name: label,
                spirv: geo.spirv,
                vertex: geo.entry,
                mesh: geo.mesh,
                fragment: Some(c"fragment_main"),
                format: Format::HDR.with_ids().with_motion().with_lit().with_depth(),
                blend: added.blend,
                depth_write: !depth_equal && depth_write,
                depth_equal,
                ids_write: added.ids,
                depth_bias: 0.0,
                depth_clamp: false,
                constants,
            },
        )
    };
    let depth_only = |geo: Geometry<'_>, label: &str, shadow: bool, constants: &[u32]| {
        Pipeline::graphics(
            device,
            &GraphicsDesc {
                name: label,
                spirv: geo.shadow.unwrap_or(geo.spirv),
                vertex: geo.entry,
                mesh: geo.mesh,
                fragment: geo.shadow.map(|_| geo.shadow_entry),
                format: Format::DEPTH,
                blend: Blend::Opaque,
                depth_write: true,
                depth_equal: false,
                ids_write: false,
                depth_bias: if shadow { shadow::DEPTH_BIAS } else { 0.0 },
                depth_clamp: shadow,
                constants,
            },
        )
    };
    let normals = |geo: Geometry<'_>, label: &str, constants: &[u32]| {
        let spirv = geo
            .normals
            .expect("normals variant requires normals module");
        Pipeline::graphics(
            device,
            &GraphicsDesc {
                name: label,
                spirv,
                vertex: geo.entry,
                mesh: geo.mesh,
                fragment: Some(c"normal_main"),
                format: Format::HDR.with_motion().with_depth(),
                blend: Blend::Opaque,
                depth_write: false,
                depth_equal: true,
                ids_write: false,
                depth_bias: 0.0,
                depth_clamp: false,
                constants,
            },
        )
    };
    let motion = |geo: Geometry<'_>, label: &str, constants: &[u32]| {
        let spirv = geo.normals.expect("motion variant requires normals module");
        Pipeline::graphics(
            device,
            &GraphicsDesc {
                name: label,
                spirv,
                vertex: geo.entry,
                mesh: geo.mesh,
                fragment: Some(c"motion_main"),
                format: Format::MOTION.with_depth(),
                blend: Blend::Opaque,
                depth_write: false,
                depth_equal: true,
                ids_write: false,
                depth_bias: 0.0,
                depth_clamp: false,
                constants,
            },
        )
    };
    let through = |label: &str, constants: &[u32]| {
        let spirv = added
            .through
            .as_deref()
            .expect("through variant requires through module");
        let format = Format::HDR.with_ids().with_motion().with_lit().with_depth();
        let desc = GraphicsDesc::new(label, spirv, c"through_main", format, Blend::Multiply);
        let desc = GraphicsDesc { constants, ..desc };
        Pipeline::graphics(device, &desc)
    };

    match variant {
        Variant::Shaded => shaded(vertex_geo(), name, shaded_depth, false, &[]),
        Variant::ShadedScaled => shaded(
            vertex_geo(),
            &format!("{name} scaled"),
            shaded_depth,
            false,
            &SCALED,
        ),
        Variant::ShadedEqual => shaded(
            vertex_geo(),
            &format!("{name} equal"),
            shaded_depth,
            true,
            &[],
        ),
        Variant::ShadedEqualScaled => shaded(
            vertex_geo(),
            &format!("{name} equal scaled"),
            shaded_depth,
            true,
            &SCALED,
        ),
        Variant::Shadow => depth_only(vertex_geo(), &format!("{name} shadow"), true, &[]),
        Variant::Depth => depth_only(vertex_geo(), &format!("{name} depth"), false, &[]),
        Variant::DepthScaled => depth_only(
            vertex_geo(),
            &format!("{name} depth scaled"),
            false,
            &SCALED,
        ),
        Variant::Normals => normals(vertex_geo(), &format!("{name} normals"), &[]),
        Variant::NormalsScaled => normals(vertex_geo(), &format!("{name} normals scaled"), &SCALED),
        Variant::Motion => motion(vertex_geo(), &format!("{name} motion"), &[]),
        Variant::MotionScaled => motion(vertex_geo(), &format!("{name} motion scaled"), &SCALED),
        Variant::Through => through(&format!("{name} through"), &[]),
        Variant::ThroughScaled => through(&format!("{name} through scaled"), &SCALED),
        Variant::Backs => {
            let spirv = added
                .backs
                .as_deref()
                .expect("backs variant requires backs module");
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name: &format!("{name} backs"),
                    spirv,
                    vertex: c"vertex_main",
                    mesh: None,
                    fragment: Some(c"back_main"),
                    format: Format::HDR.with_depth(),
                    blend: Blend::Opaque,
                    depth_write: true,
                    depth_equal: false,
                    ids_write: false,
                    depth_bias: 0.0,
                    depth_clamp: false,
                    constants: &[],
                },
            )
        }
        Variant::Beyond => {
            let spirv = added
                .backs
                .as_deref()
                .expect("beyond variant requires backs module");
            Pipeline::graphics(
                device,
                &GraphicsDesc::new(
                    &format!("{name} beyond"),
                    spirv,
                    c"beyond_main",
                    Format::HDR,
                    Blend::Added,
                ),
            )
        }
        Variant::GlassFront => {
            let spirv = (added.through.as_deref())
                .or(added.backs.as_deref())
                .expect("glass front variant requires through or backs module");
            let label = format!("{name} glass front");
            let format = Format::HDR.with_depth();
            let desc = GraphicsDesc::new(&label, spirv, c"front_main", format, Blend::Opaque);
            let desc = GraphicsDesc {
                depth_write: true,
                ..desc
            };
            Pipeline::graphics(device, &desc)
        }
        Variant::Passing => {
            let spirv = added
                .passing
                .as_deref()
                .expect("passing variant requires passing module");
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name: &format!("{name} passing"),
                    spirv,
                    vertex: c"vertex_main",
                    mesh: None,
                    fragment: Some(c"passing_main"),
                    format: Format::HDR,
                    blend: Blend::Summed,
                    depth_write: false,
                    depth_equal: false,
                    ids_write: false,
                    depth_bias: 0.0,
                    depth_clamp: false,
                    constants: &[],
                },
            )
        }
        Variant::GlassDepth => depth_only(vertex_geo(), &format!("{name} glass depth"), false, &[]),
        Variant::MeshletShaded => shaded(
            meshlet_geo(),
            &format!("{name} meshlets"),
            writes_depth,
            false,
            &[],
        ),
        Variant::MeshletShadedScaled => shaded(
            meshlet_geo(),
            &format!("{name} meshlets scaled"),
            writes_depth,
            false,
            &SCALED,
        ),
        Variant::MeshletShadedEqual => shaded(
            meshlet_geo(),
            &format!("{name} meshlets equal"),
            writes_depth,
            true,
            &[],
        ),
        Variant::MeshletShadedEqualScaled => shaded(
            meshlet_geo(),
            &format!("{name} meshlets equal scaled"),
            writes_depth,
            true,
            &SCALED,
        ),
        Variant::LampShadow => {
            let meshlets = added.meshlets.as_deref();
            let geo = Geometry {
                shadow: meshlets.map(|meshlets| meshlets.lamp.as_slice()),
                shadow_entry: c"lamp_main",
                ..vertex_geo()
            };
            let label = format!("{name} lamp shadow");
            depth_only(geo, &label, true, &[])
        }
        Variant::MeshletShadow => {
            depth_only(meshlet_geo(), &format!("{name} meshlets shadow"), true, &[])
        }
        Variant::MeshletDepth => {
            depth_only(meshlet_geo(), &format!("{name} meshlets depth"), false, &[])
        }
        Variant::MeshletDepthScaled => depth_only(
            meshlet_geo(),
            &format!("{name} meshlets depth scaled"),
            false,
            &SCALED,
        ),
        Variant::MeshletNormals => normals(meshlet_geo(), &format!("{name} meshlets normals"), &[]),
        Variant::MeshletNormalsScaled => normals(
            meshlet_geo(),
            &format!("{name} meshlets normals scaled"),
            &SCALED,
        ),
        Variant::MeshletMotion => motion(meshlet_geo(), &format!("{name} meshlets motion"), &[]),
        Variant::MeshletMotionScaled => motion(
            meshlet_geo(),
            &format!("{name} meshlets motion scaled"),
            &SCALED,
        ),
        Variant::Visibility => {
            let meshlets = added
                .meshlets
                .as_deref()
                .expect("visibility variant requires meshlet modules");
            visibility_pipeline(device, name, meshlets)
        }
        Variant::Canvas => {
            let spirv = added
                .canvas
                .as_deref()
                .expect("canvas variant requires canvas module");
            canvas_pipeline(device, added, spirv)
        }
    }
}

/// Draws model shader `name`'s meshlets into the visibility buffer, from `meshlets`' modules.
///
/// It draws by the shader's mesh shader where the device has mesh shaders, else by its vertex
/// shaders.
fn visibility_pipeline(
    device: &Arc<Device>,
    name: &str,
    meshlets: &shader::Meshlets,
) -> Result<Pipeline> {
    let name = format!("{name} visibility");
    let (spirv, vertex, mesh, fragment) = if device.mesh_shaders() {
        let mesh = Some(meshlets.visibility_mesh.as_slice());
        let entries = (c"mesh_visibility_main", c"visibility_primitive_main");
        (
            meshlets.visibility_primitive.as_slice(),
            entries.0,
            mesh,
            entries.1,
        )
    } else {
        let entries = (c"meshlet_visibility_main", c"visibility_main");
        (meshlets.visibility.as_slice(), entries.0, None, entries.1)
    };
    Pipeline::graphics(
        device,
        &GraphicsDesc {
            name: &name,
            spirv,
            vertex,
            mesh,
            fragment: Some(fragment),
            format: Format::VISIBILITY.with_ids().with_depth(),
            blend: Blend::Opaque,
            depth_write: true,
            depth_equal: false,
            ids_write: true,
            depth_bias: 0.0,
            depth_clamp: false,
            constants: &[],
        },
    )
}

/// Draws shader `added` on the canvas, from `spirv`, its [module](shader::Added::canvas) for that.
fn canvas_pipeline(device: &Arc<Device>, added: &shader::Added, spirv: &[u8]) -> Result<Pipeline> {
    let name = format!("{} canvas", added.name);
    let format = Format::HDR.with_ids();
    let desc = GraphicsDesc::new(&name, spirv, c"canvas_main", format, Blend::Through);
    let ids_write = added.ids;
    Pipeline::graphics(device, &GraphicsDesc { ids_write, ..desc })
}

/// Pre-built variant sets for engine shaders explicitly named in
/// [`Settings::shaders`](crate::Settings::shaders), kept until a frame brings each shader.
pub(super) struct Early(
    Vec<(
        shader::Added,
        VariantMask,
        [Option<Pipeline>; Variant::COUNT],
    )>,
);

impl Early {
    /// Builds pipelines ONLY for the engine shaders explicitly named in `names`.
    ///
    /// When `names` is empty, builds 0 pipelines and spawns 0 threads (does not pre-build
    /// `"sprite"`).
    pub(super) fn new(device: &Arc<Device>, names: &[&str]) -> Result<Self> {
        if names.is_empty() {
            return Ok(Self(Vec::new()));
        }
        let mut shaders = Shaders::default();
        if !names.contains(&"sprite") {
            shaders.changes.clear();
        }
        for name in names {
            if *name == "sprite" {
                continue;
            }
            (shaders.add_engine(name)).expect("the engine has the shader");
        }
        let added: Vec<_> = (shaders.changes.into_iter())
            .filter_map(|change| match change {
                shader::Change::Added(added) => Some(*added),
                shader::Change::Removed(_) => None,
            })
            .collect();
        let built: Result<Vec<_>> = thread::scope(|scope| {
            let tasks: Vec<_> = added
                .iter()
                .map(|added| {
                    let mask = available_mask(added, device);
                    let mut making: [Option<Making<'_, Pipeline>>; Variant::COUNT] =
                        [const { None }; Variant::COUNT];
                    for variant in mask.iter() {
                        making[variant as usize] = Some(parallel::make(scope, move || {
                            make_variant(device, added, variant)
                        }));
                    }
                    (mask, making)
                })
                .collect();
            let mut results = Vec::with_capacity(tasks.len());
            for (mask, making) in tasks {
                let mut pipelines = [const { None }; Variant::COUNT];
                for (slot, task) in pipelines.iter_mut().zip(making) {
                    if let Some(task) = task {
                        *slot = Some(task.made()?);
                    }
                }
                results.push((mask, pipelines));
            }
            Ok(results)
        });
        let entries = added
            .into_iter()
            .zip(built?)
            .map(|(added, (mask, pipelines))| (added, mask, pipelines))
            .collect();
        Ok(Self(entries))
    }

    /// Takes the pipelines made for `added`, if any were: of a shader of its name and code.
    fn take(
        &mut self,
        added: &shader::Added,
    ) -> Option<(VariantMask, [Option<Pipeline>; Variant::COUNT])> {
        let same = |early: &shader::Added| {
            (&early.name, &early.spirv, early.blend) == (&added.name, &added.spirv, added.blend)
        };
        let at = self.0.iter().position(|(early, ..)| same(early))?;
        let (_, mask, pipelines) = self.0.swap_remove(at);
        Some((mask, pipelines))
    }
}

/// Builds a [`GpuShader`] from its source metadata and optional pre-built pipelines.
fn make_gpu_shader(
    added: Arc<shader::Added>,
    device: &Device,
    built: VariantMask,
    pipelines: [Option<Pipeline>; Variant::COUNT],
) -> GpuShader {
    let writes_depth = shader::writes_depth(added.blend);
    let has_meshlets = added.meshlets.is_some();
    let has_shadow = added.shadow.is_some();
    let has_normals = has_meshlets && writes_depth;
    let label = CString::new(added.name.split('\0').next().unwrap_or_default())
        .expect("cut at its first nul");
    let vertex_size = added.vertex_size;
    let params_size = added.params_size;
    let splits = added.splits;
    let model = added.model;
    let masked = has_meshlets && has_shadow;
    let has_canvas = added.canvas.is_some();
    let has_through = added.through.is_some();
    let has_backs = added.backs.is_some();
    let has_passing = added.passing.is_some();
    let scales = added.scales && device.ignores_anisotropic_bias();
    let discards = added.discards;
    let layered = added.layered;
    GpuShader {
        source: added,
        built,
        pipelines,
        label,
        vertex_size,
        params_size,
        writes_depth,
        splits,
        model,
        masked,
        has_meshlets,
        has_canvas,
        has_through,
        has_backs,
        has_passing,
        has_shadow,
        has_normals,
        scales,
        discards,
        layered,
    }
}

/// The variants a view drawn as `drawing` says could draw `added` by, whatever meshes come.
pub(crate) fn likely_variants(
    added: &Arc<shader::Added>,
    device: &Device,
    drawing: Drawing,
) -> VariantMask {
    let unmade = [const { None }; Variant::COUNT];
    let shader = make_gpu_shader(added.clone(), device, VariantMask::EMPTY, unmade);
    let Drawing {
        biased,
        visibility: beside_visibility,
        early: draws_early,
        depth_shared,
    } = drawing;
    let depth_prepassed = depth_shared[usize::from(!shader.has_normals)];
    let shaded = Way::Shaded {
        beside_visibility,
        depth_prepassed,
        part: Part::Whole,
    };
    // By its indices, which a mesh whose meshlets are still to come draws by too.
    let ways = [
        shaded,
        Way::Canvas,
        Way::Shadows(Casting::All),
        Way::GlassDepth,
        Way::GlassBacks,
        Way::Passing(0),
    ];
    // What reflections and ambient occlusion draw first.
    let early = [
        Way::Depth { beside_visibility },
        Way::Normals { beside_visibility },
        Way::Motion { beside_visibility },
        Way::BackFaces,
    ];
    let early = early.into_iter().filter(|_| draws_early);
    let mut mask = VariantMask::EMPTY;
    for way in ways.into_iter().chain(early) {
        let through = shader.through_variant(way, false, biased);
        let whole = shader.variant_for(way, false, biased, depth_prepassed);
        for variant in [through, whole].into_iter().flatten() {
            mask.insert(variant);
        }
    }
    if shader.has_meshlets {
        let way = if beside_visibility {
            Way::Visibility
        } else {
            shaded
        };
        let whole = shader.variant_for(way, true, biased, depth_prepassed);
        let shadow = device.mesh_shaders().then_some(Variant::MeshletShadow);
        // The last is for a lamp that has a size, such as a torch that's lit in play.
        let lamp = Some(Variant::LampShadow);
        for variant in [whole, shadow, lamp].into_iter().flatten() {
            mask.insert(variant);
        }
    }
    mask.intersection(available_mask(added, device))
}

/// Which mesh passes are active in a planned frame, used to gather missing shader [`Variant`]s.
pub(crate) struct VariantRequest<'a> {
    pub(crate) draws: &'a Draws,
    pub(crate) canvas: &'a Draws,
    pub(crate) has_canvas: bool,
    pub(crate) has_draws: bool,
    pub(crate) cull: Option<&'a CullPlan>,
    pub(crate) biased: bool,
    pub(crate) visibility: bool,
    pub(crate) shaded: bool,
    pub(crate) depth_prepassed: bool,
    pub(crate) depth_first: bool,
    pub(crate) early_depth: bool,
    pub(crate) early_normals: bool,
    pub(crate) early_motion: bool,
    pub(crate) early_back: bool,
    pub(crate) shadows: bool,
    /// Whether lamps' shadows are drawn, and whether from a light of some size.
    pub(crate) lamps: bool,
    pub(crate) lamps_cut: bool,
    pub(crate) passing: bool,
    pub(crate) glass_depth: bool,
    pub(crate) glass_front: bool,
    pub(crate) glass_backs: bool,
    pub(crate) uploads_assets: bool,
    pub(crate) anticipate_visibility: bool,
    pub(crate) anticipate_back_faces: bool,
    pub(crate) anticipate_shadows: bool,
}

impl MeshPass {
    /// Registers `uploads`' shaders without eagerly compiling pipelines for newly added shaders,
    /// drops removed shaders, and recompiles already-built variants of replaced shaders.
    ///
    /// A recompiled shader's new pipelines replace the old ones, which retire until the GPU is
    /// done with them. If compiling a replacement fails, it warns and retains the old shader
    /// untouched. Then it applies the scene's changes as frame `frame`'s and settles casters.
    /// Returns whether any of that changes what's drawn.
    ///
    /// # Panics
    ///
    /// - If they come from another `Shaders` than earlier ones.
    pub(crate) fn add_shaders(&mut self, uploads: &mut Uploads, frame: u64) -> Result<bool> {
        let _zone = gg_core::zone!();
        let changed = !uploads.shaders.is_empty();
        if !uploads.shaders.is_empty() {
            let changes = mem::take(&mut uploads.shaders);
            for change in changes {
                self.apply_shader_change(change);
            }
        }
        let (registered, casters) = ((&*self.meshes, &*self.shaders), &mut self.casters);
        // Of what's traced and isn't posed: a body walks and stands all the time, and hides little.
        let radius = |mesh, shader, transform: &[f32; 16]| {
            let (meshes, shaders) = registered;
            let shader = shaders.get(shader as usize).and_then(Option::as_ref);
            let held = meshes.get(mesh as usize).and_then(Held::ready);
            let traced = shader.is_some_and(|shader| shader.model)
                && held.is_some_and(|mesh| mesh.skinned.is_none());
            let sphere = sphere_of(meshes, mesh, &Mat4::from_cols_array(transform));
            sphere.filter(|_| traced).map_or(0.0, |sphere| sphere.w)
        };
        let mut stirred = 0.0f32;
        let mut moved = |moved: scene::Moved<'_>| {
            if let scene::Moved::One {
                mesh,
                shader,
                transform,
                stirs,
                ..
            } = moved
                && stirs > 0.0
            {
                stirred = stirred.max(stirs * radius(mesh, shader, transform));
            }
            casters.scene_moved(registered, moved);
        };
        let changed = self.scene.apply(&mut uploads.scene, frame, &mut moved) || changed;
        let mut settled = |mesh, shader, transform: &[f32; 16], strays| {
            if strays > 0.0 {
                stirred = stirred.max(strays * radius(mesh, shader, transform));
            }
            casters.scene_settled(registered, mesh, shader, transform);
        };
        self.scene.settle(frame, &mut settled);
        self.stirred = stirred;
        self.scene_changes += u64::from(changed);
        Ok(changed)
    }

    /// Applies one shader change: drops a removed shader, registers a new shader with its
    /// metadata (using any early pre-built pipelines, else 0 pipelines), or hot-reloads a
    /// replacement shader by rebuilding its previously-built variants in parallel.
    fn apply_shader_change(&mut self, change: shader::Change) {
        let added = match change {
            shader::Change::Added(added) => added,
            shader::Change::Removed(index) => {
                let shader = self.shaders.get_mut(index as usize);
                let shader = shader.expect("a renderer draws with the shaders of one `Shaders`");
                // The pipelines retire until the GPU is done with the frames that draw with them.
                *shader = None;
                self.changes = self.changes.wrapping_add(1);
                return;
            }
        };
        let index = added.index as usize;
        // A recompiled shader replaces one the pass has. Any other shader is its `Shaders`' next.
        let follows = if added.replacement {
            index < self.shaders.len()
        } else {
            index == self.shaders.len()
        };
        assert!(
            follows,
            "a renderer draws with the shaders of one `Shaders`"
        );
        if !added.replacement {
            let (built, pipelines) = self
                .early
                .take(&added)
                .unwrap_or((VariantMask::EMPTY, [const { None }; Variant::COUNT]));
            let gpu_shader = make_gpu_shader(added.into(), &self.device, built, pipelines);
            self.shaders.push(Some(gpu_shader));
            self.changes = self.changes.wrapping_add(1);
            return;
        }
        let old = self.shaders[index]
            .as_ref()
            .expect("its `Shaders` drops a removed shader's replacement");
        assert_eq!(
            (old.vertex_size, old.params_size),
            (added.vertex_size, added.params_size),
            "shader {:?} is replaced by one for other types; a renderer draws with the shaders \
             of one `Shaders`",
            added.name
        );
        let avail = available_mask(&added, &self.device);
        let rebuild = if old.built.is_empty() {
            VariantMask::SHADED.intersection(avail)
        } else {
            let kept = old.built.intersection(avail);
            if kept.is_empty() {
                VariantMask::SHADED.intersection(avail)
            } else {
                kept
            }
        };
        let device = &self.device;
        let built: Result<[Option<Pipeline>; Variant::COUNT]> = thread::scope(|scope| {
            let mut making: [Option<Making<'_, Pipeline>>; Variant::COUNT] =
                [const { None }; Variant::COUNT];
            for variant in rebuild.iter() {
                let added_ref = &*added;
                making[variant as usize] = Some(parallel::make(scope, move || {
                    make_variant(device, added_ref, variant)
                }));
            }
            let mut pipelines = [const { None }; Variant::COUNT];
            for (slot, task) in pipelines.iter_mut().zip(making) {
                if let Some(task) = task {
                    *slot = Some(task.made()?);
                }
            }
            Ok(pipelines)
        });
        match built {
            Ok(pipelines) => {
                let updated = make_gpu_shader(added.into(), &self.device, rebuild, pipelines);
                self.shaders[index] = Some(updated);
                self.changes = self.changes.wrapping_add(1);
            }
            Err(error) => gg_core::log_warn!(
                error,
                shader = added.name,
                "{error:#}; the shader keeps drawing as it did"
            ),
        }
    }

    /// Scans the planned frame's runs and appends every missing `(shader_index, Variant)` into
    /// `missing` (deduplicated via reusable `wanted` scratch buffer, 0 allocations in steady
    /// state).
    ///
    /// Returns whether any non-particle draw or scene run uses a meshlet-capable shader whose mesh
    /// may draw by meshlets (used to anticipate visibility-buffer pipelines on streaming frames).
    pub(crate) fn collect_needed_variants(
        &self,
        req: &VariantRequest<'_>,
        wanted: &mut Vec<VariantMask>,
        missing: &mut Vec<(usize, Variant)>,
    ) -> bool {
        wanted.clear();
        wanted.resize(self.shaders.len(), VariantMask::EMPTY);
        missing.clear();

        if req.has_canvas {
            for run in &req.canvas.runs {
                if run.particles.is_some() {
                    continue;
                }
                let s_idx = run.shader as usize;
                let Some(Some(shader)) = self.shaders.get(s_idx) else {
                    continue;
                };
                if shader.has_canvas {
                    wanted[s_idx].insert(Variant::Canvas);
                }
            }
        }

        let mut has_meshlet_runs = false;

        if req.has_draws {
            let cull_has_meshlets = req.cull.is_some_and(CullPlan::by_meshlets);
            let cull_fallback_possible = req.cull.is_none_or(|c| {
                c.by_indices()
                    || c.has_unculled()
                    || !self.streaming.is_empty()
                    || req.uploads_assets
            });
            let mesh_shaders = self.device.mesh_shaders();
            let cascade_meshlets = mesh_shaders && cull_has_meshlets;

            let mut visit_run = |mesh: u32,
                                 shader_idx: u32,
                                 is_scene: bool,
                                 routed_forward: bool| {
                let s_idx = shader_idx as usize;
                let Some(Some(shader)) = self.shaders.get(s_idx) else {
                    return;
                };
                // Removed meshes never draw. `None` (still in `data.uploads`) and `Held::Waiting`
                // may finish uploading on this frame before recording, so never skip them.
                let mesh_state = self.meshes.get(mesh as usize);
                if matches!(mesh_state, Some(Held::Removed)) {
                    return;
                }
                let mesh_is_ready_meshlets =
                    matches!(mesh_state, Some(Held::Ready(m)) if m.meshlets.is_some());
                let mesh_is_ready_no_meshlets = !req.uploads_assets
                    && matches!(mesh_state, Some(Held::Ready(m)) if m.meshlets.is_none());

                if shader.has_meshlets && !mesh_is_ready_no_meshlets && !routed_forward {
                    has_meshlet_runs = true;
                }

                let can_view_meshlets = cull_has_meshlets
                    && shader.has_meshlets
                    && shader.culled()
                    && !mesh_is_ready_no_meshlets
                    && !routed_forward;
                let guaranteed_view_meshlets =
                    can_view_meshlets && mesh_is_ready_meshlets && !cull_fallback_possible;
                let can_view_geometry = !guaranteed_view_meshlets;

                let mask = &mut wanted[s_idx];
                let mut add = |way: Way, by_meshlets: bool, biased: bool, depth_equal: bool| {
                    if let Some(v) = shader.variant_for(way, by_meshlets, biased, depth_equal) {
                        mask.insert(v);
                    }
                    if let Some(v) = shader.through_variant(way, by_meshlets, biased) {
                        mask.insert(v);
                    }
                };

                if req.visibility && can_view_meshlets {
                    add(Way::Visibility, true, false, false);
                }

                if req.shaded {
                    let way = Way::Shaded {
                        beside_visibility: req.visibility,
                        depth_prepassed: req.depth_prepassed,
                        part: Part::Whole,
                    };
                    let prepassed =
                        req.depth_prepassed && req.cull.is_some() && shader.prepass_depth();
                    let needs_equal = prepassed;
                    let needs_regular =
                        !prepassed || (!is_scene && req.cull.is_some_and(CullPlan::has_unculled));
                    if needs_regular {
                        if can_view_geometry {
                            add(way, false, req.biased, false);
                        }
                        if can_view_meshlets && !req.visibility {
                            add(way, true, req.biased, false);
                        }
                    }
                    if needs_equal {
                        if can_view_geometry {
                            add(way, false, req.biased, true);
                        }
                        if can_view_meshlets && !req.visibility {
                            add(way, true, req.biased, true);
                        }
                    }
                }

                if req.depth_first && shader.culled() && shader.prepass_depth() {
                    let way = Way::Depth {
                        beside_visibility: false,
                    };
                    if can_view_geometry {
                        add(way, false, req.biased, false);
                    }
                    if can_view_meshlets {
                        add(way, true, req.biased, false);
                    }
                }

                if req.early_depth && shader.culled() && shader.prepass_depth() && can_view_geometry
                {
                    add(
                        Way::Depth {
                            beside_visibility: true,
                        },
                        false,
                        req.biased,
                        false,
                    );
                }

                if req.early_normals && shader.culled() && shader.has_normals {
                    let way = Way::Normals {
                        beside_visibility: req.visibility,
                    };
                    if can_view_geometry {
                        add(way, false, req.biased, false);
                    }
                    if can_view_meshlets && !req.visibility {
                        add(way, true, req.biased, false);
                    }
                }

                if req.early_motion && shader.culled() && shader.has_normals {
                    let way = Way::Motion {
                        beside_visibility: req.visibility,
                    };
                    if can_view_geometry {
                        add(way, false, req.biased, false);
                    }
                    if can_view_meshlets && !req.visibility {
                        add(way, true, req.biased, false);
                    }
                }

                if (req.early_back || req.anticipate_back_faces)
                    && shader.culled()
                    && shader.prepass_depth()
                {
                    add(Way::BackFaces, false, req.biased, false);
                }

                if req.shadows && shader.writes_depth {
                    let can_cascade_meshlets = cascade_meshlets
                        && shader.has_meshlets
                        && shader.culled()
                        && !mesh_is_ready_no_meshlets
                        && !routed_forward;
                    let guaranteed_cascade_meshlets =
                        can_cascade_meshlets && mesh_is_ready_meshlets && !cull_fallback_possible;
                    if !guaranteed_cascade_meshlets {
                        add(Way::Shadows(Casting::All), false, false, false);
                    }
                    if can_cascade_meshlets {
                        add(Way::Shadows(Casting::All), true, false, false);
                    }
                }

                if req.lamps && shader.writes_depth {
                    add(Way::Shadows(Casting::All), false, false, false);
                }

                if req.passing && shader.has_passing {
                    add(Way::Passing(0), false, false, false);
                }

                if req.glass_depth && shader.has_glass_depth() {
                    add(Way::GlassDepth, false, false, false);
                }

                if req.glass_front && shader.has_glass_depth() {
                    add(Way::GlassFront, false, false, false);
                }

                if req.glass_backs && shader.has_backs {
                    add(Way::GlassBacks, false, false, false);
                    add(Way::GlassBeyond, false, false, false);
                }

                if req.lamps && req.lamps_cut && shader.writes_depth && shader.has_meshlets {
                    mask.insert(Variant::LampShadow);
                }

                // Frame-1 streaming anticipation: compile visibility and shadow variants in the
                // same thread scope while meshes stream so Frame 2 doesn't stall.
                if req.anticipate_visibility
                    && shader.has_meshlets
                    && !mesh_is_ready_no_meshlets
                    && !routed_forward
                {
                    mask.insert(Variant::Visibility);
                }
                if req.anticipate_shadows && shader.writes_depth {
                    if mesh_shaders
                        && shader.has_meshlets
                        && !mesh_is_ready_no_meshlets
                        && !routed_forward
                    {
                        mask.insert(Variant::MeshletShadow);
                    } else {
                        mask.insert(Variant::Shadow);
                    }
                }
            };

            for (i, run) in req.draws.runs.iter().enumerate() {
                if run.particles.is_some() {
                    continue;
                }
                let routed_forward = req.cull.is_some() && self.culling.run_forward(i);
                visit_run(run.mesh, run.shader, false, routed_forward);
            }
            if req.cull.is_some() {
                for (i, run) in self.scene.runs().iter().enumerate() {
                    let routed_forward = self.culling.scene_forward(i);
                    visit_run(run.mesh, run.shader, true, routed_forward);
                }
            }
        }

        for (idx, (&want, slot)) in wanted.iter().zip(&self.shaders).enumerate() {
            if let Some(shader) = slot {
                let diff = want.difference(shader.built);
                for variant in diff.iter() {
                    missing.push((idx, variant));
                }
            }
        }
        has_meshlet_runs
    }

    /// How many shaders and how many materials it was ever given, removed ones too.
    pub(crate) fn shaders_and_materials_given(&self) -> [usize; 2] {
        [self.shaders.len(), self.materials.given()]
    }

    /// The shaders it holds that a draw could take: a game's and the engine's flat ones, and the
    /// engine's model shaders that a material it holds draws by.
    ///
    /// A game's first model brings all the model shaders, of which some compile for seconds.
    pub(crate) fn shaders_in_use(&self) -> Vec<Arc<shader::Added>> {
        let takes = |added: &shader::Added| {
            let mut materials = self.materials.entries();
            !added.model || materials.any(|(_, material)| material.takes(added))
        };
        let held = self.shaders.iter().flatten().map(|shader| &shader.source);
        held.filter(|added| takes(added)).cloned().collect()
    }

    /// Borrows shader `index`'s retained [`shader::Added`] source for building a variant on a
    /// worker thread.
    pub(crate) fn shader_source(&self, index: usize) -> &shader::Added {
        self.shaders[index]
            .as_ref()
            .expect("missing variant refers to an active shader")
            .source
            .as_ref()
    }

    /// Installs a compiled `pipeline` for `(index, variant)`.
    pub(crate) fn install_variant(&mut self, index: usize, variant: Variant, pipeline: Pipeline) {
        let shader = self.shaders[index]
            .as_mut()
            .expect("missing variant refers to an active shader");
        shader.pipelines[variant as usize] = Some(pipeline);
        shader.built.insert(variant);
    }
}
