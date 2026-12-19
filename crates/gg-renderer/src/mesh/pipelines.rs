//! The pipelines each shader draws with, made as it's added or recompiled.

use std::ffi::{CStr, CString};
use std::mem;
use std::sync::Arc;
use std::thread::{self, Scope};

use gg_core::{Error, Result};
use gg_gpu::{Blend, Device, Format, GraphicsDesc, Pipeline};

use super::{DepthOnly, Drawing, GpuShader, MeshPass, Scaled, scene};
use crate::parallel::{self, Making};
use crate::{Shaders, Uploads, shader, shadow};

/// A shader's geometry for its pipelines.
///
/// It holds the shader's module (`name`), its cut-out shadows' module
/// ([`shader::Added::shadow`]), a model shader's normals module ([`shader::Meshlets`]), glass's
/// module of what passes through ([`shader::Added::through`]), the back faces' module of glass
/// that bends light ([`shader::Added::backs`]), and glass's module of what it lets through of the
/// shadows' light ([`shader::Added::passing`]). It also holds its geometry's entry point in each
/// module, or in `mesh`, a separate mesh-shader module ([`GraphicsDesc::mesh`]).
struct Geometry<'a> {
    name: &'a str,
    spirv: &'a [u8],
    shadow: Option<&'a [u8]>,
    normals: Option<&'a [u8]>,
    through: Option<&'a [u8]>,
    backs: Option<&'a [u8]>,
    passing: Option<&'a [u8]>,
    entry: &'a CStr,
    mesh: Option<&'a [u8]>,
}

/// The constants that specialize a model shader to scale its derivatives: `SCALED`, constant 0, as
/// true (shaders/shading.slang).
const SCALED: [u32; 1] = [1];

