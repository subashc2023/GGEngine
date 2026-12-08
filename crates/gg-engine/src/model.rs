//! Models: glTF files' scenes.
//!
//! A context adds a model's meshes and textures once. A world spawns the model's nodes under each
//! entity whose [`ModelRoot`] names the model, as often as it likes. Development builds read a
//! model again as its file changes, and replace its meshes and textures under the same handles.

use std::iter;
use std::path::Path;
use std::sync::Arc;

use gg_core::math::{DVec3, Mat4, Vec2, Vec3, Vec4};
use gg_core::{Error, Result};
use gg_renderer::{
    AlphaMode, Map, Material, MaterialId, Materials, Mesh, MeshDraw, Meshes, Mipmaps, ModelMesh,
    ModelVertex, PackedVertex, Sampled, Shaders, SkinVertex, Texels, Texture, Textures,
    add_map_mipmaps, widen_by_normals,
};

use crate::animation::{Clip, Skin};
use crate::gltf::{self, Imported, Part, Primitive, Slot};
use crate::image::{Format, Image};
use crate::loader::Loader;
use crate::{Component, Entity, Reflect, Transform, World};

/// A model added by [`Context::add_model`](crate::Context::add_model) or loaded from text.
///
/// It holds the model's index among its context's models. A [`ModelRoot`] holds it. Scenes,
/// recordings, snapshots and the tool API name it like a texture: by asset ID, else by path.
/// [`spawn`](Self::spawn) places it in a world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Model(u32);

impl Model {
    /// The model that's `index`th among its context's.
    pub(crate) fn new(index: usize) -> Self {
        Self(u32::try_from(index).expect("fewer than 2^32 models"))
    }

    /// Its index among its context's models.
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }

    /// Spawns an entity at `at` with a [`ModelRoot`] of the model, and returns it.
    ///
    /// The model's nodes are spawned under the entity (see `ModelRoot`). The entity's ID is drawn
    /// from the world's stream, and its nodes' IDs are mixed from it. So a world seeded alike
    /// spawns the model alike.
    ///
    /// # Panics
    ///
    /// - If `world` doesn't share the assets of the context that added the model. A world a layer
    ///   makes doesn't share them until it's the context's.
    pub fn spawn(self, world: &mut World, at: Transform) -> Entity {
        world.spawn_model(self, at)
    }
}

/// The entity a model's nodes are spawned under.
///
/// The world spawns the nodes with the entity ([`Model::spawn`], a loaded scene, a tool's create).
/// It spawns them again when the entity is given another model, and removes them with the entity.
///
/// Each node of the default scene is an entity under the root. Each has its transform in its
/// parent's space, a [`ModelNode`] and its glTF node's name ([`World::name`]). A node with a mesh
/// draws it. A mesh of several primitives draws as a child per primitive, because an entity draws
/// one.
///
/// The nodes are the model's:
///
/// - Scenes don't save them, and tools don't change them.
/// - A pick in the view gives the root or a node within it (`pick`'s `within`).
/// - Code may change them as the game runs, and snapshots keep them, until the model's nodes
///   change.
/// - When the file changes in a development run serving the tool API (neither recorded nor
///   lockstep), nodes still the model's keep what code gave them and take what changed of the
///   model's. The rest come and go.
///
/// The world keeps this component, like [`Parent`](crate::Parent). Code reads it but can't change
/// it, because the nodes would then be another model's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Reflect)]
pub struct ModelRoot(pub Model);

// Not `Writable`: only the world changes it, and the world spawns its nodes when it does.
impl Component for ModelRoot {}

/// Which part of its root's model this entity is: a node or a primitive of a node's mesh.
///
/// The index is in the model's node order, where each node comes after its parent. The world keeps
/// this component. Tools change no entity that has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Reflect)]
pub struct ModelNode(pub u32);

// Not `Writable`: only the world changes it.
impl Component for ModelNode {}

/// What a model's root spawns under it, as [`Assets`](crate::assets::Assets) keeps it for the
/// worlds.
///
/// - The scene's nodes, plus a part per primitive of a mesh with several, in pre-order.
/// - Each primitive's draw, with its material.
/// - Each primitive's surface, which physics collides with
///   ([`MeshCollider3D`](crate::MeshCollider3D)). Every copy shares it, so physics tells a model
///   read again from the one it made a collider of.
/// - The skins that move skinned parts' vertices.
/// - The clips an [`AnimationPlayer`](crate::AnimationPlayer) plays. They're shared so ticks
///   needn't copy them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Nodes {
    pub(crate) parts: Vec<Part>,
    pub(crate) draws: Vec<MeshDraw>,
    pub(crate) surfaces: Arc<Vec<Surface>>,
    pub(crate) skins: Arc<Vec<Skin>>,
    pub(crate) clips: Arc<Vec<Clip>>,
}

/// A primitive's triangles as physics collides with them: level 0's, which is its whole mesh.
///
/// Positions are packed and unpacked like the renderer's. So a run from glTF and a run from its
/// package (optimized by the cooker) give physics the same surface.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Surface {
    offset: Vec3,
    step: f32,
    positions: Vec<[u16; 3]>,
    /// Indices into `positions`, three for each triangle.
    indices: Vec<u32>,
}

impl Surface {
    /// The surface of `mesh`. The mesh holds together, as the renderer checks.
    fn of(mesh: &ModelMesh) -> Self {
        let whole = mesh.lods.levels.first().map_or(0..0, |level| {
            level.start as usize..(level.start + level.count) as usize
        });
        Self {
            offset: mesh.packing.offset,
            step: mesh.packing.step,
            positions: mesh.vertices.iter().map(|vertex| vertex.position).collect(),
            indices: mesh.indices[whole].to_vec(),
        }
    }

    /// Where vertex `index` is, as [`ModelMesh::positions`] unpacks it.
    fn position(&self, index: u32) -> Vec3 {
        let packed = self.positions[index as usize];
        self.offset + Vec3::from_array(packed.map(f32::from)) * self.step
    }
}

impl Nodes {
    /// The most triangles [`triangles`](Self::triangles) gives, counted without making them.
    pub(crate) fn triangle_count(&self) -> usize {
        let primitives = self.parts.iter().filter_map(|part| part.primitive);
        let surfaces = primitives.filter_map(|primitive| self.surfaces.get(primitive));
        surfaces.map(|surface| surface.indices.len() / 3).sum()
    }

