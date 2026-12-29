//! Models as worlds hold them: the handle, the components of a model's root and nodes, and what
//! a model's root spawns.
//!
//! The engine's `model` reads a model's file and adds what it draws to the renderer.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use gg_core::math::{DVec3, Mat4, Vec3};
use gg_renderer::{MeshDraw, ModelMesh};

use crate::ecs::node_id;
use crate::skeleton::{Clip, Skin};
use crate::{Component, Entity, EntityId, Light, Reflect, Transform, World};

/// A model added by `Context::add_model` or loaded from text.
///
/// It holds the model's index among its context's models. A [`ModelRoot`] holds it. Scenes,
/// recordings, snapshots and the tool API name it like a texture: by asset ID, else by path.
/// [`spawn`](Self::spawn) places it in a world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Model(u32);

impl Model {
    /// The model that's `index`th among its context's.
    #[doc(hidden)]
    pub fn new(index: usize) -> Self {
        Self(u32::try_from(index).expect("fewer than 2^32 models"))
    }

    /// Its index among its context's models.
    #[doc(hidden)]
    pub fn index(self) -> usize {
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
/// - What code attached to a node that goes stays: under the node of the same ID that comes in its
///   place, or else under the root, warning `ecs.node_left`.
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
pub struct Nodes {
    pub parts: Vec<Part>,
    pub draws: Vec<MeshDraw>,
    pub surfaces: Arc<Vec<Surface>>,
    pub skins: Arc<Vec<Skin>>,
    pub clips: Arc<Vec<Clip>>,
}

/// A primitive's triangles as physics collides with them: level 0's, which is its whole mesh.
///
/// Positions are packed and unpacked like the renderer's. So a run from glTF and a run from its
/// package (optimized by the cooker) give physics the same surface.
#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    offset: Vec3,
    step: f32,
    positions: Vec<[u16; 3]>,
    /// Indices into `positions`, three for each triangle.
    indices: Vec<u32>,
}

impl Surface {
    /// The surface of `mesh`. The mesh holds together, as the renderer checks.
    pub fn of(mesh: &ModelMesh) -> Self {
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
    pub fn triangle_count(&self) -> usize {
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
    pub fn triangles(&self) -> (Vec<Vec3>, Vec<[u32; 3]>) {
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
pub struct Part {
    /// Its node's name if not empty (see [`World::name`](crate::World::name)). None for a
    /// primitive's part.
    pub name: Option<Arc<str>>,
    /// Its transform in its parent's space, or the model's if it has no parent.
    pub transform: Transform,
    /// Its parent's index in `parts`, which comes before its own.
    pub parent: Option<usize>,
    /// The index in `primitives` of what it draws.
    pub primitive: Option<usize>,
    /// The KHR_lights_punctual light its node holds.
    pub light: Option<Light>,
    /// The index in `skins` of the skin whose joints move what it draws.
    pub skin: Option<usize>,
}

/// Process-unique nonzero identifier for [`ModelNodesCache`] instances.
static NEXT_MODEL_NODES_ID: AtomicU64 = AtomicU64::new(1);

fn next_model_nodes_id() -> u64 {
    NEXT_MODEL_NODES_ID.fetch_add(1, Ordering::Relaxed)
}

/// Cached slice of a root entity's resolved model-node entities within [`ModelNodesCache::nodes`].
#[derive(Clone, Copy, Debug)]
struct RootSpan {
    /// [`Entity::DEAD`] when the slot holds no cached span.
    root: Entity,
    model: Model,
    start: u32,
    len: u32,
    /// Backing capacity allocated in [`ModelNodesCache::nodes`] for this span, preserved across
    /// in-place shrinks so regrowing within one version reuses the span without orphaning it.
    cap: u32,
}

impl RootSpan {
    const NONE: Self = Self {
        root: Entity::DEAD,
        model: Model(0),
        start: 0,
        len: 0,
        cap: 0,
    };
}

/// Slot-indexed cache of each model root's resolved node entities for one world version.
///
/// Entries clear lazily whenever [`World::version`] changes and reuse existing backing memory so
/// steady-state ticks and frames allocate nothing.
#[doc(hidden)]
#[derive(Debug)]
pub struct ModelNodesCache {
    id: u64,
    rev: u64,
    synced: (u64, u64, (u64, u64)),
    version: (u64, u64),
    slots: Vec<RootSpan>,
    occupied: Vec<u32>,
    nodes: Vec<Option<Entity>>,
}

impl Default for ModelNodesCache {
    fn default() -> Self {
        Self {
            id: next_model_nodes_id(),
            rev: 0,
            synced: (0, 0, (0, 0)),
            version: (0, 0),
            slots: Vec::new(),
            occupied: Vec::new(),
            nodes: Vec::new(),
        }
    }
}

impl Clone for ModelNodesCache {
    fn clone(&self) -> Self {
        Self {
            id: next_model_nodes_id(),
            rev: 0,
            synced: (self.id, self.rev, self.version),
            version: self.version,
            slots: self.slots.clone(),
            occupied: self.occupied.clone(),
            nodes: self.nodes.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        if source.id != 0 && self.synced == (source.id, source.rev, source.version) {
            return;
        }
        for &slot in &self.occupied {
            self.slots[slot as usize] = RootSpan::NONE;
        }
        if self.slots.len() < source.slots.len() {
            self.slots.resize(source.slots.len(), RootSpan::NONE);
        }
        self.occupied.clone_from(&source.occupied);
        for &slot in &self.occupied {
            self.slots[slot as usize] = source.slots[slot as usize];
        }
        self.nodes.clone_from(&source.nodes);
        self.version = source.version;
        self.rev = self.rev.wrapping_add(1);
        self.synced = (source.id, source.rev, source.version);
    }
}

impl ModelNodesCache {
    /// Clears cached spans if `version` differs from the version they were resolved at.
    pub fn sync(&mut self, version: (u64, u64)) {
        if self.version != version {
            for &slot in &self.occupied {
                self.slots[slot as usize] = RootSpan::NONE;
            }
            self.occupied.clear();
            self.nodes.clear();
            self.version = version;
            self.synced = (0, 0, (0, 0));
            self.rev = self.rev.wrapping_add(1);
        }
    }

    /// Returns `root`'s cached node slice if it matches `version`, `model`, and `parts`.
    pub fn get(
        &self,
        version: (u64, u64),
        root: Entity,
        model: Model,
        parts: usize,
    ) -> Option<&[Option<Entity>]> {
        if root == Entity::DEAD || self.version != version {
            return None;
        }
        let span = *self.slots.get(root.slot())?;
        if span.root == root && span.model == model && span.len as usize == parts {
            let start = span.start as usize;
            Some(&self.nodes[start..start + parts])
        } else {
            None
        }
    }

    /// Returns `root`'s resolved node entities for `model`, resolving and caching on a miss.
    pub fn resolve(
        &mut self,
        world: &World,
        root: Entity,
        id: EntityId,
        model: Model,
        parts: usize,
    ) -> &[Option<Entity>] {
        self.sync(world.version());
        if root == Entity::DEAD {
            return &[];
        }
        let slot = root.slot();
        if let Some(&span) = self.slots.get(slot)
            && span.root == root
            && span.model == model
            && span.len as usize == parts
        {
            let start = span.start as usize;
            return &self.nodes[start..start + parts];
        }
        if self.slots.len() <= slot {
            self.slots.resize(slot + 1, RootSpan::NONE);
        }
        let existing = self.slots[slot];
        let start = if existing.root != Entity::DEAD && parts <= existing.cap as usize {
            let start = existing.start as usize;
            for p in 0..parts {
                self.nodes[start + p] = node_id(id, p).and_then(|nid| world.entity(nid));
            }
            self.slots[slot] = RootSpan {
                root,
                model,
                start: existing.start,
                len: parts as u32,
                cap: existing.cap,
            };
            start
        } else {
            if existing.root == Entity::DEAD {
                self.occupied
                    .push(u32::try_from(slot).expect("fewer than 2^32 entity slots"));
            }
            let start = self.nodes.len();
            let end = start
                .checked_add(parts)
                .expect("fewer than 2^32 cached model nodes");
            u32::try_from(end).expect("fewer than 2^32 cached model nodes");
            self.nodes.reserve(parts);
            for p in 0..parts {
                self.nodes
                    .push(node_id(id, p).and_then(|nid| world.entity(nid)));
            }
            self.slots[slot] = RootSpan {
                root,
                model,
                start: start as u32,
                len: parts as u32,
                cap: parts as u32,
            };
            start
        };
        self.rev = self.rev.wrapping_add(1);
        &self.nodes[start..start + parts]
    }

    /// Revision bumped on every clear, insert, update, or copy.
    #[doc(hidden)]
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Number of occupied root slots currently cached.
    #[doc(hidden)]
    pub fn occupied_len(&self) -> usize {
        self.occupied.len()
    }
}

/// Shared non-saved world resource holding resolved model-node spans for animation and skinning.
///
/// Read-mostly access during frame extraction runs under a shared lock while animation steps take
/// exclusive access without locking via [`get_mut`](Self::get_mut).
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct ModelNodes {
    inner: RwLock<ModelNodesCache>,
}

impl ModelNodes {
    /// Acquires shared read access to the cache, recovering cleanly from poison.
    pub fn read(&self) -> RwLockReadGuard<'_, ModelNodesCache> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Acquires exclusive write access to the cache, recovering cleanly from poison.
    pub fn write(&self) -> RwLockWriteGuard<'_, ModelNodesCache> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns mutable access to the cache without locking.
    pub fn get_mut(&mut self) -> &mut ModelNodesCache {
        self.inner.get_mut().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Clone for ModelNodes {
    fn clone(&self) -> Self {
        Self {
            inner: RwLock::new(self.read().clone()),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let source = source.read();
        self.get_mut().clone_from(&source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{WorldInternal, allocations};

    fn sample_nodes(part_count: usize) -> Nodes {
        let parts = (0..part_count)
            .map(|i| Part {
                name: Some(Arc::from(format!("part_{i}"))),
                transform: Transform::IDENTITY,
                parent: i.checked_sub(1),
                primitive: None,
                light: None,
                skin: None,
            })
            .collect();
        Nodes {
            parts,
            ..Nodes::default()
        }
    }

    fn add_model(world: &mut World, name: &str, part_count: usize) -> Model {
        world
            .assets_mut()
            .add_model(name.into(), name.into(), sample_nodes(part_count))
    }

    #[test]
    fn clone_from_skips_when_synced_and_reuses_memory_without_allocating() {
        let mut world = World::default();
        let m1 = add_model(&mut world, "m1", 3);
        let root_a = m1.spawn(&mut world, Transform::IDENTITY);
        let root_b = m1.spawn(&mut world, Transform::IDENTITY);
        let id_a = world.id(root_a).expect("alive");
        let id_b = world.id(root_b).expect("alive");
        let version = world.version();

        let mut src = ModelNodes::default();
        let expected_a = src.get_mut().resolve(&world, root_a, id_a, m1, 3).to_vec();
        assert_eq!(expected_a.len(), 3);
        assert!(expected_a.iter().all(Option::is_some));

        let mut dst = ModelNodes::default();
        dst.clone_from(&src);
        assert_eq!(
            dst.read().get(version, root_a, m1, 3),
            Some(&expected_a[..])
        );
        let rev_after_first = dst.read().rev();

        // Identical source: O(1) skip with zero allocations and unchanged rev.
        let (allocs, ()) = allocations::counted(|| dst.clone_from(&src));
        assert_eq!(allocs, 0);
        assert_eq!(dst.read().rev(), rev_after_first);

        // Pre-warm capacity on `dst` by syncing with both roots, then clear and re-copy with 0 allocs.
        let expected_b = src.get_mut().resolve(&world, root_b, id_b, m1, 3).to_vec();
        dst.clone_from(&src);
        assert_eq!(
            dst.read().get(version, root_b, m1, 3),
            Some(&expected_b[..])
        );

        // Simulate a version bump + re-resolve on `src` with the same root count.
        let extra = world.spawn(Transform::IDENTITY);
        world.despawn(extra).expect("alive");
        let v2 = world.version();
        assert_ne!(v2, version);
        src.get_mut().resolve(&world, root_a, id_a, m1, 3);
        src.get_mut().resolve(&world, root_b, id_b, m1, 3);

        let rev_before = dst.read().rev();
        let (allocs, ()) = allocations::counted(|| dst.clone_from(&src));
        assert_eq!(allocs, 0, "dirty clone_from reuses existing capacities");
        assert_ne!(dst.read().rev(), rev_before);
        assert_eq!(dst.read().get(v2, root_a, m1, 3), Some(&expected_a[..]));
        assert_eq!(dst.read().get(v2, root_b, m1, 3), Some(&expected_b[..]));

        // Cloned instance gets a fresh id so `clone_from` does not wrongly skip.
        let cloned = src.clone();
        assert_ne!(cloned.read().id, src.read().id);
        let rev_before = dst.read().rev();
        dst.clone_from(&cloned);
        assert_ne!(dst.read().rev(), rev_before);
    }

    #[test]
    fn version_change_invalidates_cached_spans() {
        let mut world = World::default();
        let model = add_model(&mut world, "m", 2);
        let root = model.spawn(&mut world, Transform::IDENTITY);
        let id = world.id(root).expect("alive");
        let v1 = world.version();

        let mut cache = ModelNodesCache::default();
        let first = cache.resolve(&world, root, id, model, 2).to_vec();
        assert_eq!(cache.get(v1, root, model, 2), Some(&first[..]));
        assert_eq!(cache.occupied_len(), 1);

        let slots_cap = cache.slots.capacity();
        let nodes_cap = cache.nodes.capacity();
        let occupied_cap = cache.occupied.capacity();

        // Despawn part 1 -> world version changes.
        let part1 = first[1].expect("part 1");
        world.despawn(part1).expect("alive");
        let v2 = world.version();
        assert_ne!(v2, v1);
        assert_eq!(cache.get(v2, root, model, 2), None);

        cache.sync(v2);
        assert_eq!(cache.occupied_len(), 0);
        assert!(cache.nodes.is_empty());
        assert_eq!(cache.slots.capacity(), slots_cap);
        assert_eq!(cache.nodes.capacity(), nodes_cap);
        assert_eq!(cache.occupied.capacity(), occupied_cap);
        assert_eq!(cache.get(v1, root, model, 2), None);

        let second = cache.resolve(&world, root, id, model, 2).to_vec();
        assert_eq!(second, [first[0], None]);
        assert_eq!(cache.get(v2, root, model, 2), Some(&second[..]));
    }

    #[test]
    fn in_place_model_and_parts_mismatch_never_duplicates_occupied() {
        let mut world = World::default();
        let m4 = add_model(&mut world, "m4", 4);
        let m2 = add_model(&mut world, "m2", 2);
        let m2_alt = add_model(&mut world, "m2_alt", 2);
        let m5 = add_model(&mut world, "m5", 5);
        let root = m4.spawn(&mut world, Transform::IDENTITY);
        let id = world.id(root).expect("alive");
        let version = world.version();

        let mut cache = ModelNodesCache::default();
        assert_eq!(cache.resolve(&world, root, id, m4, 4).len(), 4);
        assert_eq!(cache.occupied_len(), 1);
        assert_eq!(cache.nodes.len(), 4);

        // Smaller part count reuses span in place without appending or duplicating `occupied`.
        assert_eq!(cache.resolve(&world, root, id, m2, 2).len(), 2);
        assert_eq!(cache.occupied_len(), 1);
        assert_eq!(cache.nodes.len(), 4);
        assert_eq!(cache.slots[root.slot()].start, 0);
        assert_eq!(cache.slots[root.slot()].len, 2);
        assert!(cache.get(version, root, m4, 4).is_none());
        assert!(cache.get(version, root, m2, 2).is_some());

        // Same part count with another model reuses in place.
        assert_eq!(cache.resolve(&world, root, id, m2_alt, 2).len(), 2);
        assert_eq!(cache.occupied_len(), 1);
        assert_eq!(cache.nodes.len(), 4);
        assert_eq!(cache.slots[root.slot()].start, 0);
        assert_eq!(cache.slots[root.slot()].cap, 4);

        // Regrowing back to original capacity (`4 -> 2 -> 4`) reuses the original span in place
        // instead of orphaning it and appending to `nodes`.
        assert_eq!(cache.resolve(&world, root, id, m4, 4).len(), 4);
        assert_eq!(cache.occupied_len(), 1);
        assert_eq!(cache.nodes.len(), 4);
        assert_eq!(cache.slots[root.slot()].start, 0);
        assert_eq!(cache.slots[root.slot()].len, 4);
        assert_eq!(cache.slots[root.slot()].cap, 4);
        assert!(cache.get(version, root, m4, 4).is_some());
        assert!(cache.get(version, root, m2_alt, 2).is_none());

        // Larger part count appends to `nodes` but STILL does not duplicate `occupied`.
        assert_eq!(cache.resolve(&world, root, id, m5, 5).len(), 5);
        assert_eq!(cache.occupied_len(), 1);
        assert_eq!(cache.nodes.len(), 9);
        assert_eq!(cache.slots[root.slot()].start, 4);
        assert_eq!(cache.slots[root.slot()].len, 5);
        assert_eq!(cache.slots[root.slot()].cap, 5);
        assert!(cache.get(version, root, m5, 5).is_some());

        // Clearing via `sync` resets the occupied slot cleanly.
        cache.sync((version.0, version.1 + 1));
        assert_eq!(cache.occupied_len(), 0);
        assert_eq!(cache.slots[root.slot()].root, Entity::DEAD);
    }

    #[test]
    fn parts_zero_caches_empty_slice_and_hits() {
        let mut world = World::default();
        let empty = add_model(&mut world, "empty", 0);
        let root = empty.spawn(&mut world, Transform::IDENTITY);
        let id = world.id(root).expect("alive");
        let version = world.version();

        let mut cache = ModelNodesCache::default();
        assert_eq!(cache.resolve(&world, root, id, empty, 0), &[]);
        assert_eq!(cache.occupied_len(), 1);
        assert!(cache.nodes.is_empty());

        let rev_before = cache.rev();
        assert_eq!(cache.get(version, root, empty, 0), Some(&[][..]));
        assert_eq!(cache.resolve(&world, root, id, empty, 0), &[]);
        assert_eq!(cache.rev(), rev_before, "zero-part hit does not bump rev");
        assert_eq!(cache.get(version, root, empty, 1), None);
        assert_eq!(cache.get(version, Entity::DEAD, Model(0), 0), None);
    }
}