impl Geometry<'_> {
    /// Makes its pipeline into the game's view, with `fragment_main`.
    ///
    /// The pipeline blends by `blend`, and writes IDs if `ids` ([`shader::Added::ids`]). If it
    /// writes depth, this also makes its depth-only pipelines, by its geometry, and by
    /// `shadow_main` if its shadows are cut out. If it writes depth, this also makes its normals
    /// and motion pipelines by `normal_main` and `motion_main`, if it has their module. With a
    /// module of what passes through, it
    /// also makes the pipeline that multiplies the view's colors by that first. With a module of
    /// back faces, its pipeline writes depth too, as glass that bends light does, and this makes
    /// the pipeline drawing its solids' back faces. With either, as glass has, this also makes the
    /// pipeline drawing its depth alone, by its geometry. With a module of what passes of the
    /// shadows' light, this makes the pipeline drawing that into their maps of it. If `scaled`, it
    /// also makes
    /// those that sample the view's textures again, specialized to scale their derivatives
    /// ([`Scaled`]).
    fn pipelines(
        &self,
        device: &Arc<Device>,
        blend: Blend,
        ids: bool,
        scaled: bool,
    ) -> Result<Drawing> {
        let writes_depth = shader::writes_depth(blend);
        // Glass that bends light writes depth while it blends, so only the nearest shows.
        let shaded_depth = writes_depth || self.backs.is_some();
        let glass = self.through.is_some() || self.backs.is_some();
        let shaded = |name: &str, constants: &[u32]| {
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name,
                    spirv: self.spirv,
                    vertex: self.entry,
                    mesh: self.mesh,
                    fragment: Some(c"fragment_main"),
                    format: Format::HDR.with_ids().with_motion().with_depth(),
                    blend,
                    depth_write: shaded_depth,
                    ids_write: ids,
                    depth_bias: 0.0,
                    depth_clamp: false,
                    constants,
                },
            )
        };
        // What's opaque casts shadows by its own geometry. It also draws depth that way for the
        // view's ambient occlusion.
        let depth_only = |name: &str, shadow: bool, constants: &[u32]| {
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name,
                    spirv: self.shadow.unwrap_or(self.spirv),
                    vertex: self.entry,
                    mesh: self.mesh,
                    fragment: self.shadow.map(|_| c"shadow_main"),
                    format: Format::DEPTH,
                    blend: Blend::Opaque,
                    depth_write: true,
                    ids_write: false,
                    depth_bias: if shadow { shadow::DEPTH_BIAS } else { 0.0 },
                    depth_clamp: shadow,
                    constants,
                },
            )
        };
        // Normals and motion go into HDR and motion images. They test against the depth-only depth
        // without writing it, so only what's nearest there draws.
        let normals = |name: &str, spirv, constants: &[u32]| {
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name,
                    spirv,
                    vertex: self.entry,
                    mesh: self.mesh,
                    fragment: Some(c"normal_main"),
                    format: Format::HDR.with_motion().with_depth(),
                    blend: Blend::Opaque,
                    depth_write: false,
                    ids_write: false,
                    depth_bias: 0.0,
                    depth_clamp: false,
                    constants,
                },
            )
        };
        // Motion alone goes into a motion image, testing against the depth-only depth without
        // writing it, when ambient occlusion runs without reflections.
        let motion = |name: &str, spirv, constants: &[u32]| {
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name,
                    spirv,
                    vertex: self.entry,
                    mesh: self.mesh,
                    fragment: Some(c"motion_main"),
                    format: Format::MOTION.with_depth(),
                    blend: Blend::Opaque,
                    depth_write: false,
                    ids_write: false,
                    depth_bias: 0.0,
                    depth_clamp: false,
                    constants,
                },
            )
        };
        // The back faces of solids' glass that bends light, by `back_main`: their normals, where
        // nearest in a depth of their own.
        let backs = |name: &str, spirv| {
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name,
                    spirv,
                    vertex: self.entry,
                    mesh: self.mesh,
                    fragment: Some(c"back_main"),
                    format: Format::HDR.with_depth(),
                    blend: Blend::Opaque,
                    depth_write: true,
                    ids_write: false,
                    depth_bias: 0.0,
                    depth_clamp: false,
                    constants: &[],
                },
            )
        };
        // What passes of the shadows' light, by `passing_main`: its optical depth summed in a
        // cascade's map of it, the nearest depth in alpha. It draws without depth, and both sides
        // of each triangle, a solid's far faces too.
        let passing = |name: &str, spirv| {
            Pipeline::graphics(
                device,
                &GraphicsDesc {
                    name,
                    spirv,
                    vertex: self.entry,
                    mesh: self.mesh,
                    fragment: Some(c"passing_main"),
                    format: Format::HDR,
                    blend: Blend::Summed,
                    depth_write: false,
                    ids_write: false,
                    depth_bias: 0.0,
                    depth_clamp: false,
                    constants: &[],
                },
            )
        };
        // What passes through, by `through_main`. It writes no IDs, depth or motion.
        let through = |name: &str, spirv, constants: &[u32]| {
            let format = Format::HDR.with_ids().with_motion().with_depth();
            let desc = GraphicsDesc::new(name, spirv, c"through_main", format, Blend::Multiply);
            let desc = GraphicsDesc {
                vertex: self.entry,
                mesh: self.mesh,
                constants,
                ..desc
            };
            Pipeline::graphics(device, &desc)
        };
        let name = self.name;
        // Only what writes depth draws its normals.
        let normals_spirv = self.normals.filter(|_| writes_depth);
        // Each on a thread of its own, because a driver compiles a pipeline's shaders as it's made.
        thread::scope(|scope| {
            let (shaded, depth_only, normals, motion, through) =
                (&shaded, &depth_only, &normals, &motion, &through);
            let (backs, cast) = (&backs, &passing);
            let pipeline = parallel::make(scope, move || shaded(name, &[]));
            let back_faces = (self.backs)
                .map(|spirv| parallel::make(scope, move || backs(&format!("{name} backs"), spirv)));
            let casting = (self.passing).map(|spirv| {
                parallel::make(scope, move || cast(&format!("{name} passing"), spirv))
            });
            let passing = (self.through).map(|spirv| {
                parallel::make(scope, move || {
                    through(&format!("{name} through"), spirv, &[])
                })
            });
            // Glass's depth draws as an opaque shader's does, without a module of cut-out shadows.
            let glass_depth = glass.then(|| {
                parallel::make(scope, move || {
                    depth_only(&format!("{name} glass depth"), false, &[])
                })
            });
            let depth = writes_depth.then(|| {
                let (shadow, view) = (format!("{name} shadow"), format!("{name} depth"));
                // One after the other: they share shaders, and the second finds them compiled.
                let both = move || {
                    Ok((
                        depth_only(&shadow, true, &[])?,
                        depth_only(&view, false, &[])?,
                    ))
                };
                let normals = normals_spirv.map(|spirv| {
                    parallel::make(scope, move || {
                        normals(&format!("{name} normals"), spirv, &[])
                    })
                });
                let motion = normals_spirv.map(|spirv| {
                    parallel::make(scope, move || motion(&format!("{name} motion"), spirv, &[]))
                });
                (parallel::make(scope, both), normals, motion)
            });
            // Depth and motion sample the view's textures only for masked shaders (`self.shadow`),
            // and shadow maps have their own pixels.
            let scaled = scaled.then(|| {
                let made =
                    parallel::make(scope, move || shaded(&format!("{name} scaled"), &SCALED));
                let depth = (writes_depth && self.shadow.is_some()).then(|| {
                    parallel::make(scope, move || {
                        depth_only(&format!("{name} depth scaled"), false, &SCALED)
                    })
                });
                let normals = normals_spirv.map(|spirv| {
                    parallel::make(scope, move || {
                        normals(&format!("{name} normals scaled"), spirv, &SCALED)
                    })
                });
                let motion = normals_spirv
                    .filter(|_| self.shadow.is_some())
                    .map(|spirv| {
                        parallel::make(scope, move || {
                            motion(&format!("{name} motion scaled"), spirv, &SCALED)
                        })
                    });
                let passing = (self.through).map(|spirv| {
                    parallel::make(scope, move || {
                        through(&format!("{name} through scaled"), spirv, &SCALED)
                    })
                });
                (made, depth, normals, motion, passing)
            });
            let shaded = pipeline.made()?;
            let through = passing.map(Making::made).transpose()?;
            let backs = back_faces.map(Making::made).transpose()?;
            let passing = casting.map(Making::made).transpose()?;
            let glass_depth = glass_depth.map(Making::made).transpose()?;
            let depth_only = depth.map(|(both, normals, motion)| {
                let (shadow, view) = both.made()?;
                let normals = normals.map(Making::made).transpose()?;
                let motion = motion.map(Making::made).transpose()?;
                Ok::<_, Error>(DepthOnly {
                    shadow,
                    view,
                    normals,
                    motion,
                })
            });
            let scaled = scaled.map(|(made, depth, normals, motion, passing)| {
                Ok::<_, Error>(Scaled {
                    shaded: made.made()?,
                    depth: depth.map(Making::made).transpose()?,
                    normals: normals.map(Making::made).transpose()?,
                    motion: motion.map(Making::made).transpose()?,
                    through: passing.map(Making::made).transpose()?,
                })
            });
            Ok(Drawing {
                shaded,
                depth_only: depth_only.transpose()?,
                through,
                backs,
                passing,
                glass_depth,
                scaled: scaled.transpose()?,
            })
        })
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