    /// The model's triangles in its own space, as physics collides with them.
    ///
    /// They are each primitive's surface, where its part puts it. Triangles covering nothing
    /// (corners not three apart) or repeating another are left out. Each triangle starts at its
    /// least corner by coordinate bits, and keeps its winding. Triangles and vertices are ordered
    /// by bits, none twice. So they depend only on where they are, not on their mesh's order,
    /// which the cooker changes.
    pub(crate) fn triangles(&self) -> (Vec<Vec3>, Vec<[u32; 3]>) {
        let mut placed: Vec<Mat4> = Vec::with_capacity(self.parts.len());
        let mut corners: Vec<[Vec3; 3]> = Vec::new();
        for part in &self.parts {
            // A model's parts are near its root, where `f32` holds.
            let own = part.transform.matrix_from(DVec3::ZERO);
            let matrix = part.parent.map_or(own, |parent| placed[parent] * own);
            placed.push(matrix);
            let surface = part
                .primitive
                .and_then(|primitive| self.surfaces.get(primitive));
            let Some(surface) = surface else {
                continue;
            };
            let at = |index: u32| matrix.transform_point3(surface.position(index));
            for &triangle in surface.indices.as_chunks::<3>().0 {
                corners.push(triangle.map(at));
            }
        }
        canonical(corners)
    }
}

/// `corners` as [`Nodes::triangles`] gives them.
///
/// Each corner goes by its coordinates' bits, packed once into one number so a comparison costs a
/// word. Sponza's 262,267 triangles took 9.6 s in a debug build at Play's first tick with bits
/// remade per comparison, and 1.1 s with them packed. Vertices are found first, so triangles order
/// by vertex index. Vertex index follows bits.
fn canonical(corners: Vec<[Vec3; 3]>) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let key = |point: Vec3| {
        let [x, y, z] = point.to_array().map(|at| u128::from(at.to_bits()));
        x << 64 | y << 32 | z
    };
    let mut keyed: Vec<[u128; 3]> = corners.iter().map(|triangle| triangle.map(key)).collect();
    keyed.retain(|&[a, b, c]| a != b && b != c && c != a);
    let mut keys: Vec<u128> = keyed.iter().flatten().copied().collect();
    keys.sort_unstable();
    keys.dedup();
    let index = |key: u128| {
        let found = keys.binary_search(&key);
        u32::try_from(found.expect("each corner among the vertices")).expect("fewer than 2^32")
    };
    let mut indices: Vec<[u32; 3]> = keyed
        .iter()
        .map(|triangle| {
            let mut triangle = triangle.map(index);
            let least = (0..3).min_by_key(|&corner| triangle[corner]);
            triangle.rotate_left(least.expect("three corners"));
            triangle
        })
        .collect();
    indices.sort_unstable();
    indices.dedup();
    let unpack = |key: u128| {
        let [x, y, z] = [64, 32, 0].map(|shift| f32::from_bits((key >> shift) as u32));
        Vec3::new(x, y, z)
    };
    (keys.into_iter().map(unpack).collect(), indices)
}

/// What a model is made of on the renderer.
///
/// A reload replaces it under the same handles, and a removal removes it. It holds:
///
/// - each primitive's mesh and material;
/// - each image's texture and the texels its levels are made from (what it holds);
/// - the counts of primitives and images now. A reload that drops some keeps their meshes,
///   materials and textures for a later reload to give back;
/// - each skinned primitive's mesh, which skinned parts draw copies of;
/// - in development builds, each material as read, for a reload to compare with.
#[derive(Clone, Debug, Default)]
pub(crate) struct Made {
    pub(crate) meshes: Vec<Mesh<PackedVertex>>,
    /// By primitive: its mesh, if it's skinned.
    pub(crate) skinned: Vec<Option<Arc<ModelMesh>>>,
    pub(crate) materials: Vec<MaterialId>,
    pub(crate) images: Vec<(Texture, Texels)>,
    counts: (usize, usize),
    #[cfg(feature = "dev")]
    read: Vec<gltf::Material>,
}

/// The renderer's stores a model adds to, and replaces in when read again.
pub(crate) struct Stores<'a> {
    pub(crate) meshes: &'a mut Meshes,
    pub(crate) shaders: &'a mut Shaders,
    pub(crate) textures: &'a mut Textures,
    pub(crate) materials: &'a mut Materials,
}

/// Adds what model `name` (`imported`, from `path`) draws to `stores`.
///
/// - Images become textures through `loader`, with mip levels per [`texels`]. A metallic-roughness
///   map's levels are widened by its normal map's spread ([`spread_source`]).
/// - Then each primitive's mesh and material are added, drawn through the model shader. The shader
///   is added for every alpha mode, so a later material change adds none.
///
/// Gives what the model's root spawns and what the model is made of.
///
/// Fails, adding nothing, with `renderer.too_many_textures` if the textures lack room for its
/// images, and like [`model_meshes`]. An image whose pixels don't decode warns as the loader
/// decodes it, and its texture keeps its stand-in.
pub(crate) fn add(
    name: &str,
    path: &Path,
    imported: Imported,
    stores: Stores<'_>,
    loader: &mut Loader,
) -> Result<(Nodes, Made)> {
    let Imported {
        parts,
        primitives,
        images,
        skins,
        clips,
        ..
    } = imported;
    let Stores {
        meshes,
        shaders,
        textures,
        materials,
    } = stores;
    // Checked first, so a model adds all of itself or nothing; nothing else can fail.
    room(name, images.len(), textures)?;
    let packed = model_meshes(name, &primitives)?;
    let surfaces = Arc::new(packed.iter().map(|(_, mesh)| Surface::of(mesh)).collect());
    let skinned = skinned(&packed);
    shaders.add_model_shaders();
    // Each metallic-roughness map's normal map, read only as far as its header. It widens the
    // metallic-roughness map's levels.
    let normals: Vec<_> = (0..images.len())
        .map(|i| spread_source(&primitives, i).map(|(at, scale)| (images[at].clone(), scale)))
        .collect();
    let images: Vec<_> = (images.into_iter().zip(normals).enumerate())
        .map(|(i, (image, normals))| {
            let texels = texels(&primitives, i);
            let name = format!("{name} image {i}");
            let added = loader.load_paired(textures, &name, path, image, texels, normals);
            let texture = added.expect("an image read fits a texture, and there's room for it");
            (texture, texels)
        })
        .collect();
    let meshes: Vec<_> = (packed.into_iter())
        .map(|(name, mesh)| {
            let mesh = meshes.add_model(&name, &mesh);
            mesh.expect("a mesh checked as the renderer checks it")
        })
        .collect();
    let added = (primitives.iter())
        .map(|primitive| materials.add(&material(&primitive.material, &images)))
        .collect();
    let made = Made {
        counts: (meshes.len(), images.len()),
        meshes,
        skinned,
        materials: added,
        images,
        #[cfg(feature = "dev")]
        read: primitives
            .iter()
            .map(|primitive| primitive.material)
            .collect(),
    };
    let draws = draws(&made, materials, shaders);
    let nodes = Nodes {
        parts,
        draws,
        surfaces,
        skins: Arc::new(skins),
        clips: Arc::new(clips),
    };
    Ok((nodes, made))
}

fn skinned(packed: &[(String, ModelMesh)]) -> Vec<Option<Arc<ModelMesh>>> {
    (packed.iter())
        .map(|(_, mesh)| (!mesh.skin.is_empty()).then(|| Arc::new(mesh.clone())))
        .collect()
}

