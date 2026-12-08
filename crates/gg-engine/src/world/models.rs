//! Models as worlds hold them: the handle, the components of a model's root and nodes, and what
//! a model's root spawns.
//!
//! The engine's `model` reads a model's file and adds what it draws to the renderer.

use std::sync::Arc;

use gg_core::math::{DVec3, Mat4, Vec3};
use gg_renderer::{MeshDraw, ModelMesh};

use crate::skeleton::{Clip, Skin};
use crate::{Component, Entity, Light, Reflect, Transform, World};

/// A model added by `Context::add_model` or loaded from text.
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

/// What a model's root spawns under it, as [`Assets`](crate::registry::Assets) keeps it for the
/// worlds.
///
/// - The scene's nodes, plus a part per primitive of a mesh with several, in pre-order.
/// - Each primitive's draw, with its material.
/// - Each primitive's surface, which physics collides with (`MeshCollider3D`). Every copy shares
///   it, so physics tells a model read again from the one it made a collider of.
/// - The skins that move skinned parts' vertices.
/// - The clips an `AnimationPlayer` plays. They're shared so ticks needn't copy them.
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
    pub(crate) fn of(mesh: &ModelMesh) -> Self {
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

/// A node of the scene, or a primitive of a node's mesh: what an entity holds.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Part {
    /// Its node's name if not empty (see [`World::name`](crate::World::name)). None for a
    /// primitive's part.
    pub(crate) name: Option<Arc<str>>,
    /// Its transform in its parent's space, or the model's if it has no parent.
    pub(crate) transform: Transform,
    /// Its parent's index in `parts`, which comes before its own.
    pub(crate) parent: Option<usize>,
    /// The index in `primitives` of what it draws.
    pub(crate) primitive: Option<usize>,
    /// The KHR_lights_punctual light its node holds.
    pub(crate) light: Option<Light>,
    /// The index in `skins` of the skin whose joints move what it draws.
    pub(crate) skin: Option<usize>,
}