/// The pipelines of the engine's shaders made as the renderer starts, until a frame brings each
/// shader.
pub(super) struct Early(Vec<(shader::Added, Made)>);

impl Early {
    /// Makes the pipelines of the sprite shader, which every `Shaders` has, and of the engine's
    /// shaders `names` names ([`Settings::shaders`](crate::Settings::shaders)).
    pub(super) fn new(device: &Arc<Device>, names: &[&str]) -> Result<Self> {
        let mut shaders = Shaders::default();
        for name in names {
            (shaders.add_engine(name)).expect("the engine has the shader");
        }
        let added: Vec<_> = (shaders.changes.into_iter())
            .filter_map(|change| match change {
                shader::Change::Added(added) => Some(*added),
                shader::Change::Removed(_) => None,
            })
            .collect();
        let made: Result<Vec<_>> = thread::scope(|scope| {
            let making = added.iter().map(|added| making(scope, device, added));
            let making: Vec<_> = making.collect();
            making.into_iter().map(Making::made).collect()
        });
        Ok(Self(added.into_iter().zip(made?).collect()))
    }

    /// Takes the pipelines made for `added`, if any were: of a shader of its name and code.
    fn take(&mut self, added: &shader::Added) -> Option<Made> {
        let same = |early: &shader::Added| {
            (&early.name, &early.spirv, early.blend) == (&added.name, &added.spirv, added.blend)
        };
        let at = self.0.iter().position(|(early, _)| same(early))?;
        Some(self.0.swap_remove(at).1)
    }
}