/// What [`reload`] gives: what the root spawns, what changed, and the textures of images added,
/// with their places.
#[cfg(feature = "dev")]
pub(crate) type Reread = (Nodes, Vec<&'static str>, Vec<(usize, Texture)>);

/// Puts what `imported` (model `name` read again) draws in place of what `made` drew.
///
/// It replaces each primitive's vertices and indices, and each image with its mip levels, under the
/// same handles. Entities drawing the model draw the new one once frames have streamed it.
///
/// If `whole`, the model takes all of it:
///
/// - Primitives and images past those it had are added, or take back the meshes, materials and
///   textures of their places. Dropped ones keep theirs, unused, for a return.
/// - Its materials take what they're read as.
/// - It gives what its root spawns now: nodes, and draws with materials. It adds no shader, because
///   [`add`] added them all.
///
/// Otherwise it takes only the meshes and images. It gives back `was`, what its root spawned, which
/// its nodes keep, and keeps materials as they were.
///
/// It also gives what changed, as "nodes" and "materials" (compared as read), and the textures of
/// images added, with their places in the model.
///
/// Fails, replacing nothing, with:
///
/// - `asset.model_changed`, unless `whole`, for other numbers of primitives or images, because a
///   model's handles don't hold them;
/// - `asset.model_changed`, either way, if an image holds other than it held, such as colors where
///   it held a normal map. Its texture keeps what it held;
/// - `renderer.too_many_textures` if the textures lack room for the images added;
/// - what [`model_meshes`] fails with.
#[cfg(feature = "dev")]
pub(crate) fn reload(
    name: &str,
    imported: Imported,
    made: &mut Made,
    was: &Nodes,
    whole: bool,
    stores: Stores<'_>,
) -> Result<Reread> {
    let Imported {
        parts,
        primitives,
        images,
        skins,
        clips,
        ..
    } = imported;
    let Stores {
        meshes,
        shaders,
        textures,
        materials,
    } = stores;
    let counts = (primitives.len(), images.len());
    let had = made.counts;
    if counts != had && !whole {
        let count = |n: usize, what: &str| match n {
            1 => format!("1 {what}"),
            _ => format!("{n} {what}s"),
        };
        let message = format!(
            "model {name:?} has {} and {}, where it had {} and {}, which a run that's recorded or \
             in a lockstep session takes only as it starts",
            count(counts.0, "primitive"),
            count(counts.1, "image"),
            count(had.0, "primitive"),
            count(had.1, "image"),
        );
        return Err(Error::new("asset.model_changed", message));
    }
    // A texture keeps what it holds. So an image holding something else now (colors where it held
    // a normal map) takes a texture of its own when the file is read afresh.
    let held = |texels| match texels {
        Texels::Map(map) => Some(map),
        _ => None,
    };
    let unlike = (made.images.iter().enumerate())
        .take(images.len())
        .find(|&(i, &(_, was))| held(was) != held(texels(&primitives, i)));
    if let Some((i, &(_, was))) = unlike {
        let now = held(texels(&primitives, i));
        let message = format!(
            "model {name:?}'s image {i} holds {} where it held {}, which its texture keeps: the \
             model takes it as the run starts again",
            gltf::holds(now),
            gltf::holds(held(was))
        );
        return Err(Error::new("asset.model_changed", message));
    }
    room(name, counts.1.saturating_sub(made.images.len()), textures)?;
    // Each mesh has one level, because a development run reads it again from files.
    let packed = model_meshes(name, &primitives)?;
    let surfaces = Arc::new(packed.iter().map(|(_, mesh)| Surface::of(mesh)).collect());
    let skinned = skinned(&packed);
    let read = primitives.iter().map(|primitive| primitive.material);
    let changed = [
        (parts != was.parts, "nodes"),
        (!read.eq(made.read.iter().copied()), "materials"),
    ];
    let changed = changed.into_iter().filter(|&(changed, _)| changed);
    let changed = changed.map(|(_, what)| what).collect();
    let mut added = Vec::new();
    // Made before any image's pixels are taken, because a metallic-roughness map's levels need its
    // normal map's pixels.
    let widened: Vec<_> = (0..images.len())
        .map(|i| widened_levels(&primitives, &images, i))
        .collect();
    for ((i, image), widened) in images.into_iter().enumerate().zip(widened) {
        let name = format!("{name} image {i}");
        let made_from = texels(&primitives, i);
        let (pixels, texels) = match widened {
            Some(levels) => (levels, made_from.with_levels()),
            None => {
                let texels = image.texels(made_from);
                (image.pixels, texels)
            }
        };
        match made.images.get_mut(i) {
            Some((texture, was)) => {
                let replaced = textures.replace(&name, *texture, image.size, pixels, texels);
                replaced.expect("a decoded image fits a texture of what it held");
                *was = made_from;
            }
            None => {
                let texture = textures.add(&name, image.size, pixels, texels);
                let texture = texture.expect("a decoded image fits a texture, and there's room");
                made.images.push((texture, made_from));
                added.push((i, texture));
            }
        }
    }
    for (i, mesh) in skinned.into_iter().enumerate() {
        match made.skinned.get_mut(i) {
            Some(was) => *was = mesh,
            None => made.skinned.push(mesh),
        }
    }
    for (i, (name, mesh)) in packed.into_iter().enumerate() {
        match made.meshes.get(i) {
            Some(&made_mesh) => {
                let replaced = meshes.replace_model(&name, made_mesh, &mesh);
                replaced.expect("a mesh checked as the renderer checks it");
            }
            None => {
                let added = meshes.add_model(&name, &mesh);
                made.meshes
                    .push(added.expect("a mesh checked as the renderer checks it"));
            }
        }
    }
    if !whole {
        return Ok((was.clone(), changed, added));
    }
    for (i, primitive) in primitives.iter().enumerate() {
        let material = material(&primitive.material, &made.images);
        match made.materials.get(i) {
            Some(&id) => materials.replace(id, &material),
            None => made.materials.push(materials.add(&material)),
        }
    }
    made.counts = counts;
    made.read = primitives
        .iter()
        .map(|primitive| primitive.material)
        .collect();
    let draws = draws(made, materials, shaders);
    let nodes = Nodes {
        parts,
        draws,
        surfaces,
        skins: Arc::new(skins),
        clips: Arc::new(clips),
    };
    Ok((nodes, changed, added))
}

/// Fails with `renderer.too_many_textures` if `textures` hasn't room for `images` more of model
/// `name`'s images.
fn room(name: &str, images: usize, textures: &Textures) -> Result<()> {
    if images > textures.room() as usize {
        return Err(Error::new(
            "renderer.too_many_textures",
            format!(
                "model {name:?} has {images} images, but the renderer holds {} more textures",
                textures.room()
            ),
        ));
    }
    Ok(())
}

fn draws(made: &Made, materials: &Materials, shaders: &mut Shaders) -> Vec<MeshDraw> {
    (made.meshes.iter().zip(&made.materials))
        .take(made.counts.0)
        .map(|(&mesh, &material)| MeshDraw::with_material(mesh, material, materials, shaders))
        .collect()
}

/// Each of `primitives`' meshes ([`model_mesh`]) with the renderer's name for it.
///
/// Each mesh is checked like one the renderer adds, so a model adds or replaces all of itself or
/// nothing. Fails with `engine.bad_model` like `model_mesh` and [`check_mesh`].
fn model_meshes(name: &str, primitives: &[Primitive]) -> Result<Vec<(String, ModelMesh)>> {
    (primitives.iter())
        .map(|primitive| {
            let mesh = model_mesh(name, primitive)?;
            check_mesh(name, primitive, &mesh)?;
            Ok((mesh_name(name, primitive), mesh))
        })
        .collect()
}

/// Packs the meshes of model `name` that aren't, for its [`add`] to take. One that doesn't pack is
/// left for `add` to refuse.
pub(crate) fn pack_ahead(name: &str, imported: &mut Imported) {
    for primitive in &mut imported.primitives {
        primitive.mesh = model_mesh(name, primitive).ok();
    }
}

/// `primitive`'s mesh as the cooker made it or [`pack_ahead`] did, else packed from glTF.
///
/// A mesh packed from glTF has one level of all its indices, because a development run draws it
/// whole.
///
/// Fails like [`pack`].
pub(crate) fn model_mesh(name: &str, primitive: &Primitive) -> Result<ModelMesh> {
    match &primitive.mesh {
        Some(mesh) => Ok(mesh.clone()),
        None => pack(name, primitive, Vec::new()),
    }
}

/// Packs the vertices of model `name`'s `primitive`, with its indices.
///
/// The indices hold `levels`, or one level of all of them if `levels` is empty. Only vertices its
/// triangles use are kept, in their order, like the cooker keeps them. So a run from glTF packs on
/// the grid a run from its package does, which physics' surfaces need. The grid isn't stretched by
/// unused vertices, as an accessor several primitives share has.
///
/// Fails with `engine.bad_model`, naming the model and the mesh, for vertices that don't pack
/// ([`ModelMesh::pack`]): those spanning more than packed vertices reach with an f32.
pub(crate) fn pack(
    name: &str,
    primitive: &Primitive,
    levels: Vec<gg_renderer::Lod>,
) -> Result<ModelMesh> {
    let mesh = mesh_name(name, primitive);
    let (kept, indices) = used(primitive);
    let all = vertices(primitive);
    let vertices: Vec<ModelVertex> = kept.iter().map(|&i| all[i]).collect();
    let packed = match primitive.reach {
        Some(reach) if !primitive.joints.is_empty() => {
            let skin = (kept.iter())
                .map(|&i| SkinVertex::new(primitive.joints[i], primitive.weights[i]))
                .collect();
            ModelMesh::pack_skinned(&mesh, &vertices, indices, levels, skin, reach)
        }
        _ => ModelMesh::pack(&mesh, &vertices, indices, levels),
    };
    packed.map_err(|error| refused(name, &error))
}

/// Which of `primitive`'s vertices its triangles use, in their order, and its indices of them.
///
/// Gives all vertices if the triangles use each, or if there are no indices. A mesh of no indices
/// packs as it did.
fn used(primitive: &Primitive) -> (Vec<usize>, Vec<u32>) {
    let count = primitive.positions.len();
    let mut uses = vec![false; count];
    for &index in &primitive.indices {
        uses[index as usize] = true;
    }
    if primitive.indices.is_empty() || uses.iter().all(|&used| used) {
        return ((0..count).collect(), primitive.indices.clone());
    }
    let mut moved = vec![u32::MAX; count];
    let mut kept = Vec::new();
    for (i, (used, to)) in uses.into_iter().zip(&mut moved).enumerate() {
        if used {
            *to = u32::try_from(kept.len()).expect("fewer than 2^32 vertices");
            kept.push(i);
        }
    }
    let indices = (primitive.indices.iter())
        .map(|&index| moved[index as usize])
        .collect();
    (kept, indices)
}

/// Checks `mesh` like the renderer ([`ModelMesh::check`]).
///
/// Fails with `engine.bad_model`, naming the model and the mesh, if the mesh doesn't hold together.
pub(crate) fn check_mesh(name: &str, primitive: &Primitive, mesh: &ModelMesh) -> Result<()> {
    let checked = mesh.check(&mesh_name(name, primitive));
    checked.map_err(|error| refused(name, &error))
}

fn mesh_name(name: &str, primitive: &Primitive) -> String {
    format!("{name} {}", primitive.name)
}

/// `engine.bad_model` for model `name`; `error` names the mesh the renderer refuses.
fn refused(name: &str, error: &Error) -> Error {
    let message = format!("model {name:?} has a mesh the renderer can't draw: {error}");
    Error::new("engine.bad_model", message)
}

fn vertices(primitive: &Primitive) -> Vec<ModelVertex> {
    (primitive.positions.iter())
        .zip(&primitive.uvs)
        .zip(&primitive.colors)
        .zip(&primitive.normals)
        .zip(&primitive.tangents)
        .map(
            |((((&position, &uv), &color), &normal), &tangent)| ModelVertex {
                position: Vec3::from(position),
                uv: Vec2::from(uv),
                color: Vec4::from(color),
                normal: Vec3::from(normal),
                tangent: Vec4::from(tangent),
            },
        )
        .collect()
}

pub(crate) fn material(read: &gltf::Material, images: &[(Texture, Texels)]) -> Material {
    let sampled = |slot: Slot| {
        read.texture(slot).map(|sampling| Sampled {
            texture: images[sampling.image].0,
            nearest: sampling.nearest,
            wrap: sampling.wrap,
        })
    };
    let white = |slot| sampled(slot).unwrap_or(Sampled::WHITE);
    Material {
        base_color: Vec4::from(read.base_color),
        base_color_texture: white(Slot::BaseColor),
        workflow: read.workflow,
        metallic_roughness_texture: white(Slot::MetallicRoughness),
        normal_texture: sampled(Slot::Normal),
        normal_scale: read.normal_scale,
        occlusion_texture: white(Slot::Occlusion),
        occlusion_strength: read.occlusion_strength,
        emissive: Vec3::from(read.emissive),
        emissive_texture: white(Slot::Emissive),
        alpha: read.alpha,
        double_sided: read.double_sided,
        unlit: read.unlit,
    }
}

/// What image `image` of `primitives`' model holds, so the texels its levels are made from.
///
/// - A map, by the first slot sampling it: levels average its values.
/// - Colors sampled as base color by a masked or blended material, where alpha is coverage: levels
///   are alpha-weighted. If every such material is masked at one alpha byte (vertex colors
///   aside), colors keep their share at the cutoff.
/// - Other colors: levels are plainly averaged. Opaque materials ignore alpha in glTF, and so do
///   emitted colors.
///
/// Reading the model left no image sampled as two of these.
pub(crate) fn texels(primitives: &[Primitive], image: usize) -> Texels {
    let mut uses = (primitives.iter()).flat_map(|primitive| {
        let material = &primitive.material;
        let sampled = Slot::ALL.into_iter().filter(move |&slot| {
            material
                .texture(slot)
                .is_some_and(|texture| texture.image == image)
        });
        sampled.map(move |slot| (slot, material))
    });
    let Some(first) = uses.next() else {
        return Texels::Color(Mipmaps::Averaged);
    };
    if let Some(map) = first.1.map(first.0) {
        return Texels::Map(map);
    }
    // Each use that reads alpha as coverage: a masked use's cutoff byte, or `None` for a use that
    // blends or is never drawn.
    let mut cutoffs = iter::once(first)
        .chain(uses)
        .filter_map(|(slot, material)| match (slot, material.alpha) {
            (Slot::BaseColor, AlphaMode::Mask { cutoff }) => {
                Some(cutoff_byte(cutoff, material.base_color[3]))
            }
            (Slot::BaseColor, AlphaMode::Blend) => Some(None),
            _ => None,
        });
    match cutoffs.next() {
        None => Texels::Color(Mipmaps::Averaged),
        Some(Some(cutoff)) if cutoffs.all(|other| other == Some(cutoff)) => {
            Texels::Color(Mipmaps::Coverage { cutoff })
        }
        Some(_) => Texels::Color(Mipmaps::AlphaWeighted),
    }
}

/// The least alpha byte a masked material draws, as its shaders compare them.
///
/// The material has `cutoff` and base color factor alpha `factor`. Gives `None` if it draws none.
fn cutoff_byte(cutoff: f32, factor: f32) -> Option<u8> {
    (0..=255).find(|&byte| f32::from(byte) / 255.0 * factor >= cutoff)
}

/// The normal map and scale whose spread widens metallic-roughness map `image`'s roughness
/// ([`widen_by_normals`]).
///
/// They are those of every material sampling the image as its metallic-roughness map, if all such
/// materials have one and it's the same. A material's textures all read one set of texture
/// coordinates, so its maps' texels line up.
pub(crate) fn spread_source(primitives: &[Primitive], image: usize) -> Option<(usize, f32)> {
    if texels(primitives, image) != Texels::Map(Map::MetallicRoughness) {
        return None;
    }
    let mut sources = (primitives.iter())
        .map(|primitive| &primitive.material)
        .filter(|material| {
            (material.texture(Slot::MetallicRoughness))
                .is_some_and(|texture| texture.image == image)
        })
        .map(|material| {
            let normals = material.texture(Slot::Normal)?;
            Some((normals.image, material.normal_scale))
        });
    let first = sources.next()??;
    sources.all(|other| other == Some(first)).then_some(first)
}

/// Decoded `images`' `image` with its full chain of levels, like the loader's threads make them.
///
/// Its roughness is widened by its normal map's spread ([`spread_source`]). Gives `None` unless it
/// has a normal map, both are decoded and their sizes pair. Its levels are then made plainly.
pub(crate) fn widened_levels(
    primitives: &[Primitive],
    images: &[Image],
    image: usize,
) -> Option<Vec<u8>> {
    let (normals, scale) = spread_source(primitives, image)?;
    let (surface, normals) = (&images[image], &images[normals]);
    if surface.format != Format::Rgba8 || normals.format != Format::Rgba8 {
        return None;
    }
    let mut levels = surface.pixels.clone();
    add_map_mipmaps(&mut levels, surface.size);
    let paired = widen_by_normals(
        &mut levels,
        surface.size,
        &normals.pixels,
        normals.size,
        scale,
    );
    paired.then_some(levels)
}

#[cfg(test)]
pub(crate) mod tests {
    use gg_core::math::Quat;
    use gg_renderer::Workflow;

    use super::*;
    use crate::{Context, gltf};

    fn turned() -> Transform {
        Transform {
            rotation: Quat::from_rotation_y(1.0),
            ..Transform::IDENTITY
        }
    }

    fn mirrored() -> Transform {
        Transform {
            translation: DVec3::new(2.0, 0.0, 0.0),
            scale: Vec3::new(-1.0, 1.0, 1.0),
            ..Transform::IDENTITY
        }
    }

    fn colored(image: usize) -> gltf::Material {
        let mut material = gltf::Material::default();
        material.textures[Slot::BaseColor as usize] = Some(gltf::Sampling {
            image,
            nearest: false,
            wrap: gg_renderer::Wrap::Repeat,
        });
        material
    }

    /// A turned node drawing a mesh of two primitives (the first masked), and a moved, mirrored
    /// node drawing the second again. Each primitive samples its own image.
    pub(crate) fn imported() -> Imported {
        let triangle = |name: &str, material| gltf::Primitive {
            name: name.to_owned(),
            positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            uvs: vec![[0.0; 2]; 3],
            colors: vec![[1.0; 4]; 3],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
            indices: vec![0, 1, 2],
            mesh: None,
            material,
            joints: Vec::new(),
            weights: Vec::new(),
            reach: None,
        };
        let masked = gltf::Material {
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..colored(0)
        };
        let opaque = colored(1);
        let part = |transform, parent, primitive| gltf::Part {
            name: None,
            transform,
            parent,
            primitive,
            light: None,
            skin: None,
        };
        let image = Image {
            size: [1, 1],
            pixels: vec![255; 4],
            format: Format::Rgba8,
        };
        Imported {
            parts: vec![
                part(turned(), None, None),
                part(Transform::IDENTITY, Some(0), Some(0)),
                part(Transform::IDENTITY, Some(0), Some(1)),
                part(mirrored(), None, Some(1)),
            ],
            primitives: vec![triangle("pair/0", masked), triangle("pair/1", opaque)],
            images: vec![image.clone(), image],
            ignored: Vec::new(),
            skins: Vec::new(),
            clips: Vec::new(),
        }
    }

    #[derive(Default)]
    struct Owned {
        meshes: Meshes,
        shaders: Shaders,
        textures: Textures,
        materials: Materials,
    }

    impl Owned {
        fn stores(&mut self) -> Stores<'_> {
            Stores {
                meshes: &mut self.meshes,
                shaders: &mut self.shaders,
                textures: &mut self.textures,
                materials: &mut self.materials,
            }
        }

        fn counts(&self) -> (u32, u32, u32, u32) {
            (
                self.meshes.count(),
                self.textures.count(),
                self.shaders.count(),
                self.materials.count(),
            )
        }
    }

    /// A textureless model of one node at `at`, its primitive of `positions` and `indices`.
    pub(crate) fn surface(positions: Vec<[f32; 3]>, indices: Vec<u32>, at: Transform) -> Imported {
        let count = positions.len();
        let primitive = gltf::Primitive {
            name: "surface/0".to_owned(),
            positions,
            uvs: vec![[0.0; 2]; count],
            colors: vec![[1.0; 4]; count],
            normals: vec![[0.0, 1.0, 0.0]; count],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; count],
            indices,
            mesh: None,
            material: gltf::Material::default(),
            joints: Vec::new(),
            weights: Vec::new(),
            reach: None,
        };
        let part = gltf::Part {
            name: None,
            transform: at,
            parent: None,
            primitive: Some(0),
            light: None,
            skin: None,
        };
        Imported {
            parts: vec![part],
            primitives: vec![primitive],
            images: Vec::new(),
            ignored: Vec::new(),
            skins: Vec::new(),
            clips: Vec::new(),
        }
    }

    /// A level's floor: two triangles, a square 20 units across in the XZ plane at y 0, facing up.
    pub(crate) fn level() -> Imported {
        let corners = vec![
            [-10.0, 0.0, -10.0],
            [-10.0, 0.0, 10.0],
            [10.0, 0.0, 10.0],
            [10.0, 0.0, -10.0],
        ];
        surface(corners, vec![0, 1, 2, 0, 2, 3], Transform::IDENTITY)
    }

    /// A model's triangles are where its nodes put its surfaces, at any order the mesh holds them
    /// in.
    ///
    /// A mesh as the cooker leaves it gives the glTF run's triangles. The cooker merges and
    /// reorders vertices, reorders and turns triangles, adds a coarser level after, and keeps no
    /// unused vertex. Triangles covering nothing, or twins, are left out.
    #[test]
    fn a_models_triangles_are_where_its_surfaces_are_whatever_their_order() {
        let at = Transform {
            translation: DVec3::new(1.0, 2.0, 3.0),
            rotation: Quat::from_rotation_y(0.5),
            scale: Vec3::new(2.0, 1.0, 1.0),
        };
        // Off the grid the unused vertex would stretch, so the two runs would pack them apart.
        let corners = [
            [0.0, 0.0, 0.0],
            [1.1, 0.0, 0.0],
            [1.1, 0.0, 0.9],
            [0.0, 0.3, 0.9],
        ];
        // An unused vertex far off, a corner twice, a triangle covering nothing, a triangle twice.
        let mut read = corners.to_vec();
        read.extend([[50.0, -50.0, 50.0], corners[2]]);
        let indices = vec![0, 1, 2, 0, 5, 3, 0, 0, 1, 2, 0, 1];
        let mut cx = Context::seeded(1);
        let (from_gltf, _) = added(&mut cx, "read", surface(read, indices, at));
        // As the cooker leaves it: corners and triangles reordered, each turned, a one-triangle
        // level after them.
        let moved = vec![corners[3], corners[2], corners[1], corners[0]];
        let mut cooked = surface(moved, vec![2, 1, 3, 1, 0, 3, 3, 2, 1], at);
        let level = |start, count, error| gg_renderer::Lod {
            start,
            count,
            error,
        };
        let levels = vec![level(0, 6, 0.0), level(6, 3, 0.5)];
        let mesh = pack("cooked", &cooked.primitives[0], levels).expect("packs");
        let primitive = &mut cooked.primitives[0];
        primitive.mesh = Some(mesh);
        primitive.positions.clear();
        primitive.uvs.clear();
        primitive.colors.clear();
        primitive.normals.clear();
        primitive.tangents.clear();
        primitive.indices.clear();
        let (from_package, _) = added(&mut cx, "cooked", cooked);
        let assets = cx.world().assets();
        let triangles = |model| assets.nodes(model).expect("added").triangles();
        let (vertices, indices) = triangles(from_gltf);
        assert_eq!((vertices.len(), indices.len()), (4, 2));
        assert_eq!(triangles(from_package), (vertices.clone(), indices));
        // Each corner is where its node puts it, within half a step of the grid it packs on.
        let matrix = at.matrix();
        for corner in corners {
            let placed = matrix.transform_point3(Vec3::from(corner).as_dvec3());
            let near = vertices
                .iter()
                .any(|vertex| vertex.distance(placed.as_vec3()) < 1e-4);
            assert!(near, "{placed} among {vertices:?}");
        }
    }

    /// Adds `imported` to `cx`'s assets like a context does, and gives what it's made of.
    pub(crate) fn added(cx: &mut Context, name: &str, imported: Imported) -> (Model, Made) {
        let mut owned = Owned::default();
        let (path, loader) = (Path::new("m.glb"), &mut Loader::inline());
        let added = add(name, path, imported, owned.stores(), loader);
        let (nodes, made) = added.expect("a model");
        let assets = cx.world_mut().assets_mut();
        (assets.add_model(name.into(), name.into(), nodes), made)
    }

    #[test]
    fn a_model_spawns_under_a_root_each_part_under_its_parent() {
        let (mut cx, mut again) = (Context::seeded(1), Context::seeded(1));
        let (model, _) = added(&mut cx, "m", imported());
        added(&mut again, "m", imported());
        let at = Transform {
            translation: DVec3::new(0.0, 0.0, -5.0),
            ..Transform::IDENTITY
        };
        let root = model.spawn(cx.world_mut(), at);
        model.spawn(again.world_mut(), at);
        assert_eq!(cx.world().hash(), again.world().hash());

        let world = cx.world();
        let children = |entity| -> Vec<Entity> { world.children(entity).expect("alive").collect() };
        let transform = |entity| world.get::<Transform>(entity).copied();
        let draw = |entity| world.get::<MeshDraw>(entity).copied();
        let part = |entity| world.get::<ModelNode>(entity).map(|&ModelNode(part)| part);
        assert_eq!((transform(root), draw(root)), (Some(at), None));
        assert_eq!(world.get::<ModelRoot>(root), Some(&ModelRoot(model)));
        let [node, mirror] = <[Entity; 2]>::try_from(children(root)).expect("two nodes");
        assert_eq!(
            (transform(node), draw(node), part(node)),
            (Some(turned()), None, Some(0))
        );
        // A child per primitive of its mesh, because an entity draws one.
        let parts = <[Entity; 2]>::try_from(children(node)).expect("a part for each primitive");
        assert_eq!(parts.map(part), [Some(1), Some(2)]);
        for part in parts {
            assert_eq!(transform(part), Some(Transform::IDENTITY));
            assert_eq!(children(part), []);
        }
        let [first, second] = parts.map(|part| draw(part).expect("a draw"));
        assert_ne!(first, second);
        // The second primitive again draws the same mesh, so its draws batch.
        assert_eq!(
            (transform(mirror), draw(mirror), part(mirror)),
            (Some(mirrored()), Some(second), Some(3))
        );
        assert_eq!(children(mirror), []);
        // Each node's ID is mixed from the root's, and the world finds nodes by it.
        let root_id = world.id(root).expect("alive");
        for (entity, i) in [(node, 0), (parts[0], 1), (parts[1], 2), (mirror, 3)] {
            let id = crate::ecs::node_id(root_id, i).expect("an ID");
            assert_eq!(world.id(entity), Some(id));
        }
    }

    /// A model read again replaces its meshes and images under their handles.
    ///
    /// It gives its nodes and draws now, and says which nodes and materials changed. It adds no
    /// shader, not even for an alpha mode none had. Unless it takes all, it gives the nodes it had
    /// and refuses other counts of primitives or images. If it takes all, it adds those past what
    /// it had.
    #[cfg(feature = "dev")]
    #[test]
    fn a_model_read_again_replaces_its_meshes_and_images_and_says_what_else_changed() {
        let mut owned = Owned::default();
        let (path, loader) = (Path::new("m.glb"), &mut Loader::inline());
        let added = add("m", path, imported(), owned.stores(), loader);
        let (was, mut made) = added.expect("a model");
        let counts = owned.counts();
        let mut again = |imported, whole| {
            let reloaded = reload("m", imported, &mut made, &was, whole, owned.stores());
            (reloaded, owned.counts())
        };
        let (nodes, changed, added) = again(imported(), false).0.expect("read again");
        assert_eq!(
            (nodes, changed, added),
            (was.clone(), Vec::new(), Vec::new())
        );
        let mut moved = imported();
        moved.parts[0].transform = mirrored();
        let (nodes, changed, _) = again(moved.clone(), false).0.expect("read again");
        assert_eq!((&nodes, changed), (&was, vec!["nodes"]), "kept");
        let (nodes, changed, _) = again(moved, true).0.expect("read again");
        assert_eq!(changed, ["nodes"]);
        assert_eq!(nodes.parts[0].transform, mirrored(), "taken");
        let mut recolored = imported();
        recolored.primitives[1].material.base_color = [0.5; 4];
        // The materials were masked and opaque before, but the engine's blended model shader was
        // added with them.
        recolored.primitives[1].material.alpha = AlphaMode::Blend;
        recolored.parts.pop();
        let (nodes, changed, _) = again(recolored, true).0.expect("read again");
        assert_eq!(changed, ["nodes", "materials"]);
        assert_ne!(nodes.draws[1], was.draws[1], "the draw of its material now");
        assert_eq!(nodes.parts.len(), 3);

        let mut fewer = imported();
        fewer.images.pop();
        fewer.primitives[1].material = gltf::Material::default();
        let error = again(fewer.clone(), false).0.expect_err("an image fewer");
        assert_eq!(error.code(), "asset.model_changed");
        assert!(
            error.to_string().contains("2 primitives and 1 image,"),
            "{error}"
        );
        let (taken, fewer_counted) = again(fewer, true);
        taken.expect("an image fewer, taken");
        assert_eq!(fewer_counted, counts, "nothing added, not even a shader");
        let (taken, counted) = again(imported(), true);
        let (nodes, _, added) = taken.expect("the image again");
        assert_eq!(added, [], "its texture taken back, under the names it had");
        assert_eq!(
            nodes.draws, was.draws,
            "drawing as it did, with the same textures and materials"
        );
        assert_eq!(counted, counts, "nothing added");

        // An image that's a normal map now, whose texture holds colors.
        let mut remapped = imported();
        let colors = remapped.primitives[1].material.textures[Slot::BaseColor as usize].take();
        remapped.primitives[1].material.textures[Slot::Normal as usize] = colors;
        for whole in [false, true] {
            let error = again(remapped.clone(), whole).0.expect_err("a map now");
            assert_eq!(error.code(), "asset.model_changed");
            assert!(
                error
                    .to_string()
                    .contains("holds a normal map where it held colors"),
                "{error}"
            );
        }
    }

    /// An image's texture holds what the first slot sampling it says ([`texels`]).
    #[test]
    fn images_hold_what_their_materials_sample_them_as() {
        let Imported { mut primitives, .. } = imported();
        let colors = |mipmaps| Texels::Color(mipmaps);
        // Masked at 0.5: from 128, 127.5 up.
        let masked = colors(Mipmaps::Coverage { cutoff: 128 });
        assert_eq!(texels(&primitives, 0), masked);
        assert_eq!(texels(&primitives, 1), colors(Mipmaps::Averaged));
        // An opaque second material's alpha is unread. A second material masked at another
        // cutoff, or blended, leaves the image to no one cutoff.
        primitives[1].material.textures = primitives[0].material.textures;
        assert_eq!(texels(&primitives, 0), masked);
        primitives[1].material.alpha = AlphaMode::Mask { cutoff: 0.25 };
        assert_eq!(texels(&primitives, 0), colors(Mipmaps::AlphaWeighted));
        // A cutoff of 0.5 under a factor's alpha of 0.5 draws from 255, like 1 under 1.
        primitives[0].material.base_color[3] = 0.5;
        primitives[1].material.alpha = AlphaMode::Mask { cutoff: 1.0 };
        let full = colors(Mipmaps::Coverage { cutoff: 255 });
        assert_eq!(texels(&primitives, 0), full);
        primitives[1].material.alpha = AlphaMode::Blend;
        assert_eq!(texels(&primitives, 0), colors(Mipmaps::AlphaWeighted));
        let Imported { mut primitives, .. } = imported();
        primitives[1].material.alpha = AlphaMode::Blend;
        assert_eq!(texels(&primitives, 1), colors(Mipmaps::AlphaWeighted));
        let textures = &mut primitives[1].material.textures;
        textures.swap(Slot::BaseColor as usize, Slot::Emissive as usize);
        assert_eq!(texels(&primitives, 1), colors(Mipmaps::Averaged));
        for (slot, map) in [
            (Slot::MetallicRoughness, gg_renderer::Map::MetallicRoughness),
            (Slot::Occlusion, gg_renderer::Map::MetallicRoughness),
            (Slot::Normal, gg_renderer::Map::Normal),
        ] {
            let textures = &mut primitives[1].material.textures;
            let sampled = textures.iter_mut().find_map(Option::take);
            textures[slot as usize] = sampled;
            assert_eq!(texels(&primitives, 1), Texels::Map(map), "{slot:?}");
        }
        // A specular-glossiness material's metallic-roughness texture holds colors.
        let material = &mut primitives[1].material;
        material.workflow = Workflow::SpecularGlossiness {
            specular: Vec3::ONE,
            glossiness: 1.0,
        };
        let sampled = material.textures.iter_mut().find_map(Option::take);
        material.textures[Slot::MetallicRoughness as usize] = sampled;
        assert_eq!(texels(&primitives, 1), colors(Mipmaps::Averaged));
    }

    /// `imported` with its primitives' materials sampling image 0 as their metallic-roughness map
    /// and image 1 as their normal map, at scale 0.5.
    fn paired(mut imported: Imported) -> Imported {
        let sampling = |image| {
            Some(gltf::Sampling {
                image,
                nearest: false,
                wrap: gg_renderer::Wrap::Repeat,
            })
        };
        for primitive in &mut imported.primitives {
            let material = &mut primitive.material;
            material.textures = [None; 5];
            material.textures[Slot::MetallicRoughness as usize] = sampling(0);
            material.textures[Slot::Normal as usize] = sampling(1);
            material.normal_scale = 0.5;
        }
        imported
    }

    /// A metallic-roughness map widens by the normal map and scale its materials all share
    /// ([`spread_source`]).
    ///
    /// A material sampling it only for occlusion reads no roughness.
    #[test]
    fn surface_maps_pair_with_the_normal_map_their_materials_share() {
        let Imported { mut primitives, .. } = paired(imported());
        assert_eq!(spread_source(&primitives, 0), Some((1, 0.5)));
        assert_eq!(spread_source(&primitives, 1), None, "a normal map has none");
        let textures = &mut primitives[1].material.textures;
        textures[Slot::Occlusion as usize] = textures[Slot::MetallicRoughness as usize].take();
        textures[Slot::Normal as usize] = None;
        assert_eq!(spread_source(&primitives, 0), Some((1, 0.5)));
        let Imported { primitives, .. } = paired(imported());
        let unshared = |change: fn(&mut gltf::Material)| {
            let mut primitives = primitives.clone();
            change(&mut primitives[1].material);
            spread_source(&primitives, 0)
        };
        assert_eq!(unshared(|material| material.normal_scale = 1.0), None);
        assert_eq!(unshared(|material| material.textures[2] = None), None);
        let other = |material: &mut gltf::Material| {
            let normals = material.textures[Slot::Normal as usize].as_mut();
            normals.expect("a normal map").image = 2;
        };
        assert_eq!(unshared(other), None);
        // A specular-glossiness material's metallic-roughness texture holds colors.
        let glossy = |material: &mut gltf::Material| {
            material.workflow = Workflow::SpecularGlossiness {
                specular: Vec3::ONE,
                glossiness: 1.0,
            };
        };
        let mut primitives = primitives;
        primitives
            .iter_mut()
            .for_each(|primitive| glossy(&mut primitive.material));
        assert_eq!(spread_source(&primitives, 0), None);
    }

    /// RGBA8 normals tilted ±30° across, in a checker `side` texels square, and a 4 by 4 map of
    /// roughness 0.2.
    fn bumps(side: u32) -> [Image; 2] {
        let tilted = |i: u32| {
            let x = if (i % side + i / side).is_multiple_of(2) {
                191
            } else {
                64
            };
            [x, 128, 255, 255]
        };
        let normals = (0..side * side).flat_map(tilted).collect();
        [
            Image {
                size: [4, 4],
                pixels: [255, 51, 0, 255].repeat(16),
                format: Format::Rgba8,
            },
            Image {
                size: [side, side],
                pixels: normals,
                format: Format::Rgba8,
            },
        ]
    }

    /// The cooker makes a paired metallic-roughness map's levels like a run's loader does.
    ///
    /// Roughness is widened by its normal map's spread, here at scale 0.5: 0.2 to 0.53,
    /// (0.2⁴ + 2 / κ)^¼ for r = cos 16°. A normal map whose size doesn't pair leaves the levels
    /// plain.
    #[test]
    fn a_metallic_roughness_maps_cooked_levels_widen_by_its_normal_maps_spread() {
        for (side, roughness) in [(4, 135), (3, 51)] {
            let model = Imported {
                images: bumps(side).into(),
                ..paired(imported())
            };
            let levels = crate::cook::levels(&model, 0);
            let level = &levels[16 * 4..20 * 4];
            let expected = [255, roughness, 0, 255].repeat(4);
            assert_eq!(level, expected, "under {side} by {side}");
        }
    }

    /// A primitive's material goes into the table as read.
    ///
    /// It takes its factors, and each texture as the model's image. A texture without an image is
    /// white, except the normal map, which is none.
    #[test]
    fn a_material_takes_its_images_textures() {
        let workflow = Workflow::SpecularGlossiness {
            specular: Vec3::splat(0.25),
            glossiness: 0.5,
        };
        let read = gltf::Material {
            workflow,
            emissive: [1.0, 2.0, 3.0],
            unlit: true,
            ..colored(1)
        };
        let images = [
            (Texture::WHITE, Texels::Color(Mipmaps::Averaged)),
            (Texture::WHITE, Texels::Color(Mipmaps::Averaged)),
        ];
        let made = material(&read, &images);
        assert_eq!(made.base_color_texture, Sampled::of(images[1].0));
        assert_eq!(made.metallic_roughness_texture, Sampled::WHITE);
        assert_eq!(made.normal_texture, None);
        assert_eq!(
            (made.workflow, made.emissive, made.unlit),
            (workflow, Vec3::new(1.0, 2.0, 3.0), true)
        );
    }

    #[test]
    fn a_model_adds_only_if_the_renderer_has_room_for_all_its_images() {
        let mut textures = Textures::default();
        while textures.room() > 2 {
            let added = textures.add("filler", [1, 1], &[0; 4], Mipmaps::None);
            added.expect("room for it");
        }
        let add = |textures: &mut Textures| {
            let (mut meshes, mut shaders) = (Meshes::default(), Shaders::default());
            let mut materials = Materials::default();
            let (path, loader) = (Path::new("m.glb"), &mut Loader::inline());
            let stores = Stores {
                meshes: &mut meshes,
                shaders: &mut shaders,
                textures,
                materials: &mut materials,
            };
            add("m", path, imported(), stores, loader)
        };
        add(&mut textures).expect("room for both images");
        assert_eq!(textures.room(), 0);
        let error = add(&mut textures).expect_err("no room");
        assert_eq!(error.code(), "renderer.too_many_textures");
        assert!(error.to_string().contains("\"m\" has 2 images"), "{error}");
    }

    /// A model whose mesh doesn't pack is refused, naming the model and its mesh, without a panic.
    ///
    /// Its second primitive spans more than packed vertices reach with an f32 (-f32::MAX beside 0).
    /// It adds nothing, not even its first mesh or images. In development builds, a model read
    /// again like this replaces nothing.
    #[test]
    fn a_model_whose_mesh_doesnt_pack_is_refused() {
        let mut far = imported();
        far.primitives[1].positions[0] = [-f32::MAX, 0.0, 0.0];
        let refused = |error: Error| {
            assert_eq!(error.code(), "engine.bad_model", "{error}");
            let message = error.to_string();
            assert!(message.contains("model \"m\""), "{message}");
            assert!(message.contains("mesh \"m pair/1\""), "{message}");
        };
        let mut owned = Owned::default();
        let counts = owned.counts();
        let (path, loader) = (Path::new("m.glb"), &mut Loader::inline());
        refused(add("m", path, far.clone(), owned.stores(), loader).expect_err("refused"));
        assert_eq!(owned.counts(), counts, "nothing added");
        #[cfg(feature = "dev")]
        {
            let added = add("m", path, imported(), owned.stores(), loader);
            let (was, mut made) = added.expect("a model");
            let counts = owned.counts();
            for whole in [false, true] {
                let reloaded = reload("m", far.clone(), &mut made, &was, whole, owned.stores());
                refused(reloaded.expect_err("refused"));
                assert_eq!(owned.counts(), counts, "nothing added");
            }
        }
    }
}