/// A shader's pipelines.
struct Made {
    /// Its geometry's.
    view: Drawing,
    canvas: Option<Pipeline>,
    /// Its meshlets', likewise, and its visibility buffer's. A shader without meshlets has neither.
    meshlets: Option<Drawing>,
    visibility: Option<Pipeline>,
}

/// Starts making `added`'s pipelines on `scope`'s threads, each group on a thread of its own.
///
/// A model shader on a device whose anisotropic samplers ignore a level's bias gets its
/// [`Scaled`] pipelines too.
fn making<'scope>(
    scope: &'scope Scope<'scope, '_>,
    device: &'scope Arc<Device>,
    added: &'scope shader::Added,
) -> Making<'scope, Made> {
    let normals = (added.meshlets.as_deref()).map(|meshlets| meshlets.normals.as_slice());
    let scaled = added.scales && device.ignores_anisotropic_bias();
    let view = parallel::make(scope, move || {
        let geometry = Geometry {
            name: &added.name,
            spirv: &added.spirv,
            shadow: added.shadow.as_deref(),
            normals,
            through: added.through.as_deref(),
            backs: added.backs.as_deref(),
            passing: added.passing.as_deref(),
            entry: c"vertex_main",
            mesh: None,
        };
        geometry.pipelines(device, added.blend, added.ids, scaled)
    });
    let canvas = (added.canvas.as_deref())
        .map(|spirv| parallel::make(scope, move || canvas_pipeline(device, added, spirv)));
    // A model shader's meshlets, through the device's mesh shaders if it has them, with the
    // shader's own fragment shaders.
    let meshlets = (added.meshlets.as_deref()).map(|meshlets| {
        parallel::make(scope, move || {
            let name = format!("{} meshlets", added.name);
            let geometry = if device.mesh_shaders() {
                Geometry {
                    name: &name,
                    spirv: &added.spirv,
                    shadow: added.shadow.as_deref(),
                    normals,
                    through: None,
                    backs: None,
                    passing: None,
                    entry: c"mesh_main",
                    mesh: Some(&meshlets.mesh),
                }
            } else {
                Geometry {
                    name: &name,
                    spirv: &meshlets.vertices,
                    shadow: meshlets.vertices_shadow.as_deref(),
                    normals: Some(&meshlets.vertices_normals),
                    through: None,
                    backs: None,
                    passing: None,
                    entry: c"meshlet_vertex_main",
                    mesh: None,
                }
            };
            geometry.pipelines(device, added.blend, added.ids, scaled)
        })
    });
    // And into the visibility buffer.
    let visibility = (added.meshlets.as_deref()).map(|meshlets| {
        parallel::make(scope, move || {
            visibility_pipeline(device, &added.name, meshlets)
        })
    });
    parallel::make(scope, move || {
        Ok(Made {
            view: view.made()?,
            canvas: canvas.map(Making::made).transpose()?,
            meshlets: meshlets.map(Making::made).transpose()?,
            visibility: visibility.map(Making::made).transpose()?,
        })
    })
}

impl MeshPass {
    /// Makes the pipelines of `uploads`' shaders, taking them, and drops those of removed shaders.
    ///
    /// A recompiled shader's new pipeline replaces the old one, which retires until the GPU is done
    /// with it. If the new one can't be made, it warns and keeps the old one. A removed shader
    /// stays removed. Then it takes the scene's changes as frame `frame`'s, the next to begin,
    /// noting the instances that came, went or moved, and those that came to hold still
    /// ([`MeshPass::casters_moved`]). Returns whether any of that changes what's drawn.
    ///
    /// # Panics
    ///
    /// - If they come from another `Shaders` than earlier ones.
    pub(crate) fn add_shaders(&mut self, uploads: &mut Uploads, frame: u64) -> Result<bool> {
        let _zone = gg_core::zone!();
        let changed = !uploads.shaders.is_empty();
        // Threads start only for shaders to add, because starting a scope allocates, and frames
        // don't.
        if !uploads.shaders.is_empty() {
            let changes = mem::take(&mut uploads.shaders);
            let device = self.device.clone();
            // Every added shader's pipelines on threads of their own, except those made at the
            // start, then each change in turn.
            thread::scope(|scope| {
                let making: Vec<_> = (changes.iter())
                    .map(|change| match change {
                        shader::Change::Added(added) => {
                            let early = self.early.take(added);
                            Some(early.ok_or_else(|| making(scope, &device, added)))
                        }
                        shader::Change::Removed(_) => None,
                    })
                    .collect();
                for (change, making) in changes.iter().zip(making) {
                    self.add_shader(change, making.map(|early| early.or_else(Making::made)))?;
                }
                Ok::<_, Error>(())
            })?;
        }
        let (registered, casters) = ((&*self.meshes, &*self.shaders), &mut self.casters);
        let mut moved = |moved: scene::Moved<'_>| casters.scene_moved(registered, moved);
        let changed = self.scene.apply(&mut uploads.scene, frame, &mut moved) || changed;
        let mut settled = |mesh, shader, transform: &[f32; 16]| {
            casters.scene_settled(registered, mesh, shader, transform);
        };
        self.scene.settle(frame, &mut settled);
        self.scene_changes += u64::from(changed);
        Ok(changed)
    }

    /// Takes `change`: drops a removed shader's pipelines, or takes an added one's, `made` or not.
    ///
    /// # Panics
    ///
    /// - Like [`MeshPass::add_shaders`].
    /// - If an added shader has nothing `made`.
    fn add_shader(&mut self, change: &shader::Change, made: Option<Result<Made>>) -> Result<()> {
        let added = match change {
            shader::Change::Added(added) => added,
            shader::Change::Removed(index) => {
                let shader = self.shaders.get_mut(*index as usize);
                let shader = shader.expect("a renderer draws with the shaders of one `Shaders`");
                // The pipeline retires until the GPU is done with the frames that draw with it.
                *shader = None;
                self.changes = self.changes.wrapping_add(1);
                return Ok(());
            }
        };
        let made = made.expect("an added shader's pipelines are made");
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
        // Draws' sizes are checked against it, so a replacement keeps its own types. That holds
        // because only the `Shaders` that added it replaces it.
        if let Some(Some(old)) = self.shaders.get(index) {
            assert_eq!(
                (old.vertex_size, old.params_size),
                (added.vertex_size, added.params_size),
                "shader {:?} is replaced by one for other types; a renderer draws with the shaders \
                 of one `Shaders`",
                added.name
            );
        }
        let writes_depth = shader::writes_depth(added.blend);
        match self.shaders.get_mut(index) {
            Some(Some(old)) => match made {
                Ok(made) => {
                    old.geometry = made.view;
                    old.canvas = made.canvas;
                    (old.meshlets, old.visibility) = (made.meshlets, made.visibility);
                    old.writes_depth = writes_depth;
                    old.splits = added.splits;
                    self.changes = self.changes.wrapping_add(1);
                }
                Err(error) => gg_core::log_warn!(
                    error,
                    shader = added.name,
                    "{error:#}; the shader keeps drawing as it did"
                ),
            },
            Some(None) => unreachable!("its `Shaders` drops a removed shader's replacement"),
            None => {
                let Made {
                    view,
                    canvas,
                    meshlets,
                    visibility,
                } = made?;
                self.shaders.push(Some(GpuShader {
                    geometry: view,
                    canvas,
                    meshlets,
                    visibility,
                    // A name with a nul is labeled up to it.
                    label: CString::new(added.name.split('\0').next().unwrap_or_default())
                        .expect("cut at its first nul"),
                    vertex_size: added.vertex_size,
                    params_size: added.params_size,
                    writes_depth,
                    splits: added.splits,
                    model: added.model,
                    masked: added.meshlets.is_some() && added.shadow.is_some(),
                }));
                self.changes = self.changes.wrapping_add(1);
            }
        }
        Ok(())
    }
}
