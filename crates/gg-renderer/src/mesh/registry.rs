//! The meshes a game adds, the handles it draws them by, and the changes a renderer takes.

use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;

use bytemuck::NoUninit;
use gg_core::math::{Vec2, Vec3};
use gg_core::{Error, Result};

use crate::packed::{MeshletBounds, ModelMesh, PackedVertex};
use crate::shader::Shader;
#[cfg(doc)]
use crate::{Draws, Uploads};
use crate::{codes, grid, sprite};

/// A handle [`Meshes::add`] handed out, of vertex type `V`.
pub struct Mesh<V> {
    pub(crate) index: u32,
    vertex: PhantomData<fn() -> V>,
}

// By hand, so `V` needn't be `Clone` or `Debug`.
impl<V> Clone for Mesh<V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for Mesh<V> {}

impl<V> Mesh<V> {
    pub(crate) const fn new(index: u32) -> Self {
        Self {
            index,
            vertex: PhantomData,
        }
    }

    /// The order [`Meshes::add`] handed it out in, from 0 (the engine's quad's). [`MeshDraw`]s hold
    /// it.
    pub fn index(self) -> u32 {
        self.index
    }
}

impl<V> fmt::Debug for Mesh<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Mesh").field(&self.index).finish()
    }
}

/// A mesh, a shader and its parameters, as [`Draws::push`] draws them, without their types.
///
/// They are checked against each other at creation, then erased, so that one type holds any draw,
/// such as in a component. The parameters are copied in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshDraw {
    pub(crate) mesh: u32,
    pub(crate) shader: u32,
    /// Whether its shader's draws are batched ([`Shader`]'s `batched`).
    pub(super) batched: bool,
    /// Whether it draws only its mesh's fronts, as a material that isn't double-sided does.
    pub(crate) culls: bool,
    pub(crate) params: [u8; MeshDraw::MAX_PARAMS],
    /// How many bytes of `params` are used.
    pub(crate) len: u8,
}

impl MeshDraw {
    /// The most parameter bytes it holds, until materials keep parameters on the GPU. A shader
    /// taking more draws through [`Draws::push`].
    pub const MAX_PARAMS: usize = 64;

    /// A draw of `mesh` with `shader`, which reads the mesh's vertex type, given `params`.
    ///
    /// Parameters of more than [`MAX_PARAMS`](Self::MAX_PARAMS) bytes don't compile.
    pub fn new<V, P: NoUninit>(mesh: Mesh<V>, shader: Shader<V, P>, params: P) -> Self {
        const {
            assert!(
                size_of::<P>() <= MeshDraw::MAX_PARAMS,
                "a MeshDraw holds parameters of up to 64 bytes"
            )
        };
        let bytes = bytemuck::bytes_of(&params);
        let mut copy = [0; Self::MAX_PARAMS];
        copy[..bytes.len()].copy_from_slice(bytes);
        Self {
            mesh: mesh.index,
            shader: shader.index,
            batched: shader.batched,
            culls: false,
            params: copy,
            len: bytes.len() as u8,
        }
    }

    /// The same draw, of `mesh` instead, such as a skinned instance's copy of its model's mesh.
    ///
    /// `mesh` must have the same vertex type, or its draws draw nothing.
    pub fn with_mesh<V>(self, mesh: Mesh<V>) -> Self {
        Self {
            mesh: mesh.index,
            ..self
        }
    }

    /// Its batch key, if its shader writes depth or is the engine's glass shader.
    ///
    /// The key is equal for draws of one mesh and shader, and orders by shader then mesh. Opaque
    /// draws hide by depth in any order, and glass's order barely shows. So sorting by the key
    /// makes each run one instanced draw.
    pub fn batch(&self) -> Option<u64> {
        self.batched
            .then(|| (u64::from(self.shader) << 32) | u64::from(self.mesh))
    }

    pub(crate) fn params(&self) -> &[u8] {
        &self.params[..usize::from(self.len)]
    }

    /// Its parts as a snapshot keeps them, for [`from_parts`](Self::from_parts): its mesh's and
    /// shader's indices, whether it's batched ([`batch`](Self::batch)), whether it culls, and its
    /// parameters' bytes.
    #[doc(hidden)]
    pub fn parts(&self) -> (u32, u32, bool, bool, &[u8]) {
        let parts = (self.mesh, self.shader, self.batched, self.culls);
        (parts.0, parts.1, parts.2, parts.3, self.params())
    }

    /// A draw from [`parts`](Self::parts), for a renderer given the same meshes and shaders in the
    /// same order.
    ///
    /// Nothing is checked. In another renderer it draws another mesh, or nothing where its mesh,
    /// shader and parameters don't fit each other. A draw from untrusted parts must pass
    /// [`check`](Self::check) before it's drawn, because its shader and what its parameters name
    /// are trusted. `None` for parameters over [`MAX_PARAMS`](Self::MAX_PARAMS) bytes.
    #[doc(hidden)]
    pub fn from_parts(
        mesh: u32,
        shader: u32,
        batched: bool,
        culls: bool,
        params: &[u8],
    ) -> Option<Self> {
        let mut copy = [0; Self::MAX_PARAMS];
        copy.get_mut(..params.len())?.copy_from_slice(params);
        Some(Self {
            mesh,
            shader,
            batched,
            culls,
            params: copy,
            len: params.len() as u8,
        })
    }
}

/// A mesh's level of detail: whole triangles of its indices.
///
/// A level draws in place of the mesh's triangles when the mesh is small enough on screen that the
/// level's surface strays from the mesh's by at most a pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lod {
    /// Where its indices start in the mesh's.
    pub start: u32,
    /// Three per triangle.
    pub count: u32,
    /// How far its surface may stray from level 0's, in the mesh's units.
    pub error: f32,
}

/// The most levels of detail a mesh has, level 0 among them.
pub const MAX_LEVELS: usize = 8;

/// A mesh's levels of detail, finest first, and the sphere round its vertices that picks among
/// them.
///
/// The sphere also culls. Level 0 is the mesh itself, usually of error 0. Errors never decrease.
/// Levels may share indices.
#[derive(Clone, Debug, PartialEq)]
pub struct Lods {
    /// Finest first, at most [`MAX_LEVELS`].
    pub levels: Vec<Lod>,
    /// The center of a sphere holding every vertex, in the mesh's space.
    pub center: Vec3,
    /// How near the camera the mesh can reach.
    ///
    /// A radius larger than the tightest keeps finer levels farther out, and draws unseen meshes. A
    /// smaller one leaves out draws a view sees.
    pub radius: f32,
}

impl Lods {
    /// One level of all `indices`, in an infinite sphere, because [`Meshes::add`] can't read vertex
    /// positions.
    pub(super) fn whole(indices: usize) -> Self {
        let level = Lod {
            start: 0,
            count: indices as u32,
            error: 0.0,
        };
        Self {
            levels: vec![level],
            center: Vec3::ZERO,
            radius: f32::INFINITY,
        }
    }
}

/// The meshes a renderer draws, the engine's quad (for sprites) first.
///
/// Handles come at once. [`Uploads::take`] takes the data, frames stream it within their budget,
/// and a mesh draws once its data is there. Replacements and removals follow in order. A renderer
/// draws only one `Meshes`' meshes.
pub struct Meshes {
    /// Added, replaced or removed since last taken, in order.
    pub(crate) changes: Vec<Change>,
    count: u32,
    /// Their handles are never given out again.
    removed: HashSet<u32>,
    /// Each mesh's bounding sphere, by handle: center and radius in its own space.
    ///
    /// `None` without a finite sphere, or once removed.
    spheres: Vec<Option<(Vec3, f32)>>,
    /// Each mesh's box, by handle: least and most corners in its own space.
    ///
    /// A mesh has one only where its vertices' positions are read: a model's mesh, unskinned.
    /// `None` for the rest, or once removed.
    boxes: Vec<Option<[Vec3; 2]>>,
    /// The engine's grid mesh, added when first asked for.
    grid: Option<u32>,
}

/// A change [`Uploads::take`] carries to a renderer.
pub(crate) enum Change {
    /// A mesh added, or replaced.
    Added(Added),
    /// By index.
    Removed(u32),
}

pub(crate) struct Added {
    pub(super) index: u32,
    /// Whether it replaces a mesh a renderer has, rather than adding one after them.
    pub(super) replacement: bool,
    pub(super) name: String,
    pub(super) vertices: Vec<u8>,
    pub(super) vertex_size: usize,
    pub(super) indices: Vec<u32>,
    pub(super) lods: Lods,
    /// A model's mesh's meshlets, if any: what culls each meshlet, and each level's meshlets.
    pub(super) meshlets: Option<MeshletParts>,
    /// A skinned model's mesh's vertex count. The skin pass moves these vertices.
    pub(super) skinned: Option<u32>,
    /// A model's mesh's positions. The path tracer reads them in place. Boxed to keep changes
    /// small.
    pub(super) positions: Option<Box<Positions>>,
}

/// A model mesh's packed positions, as acceleration structures read them in place.
///
/// There are `count` of them, from the buffer's first vertex, after the header. Each is at
/// `offset + step * counts`. `mean_tri_area` is the mean LOD-0 triangle area in mesh space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Positions {
    pub(crate) offset: Vec3,
    pub(crate) step: f32,
    pub(crate) count: u32,
    pub(crate) mean_tri_area: f32,
}

/// Computes the mean LOD-0 triangle area of `model` in mesh space.
///
/// Uses `f64` accumulation over quantized vertex positions scaled by `packing.step`. Returns `0.0`
/// if LOD 0 has no triangles or the result is not finite.
pub(crate) fn mean_tri_area(model: &ModelMesh) -> f32 {
    let Some(lod0) = model.lods.levels.first() else {
        return 0.0;
    };
    let start = lod0.start as usize;
    let triangles = lod0.count as usize / 3;
    if triangles == 0 {
        return 0.0;
    }
    let Some(indices) = model.indices.get(start..start + triangles * 3) else {
        return 0.0;
    };
    let step = f64::from(model.packing.step);
    let mut area_steps_sq = 0.0f64;
    for tri in indices.as_chunks::<3>().0 {
        let [Some(a), Some(b), Some(c)] = [
            model.vertices.get(tri[0] as usize),
            model.vertices.get(tri[1] as usize),
            model.vertices.get(tri[2] as usize),
        ] else {
            return 0.0;
        };
        let a = a.position.map(f64::from);
        let b = b.position.map(f64::from);
        let c = c.position.map(f64::from);
        let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let cx = ab[1] * ac[2] - ab[2] * ac[1];
        let cy = ab[2] * ac[0] - ab[0] * ac[2];
        let cz = ab[0] * ac[1] - ab[1] * ac[0];
        area_steps_sq += 0.5 * (cx * cx + cy * cy + cz * cz).sqrt();
    }
    let mean = (area_steps_sq * step * step / triangles as f64) as f32;
    if mean.is_finite() { mean } else { 0.0 }
}

/// What culls a mesh's meshlets, kept apart from its buffer.
///
/// It is their bounds, and each level's meshlets ([`Meshlets::levels`](crate::Meshlets::levels)).
pub(crate) struct MeshletParts {
    pub(super) bounds: Vec<MeshletBounds>,
    pub(super) levels: Vec<[u32; 2]>,
}

impl Added {
    /// Model mesh `model`, named `name`, of handle `index`.
    fn model(index: u32, replacement: bool, name: &str, model: &ModelMesh) -> Self {
        let meshlets = &model.meshlets;
        let vertices =
            u32::try_from(model.vertices.len()).expect("a mesh's vertices have 32-bit indices");
        Self {
            index,
            replacement,
            name: name.to_owned(),
            vertices: model.bytes(),
            vertex_size: size_of::<PackedVertex>(),
            indices: model.indices.clone(),
            lods: model.lods.clone(),
            meshlets: (!meshlets.meshlets.is_empty()).then(|| MeshletParts {
                bounds: model.meshlet_bounds(),
                levels: meshlets.levels.clone(),
            }),
            skinned: (!model.skin.is_empty()).then_some(vertices),
            positions: Some(Box::new(Positions {
                offset: model.packing.offset,
                step: model.packing.step,
                count: vertices,
                mean_tri_area: mean_tri_area(model),
            })),
        }
    }
}

impl Meshes {
    /// How many meshes it has handed out: the next index.
    ///
    /// The quad and, once asked for, the grid are among them.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// How many handed out aren't removed, for the engine's tests.
    #[doc(hidden)]
    pub fn kept(&self) -> u32 {
        self.count - self.removed.len() as u32
    }

    /// The sphere round `draw`'s mesh's vertices: center and radius in the mesh's space.
    ///
    /// It is readable before the mesh streams. `None` if infinite (a mesh added without levels) or
    /// removed.
    pub fn sphere_of(&self, draw: &MeshDraw) -> Option<(Vec3, f32)> {
        self.spheres.get(draw.mesh as usize).copied().flatten()
    }

    /// The box round `draw`'s mesh's vertices as they unpack: least and most corners in the mesh's
    /// space.
    ///
    /// It is readable before the mesh streams. Only a model's mesh, unskinned, has one, because a
    /// skinned mesh's clips move its vertices. `None` for the rest, or if removed.
    pub fn box_of(&self, draw: &MeshDraw) -> Option<[Vec3; 2]> {
        self.boxes.get(draw.mesh as usize).copied().flatten()
    }

    /// Keeps `lods`' sphere and the box `corners` for mesh `index`, unless removed.
    fn keep_bounds(&mut self, index: u32, lods: &Lods, corners: Option<[Vec3; 2]>) {
        if self.removed.contains(&index) {
            return;
        }
        let sphere = lods
            .radius
            .is_finite()
            .then_some((lods.center, lods.radius));
        match self.spheres.get_mut(index as usize) {
            Some(kept) => {
                *kept = sphere;
                self.boxes[index as usize] = corners;
            }
            None => {
                debug_assert_eq!(self.spheres.len(), index as usize, "handles come in order");
                self.spheres.push(sphere);
                self.boxes.push(corners);
            }
        }
    }

    /// The engine's grid mesh: a unit square of four triangles from its center.
    ///
    /// It's added when first asked for. So a renderer without grids uploads nothing for it, and
    /// games' handles come where they would have.
    pub(crate) fn grid(&mut self) -> Mesh<Vec2> {
        let index = match self.grid {
            Some(index) => index,
            None => {
                let mesh = (self.add("grid", &grid::SQUARE, &grid::FAN))
                    .expect("the square is four whole triangles of its own corners");
                *self.grid.insert(mesh.index)
            }
        };
        Mesh::new(index)
    }

    /// The engine's meshes added so far, each with its name and index.
    ///
    /// Each is added when first asked for. [`Shaders::engine`](crate::Shaders::engine) gives the
    /// engine's shaders the same way.
    pub fn engine(&self) -> impl Iterator<Item = (&'static str, u32)> + use<> {
        self.grid.map(|index| ("grid", index)).into_iter()
    }

    /// Adds the engine's mesh `name` (as [`engine`](Self::engine) names it), unless it's added
    /// already.
    ///
    /// It adds the mesh as a draw first asking for it would. Gives its index. `None` for no such
    /// name.
    pub fn add_engine(&mut self, name: &str) -> Option<u32> {
        (name == "grid").then(|| self.grid().index)
    }

    /// Adds a mesh of triangles, three of `indices` each, indexing `vertices`.
    ///
    /// `name` names it in errors and captures. Shaders for `V` draw it
    /// ([`Shaders::add`](crate::Shaders::add)). It has one level of detail and no sphere, because
    /// this can't read positions. So it's never culled.
    ///
    /// Fails with `renderer.bad_mesh` for no triangles, partial triangles, or an index past
    /// `vertices`.
    pub fn add<V: NoUninit>(
        &mut self,
        name: &str,
        vertices: &[V],
        indices: &[u32],
    ) -> Result<Mesh<V>> {
        check(name, vertices, indices)?;
        Ok(self.push(name, vertices, indices, Lods::whole(indices.len())))
    }

    /// Adds a mesh like [`add`](Self::add), with `lods`' levels of detail among `indices`, in one
    /// GPU buffer.
    ///
    /// Each draw uses the coarsest level whose error spans at most a pixel, or level 0 if the
    /// sphere reaches the camera's plane. An opaque draw whose sphere is outside a view isn't drawn
    /// there. So a shader moving vertices out of the sphere may lose them.
    ///
    /// Fails with `renderer.bad_mesh` when `add` would, or if:
    ///
    /// - `lods` has no levels, or over [`MAX_LEVELS`];
    /// - a level is empty, of partial triangles or past `indices`;
    /// - an error is negative, not finite or below the last's;
    /// - the center is not finite;
    /// - the radius is negative or not finite.
    pub fn add_lods<V: NoUninit>(
        &mut self,
        name: &str,
        vertices: &[V],
        indices: &[u32],
        lods: Lods,
    ) -> Result<Mesh<V>> {
        check(name, vertices, indices)?;
        check_lods(name, indices, &lods)?;
        Ok(self.push(name, vertices, indices, lods))
    }

    /// Adds a model's mesh like [`add_lods`](Self::add_lods), its vertices packed for the model
    /// shaders.
    ///
    /// Where it's opaque, views cull and draw it by its meshlets, if any ([`ModelMesh`]). Elsewhere
    /// they draw it by its indices.
    ///
    /// Fails with `renderer.bad_mesh` when [`ModelMesh::check`] fails.
    pub fn add_model(&mut self, name: &str, mesh: &ModelMesh) -> Result<Mesh<PackedVertex>> {
        mesh.check(name)?;
        let index = self.count;
        self.count += 1;
        self.keep_bounds(index, &mesh.lods, mesh.unskinned_box());
        self.changes
            .push(Change::Added(Added::model(index, false, name, mesh)));
        Ok(Mesh::new(index))
    }

    /// Hands out the next handle, for a mesh `check` passed.
    fn push<V: NoUninit>(
        &mut self,
        name: &str,
        vertices: &[V],
        indices: &[u32],
        lods: Lods,
    ) -> Mesh<V> {
        let index = self.count;
        self.count += 1;
        self.keep_bounds(index, &lods, None);
        self.changes.push(Change::Added(Added {
            index,
            replacement: false,
            name: name.to_owned(),
            vertices: bytemuck::cast_slice(vertices).to_vec(),
            vertex_size: size_of::<V>(),
            indices: indices.to_vec(),
            lods,
            meshlets: None,
            skinned: None,
            positions: None,
        }));
        Mesh::new(index)
    }

    /// Puts `vertices` and `indices` (as [`add`](Self::add) takes them) in place of `mesh`'s,
    /// keeping its handle and one level of detail.
    ///
    /// Draws show the old triangles until the new ones stream. The new ones replace any still
    /// waiting. A removed mesh stays removed.
    ///
    /// Fails with `renderer.bad_mesh` when `add` would, leaving the mesh as it was.
    ///
    /// # Panics
    ///
    /// - If `mesh` isn't one of these meshes (another `Meshes`' handles can be past them).
    pub fn replace<V: NoUninit>(
        &mut self,
        name: &str,
        mesh: Mesh<V>,
        vertices: &[V],
        indices: &[u32],
    ) -> Result<()> {
        self.replace_with(name, mesh, vertices, indices, None)
    }

    /// [`replace`](Self::replace), with levels of detail as [`add_lods`](Self::add_lods) takes
    /// them.
    ///
    /// Fails with `renderer.bad_mesh` when `add_lods` would, leaving the mesh as it was.
    ///
    /// # Panics
    ///
    /// - If `mesh` isn't one of these meshes (another `Meshes`' handles can be past them).
    pub fn replace_lods<V: NoUninit>(
        &mut self,
        name: &str,
        mesh: Mesh<V>,
        vertices: &[V],
        indices: &[u32],
        lods: Lods,
    ) -> Result<()> {
        self.replace_with(name, mesh, vertices, indices, Some(lods))
    }

    /// Replaces `mesh`'s triangles with `lods`' levels, or one of all `indices`
    /// ([`replace_lods`](Self::replace_lods), [`replace`](Self::replace)).
    fn replace_with<V: NoUninit>(
        &mut self,
        name: &str,
        mesh: Mesh<V>,
        vertices: &[V],
        indices: &[u32],
        lods: Option<Lods>,
    ) -> Result<()> {
        assert!(
            mesh.index < self.count,
            "mesh {name:?} replaces one of another `Meshes`"
        );
        check(name, vertices, indices)?;
        if let Some(lods) = &lods {
            check_lods(name, indices, lods)?;
        }
        let lods = lods.unwrap_or_else(|| Lods::whole(indices.len()));
        self.keep_bounds(mesh.index, &lods, None);
        self.replace_added(Added {
            index: mesh.index,
            replacement: true,
            name: name.to_owned(),
            vertices: bytemuck::cast_slice(vertices).to_vec(),
            vertex_size: size_of::<V>(),
            indices: indices.to_vec(),
            lods,
            meshlets: None,
            skinned: None,
            positions: None,
        });
        Ok(())
    }

    /// [`replace_lods`](Self::replace_lods), with a model's mesh as [`add_model`](Self::add_model)
    /// takes it.
    ///
    /// Fails with `renderer.bad_mesh` when `add_model` would, leaving the mesh as it was.
    ///
    /// # Panics
    ///
    /// - If `mesh` isn't one of these meshes (another `Meshes`' handles can be past them).
    pub fn replace_model(
        &mut self,
        name: &str,
        mesh: Mesh<PackedVertex>,
        model: &ModelMesh,
    ) -> Result<()> {
        assert!(
            mesh.index < self.count,
            "mesh {name:?} replaces one of another `Meshes`"
        );
        model.check(name)?;
        self.keep_bounds(mesh.index, &model.lods, model.unskinned_box());
        self.replace_added(Added::model(mesh.index, true, name, model));
        Ok(())
    }

    /// Queues `added`, a replacement, unless the mesh was removed.
    ///
    /// It takes the place of any of the mesh's additions still waiting.
    fn replace_added(&mut self, added: Added) {
        if self.removed.contains(&added.index) {
            return;
        }
        let waiting = (self.changes.iter_mut()).find_map(|change| match change {
            Change::Added(waiting) if waiting.index == added.index => Some(waiting),
            _ => None,
        });
        match waiting {
            Some(waiting) => {
                waiting.vertices = added.vertices;
                waiting.indices = added.indices;
                waiting.lods = added.lods;
                waiting.meshlets = added.meshlets;
                waiting.skinned = added.skinned;
                waiting.positions = added.positions;
            }
            None => self.changes.push(Change::Added(added)),
        }
    }

    /// Removes `mesh`. Returns whether it wasn't already removed.
    ///
    /// Its draws draw nothing from the frame that takes the removal. Unstreamed data is dropped,
    /// and its buffers go once the GPU is done with them. Its handle is never reused, so a stale
    /// one (in a world or snapshot) never draws another mesh.
    ///
    /// # Panics
    ///
    /// - If `mesh` isn't one of these meshes (another `Meshes`' handles can be past them).
    pub fn remove<V>(&mut self, mesh: Mesh<V>) -> bool {
        self.remove_index(mesh.index)
    }

    /// [`remove`](Self::remove) by index, at any vertex type, for the engine's restores.
    ///
    /// Restores hold meshes by index, like snapshots.
    ///
    /// # Panics
    ///
    /// - If `index` is past the meshes handed out.
    #[doc(hidden)]
    pub fn remove_index(&mut self, index: u32) -> bool {
        assert!(
            index < self.count,
            "mesh {index} is one of another `Meshes`"
        );
        let removed = self.removed.insert(index);
        if removed {
            self.spheres[index as usize] = None;
            self.boxes[index as usize] = None;
            self.changes.push(Change::Removed(index));
        }
        removed
    }
}

/// Checks that `indices` are whole triangles of `vertices` ([`Meshes::add`]).
pub(crate) fn check<V>(name: &str, vertices: &[V], indices: &[u32]) -> Result<()> {
    // Vulkan's buffers hold at least a byte.
    const { assert!(size_of::<V>() > 0, "a vertex type has a size") };
    let bad = |problem: String| bad_mesh(name, problem);
    if indices.is_empty() {
        return Err(bad("has no triangles".to_owned()));
    }
    if !indices.len().is_multiple_of(3) {
        return Err(bad(format!(
            "has {} indices, not three for each triangle",
            indices.len()
        )));
    }
    if let Some(index) = indices.iter().find(|&&i| i as usize >= vertices.len()) {
        return Err(bad(format!(
            "has index {index}, past its {} vertices",
            vertices.len()
        )));
    }
    Ok(())
}

/// Checks `lods` against `indices` as [`Meshes::add_lods`] says.
pub(crate) fn check_lods(name: &str, indices: &[u32], lods: &Lods) -> Result<()> {
    let bad = |problem: String| bad_mesh(name, problem);
    if lods.levels.is_empty() {
        return Err(bad("has no levels of detail".to_owned()));
    }
    if lods.levels.len() > MAX_LEVELS {
        return Err(bad(format!(
            "has {} levels of detail, past the {MAX_LEVELS} a mesh has at most",
            lods.levels.len()
        )));
    }
    // 0 for level 0, since an error may not be negative.
    let mut finer = 0.0;
    for (i, lod) in lods.levels.iter().enumerate() {
        let Lod {
            start,
            count,
            error,
        } = *lod;
        let end = u64::from(start) + u64::from(count);
        if end > indices.len() as u64 {
            return Err(bad(format!(
                "has level {i} from index {start} to {end}, past its {} indices",
                indices.len()
            )));
        }
        if count == 0 {
            return Err(bad(format!("has level {i} without triangles")));
        }
        if !count.is_multiple_of(3) {
            return Err(bad(format!(
                "has level {i} with {count} indices, not three for each triangle"
            )));
        }
        if !(error.is_finite() && error >= 0.0) {
            return Err(bad(format!(
                "has level {i} with error {error}, not a finite distance of 0 or more"
            )));
        }
        if error < finer {
            return Err(bad(format!(
                "has level {i} with error {error}, less than the {finer} of the level before"
            )));
        }
        finer = error;
    }
    if !lods.center.is_finite() {
        return Err(bad(format!("has a sphere centered at {}", lods.center)));
    }
    if !(lods.radius.is_finite() && lods.radius >= 0.0) {
        return Err(bad(format!(
            "has a sphere of radius {}, not a finite length of 0 or more",
            lods.radius
        )));
    }
    Ok(())
}

/// The error for mesh `name`, with `problem` a phrase following its name.
pub(crate) fn bad_mesh(name: &str, problem: String) -> Error {
    Error::new(codes::RENDERER_BAD_MESH, format!("mesh {name:?} {problem}"))
}

impl Default for Meshes {
    fn default() -> Self {
        let mut meshes = Self {
            changes: Vec::new(),
            count: 0,
            removed: HashSet::new(),
            spheres: Vec::new(),
            boxes: Vec::new(),
            grid: None,
        };
        let quad = meshes
            .add("quad", &sprite::CORNERS, &sprite::INDICES)
            .expect("the quad is whole triangles of its own corners");
        assert_eq!(quad.index, sprite::QUAD.index, "the quad comes first");
        meshes
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{Vec2, Vec3, Vec4};

    use super::*;
    use crate::ModelVertex;

    fn vertex(position: Vec3) -> ModelVertex {
        ModelVertex {
            position,
            uv: Vec2::ZERO,
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::X,
        }
    }

    #[test]
    fn mean_tri_area_computes_lod0_average_area() {
        // Unit square (area 1.0) split into two triangles (mean area 0.5), offset far from origin.
        let origin = Vec3::new(100.0, -50.0, 25.0);
        let corners = [
            vertex(origin),
            vertex(origin + Vec3::X),
            vertex(origin + Vec3::new(1.0, 1.0, 0.0)),
            vertex(origin + Vec3::Y),
        ];
        let model =
            ModelMesh::pack("quad", &corners, vec![0, 1, 2, 0, 2, 3], Vec::new()).expect("packs");
        let area = mean_tri_area(&model);
        assert!((area - 0.5).abs() < 1e-3, "got {area}");

        // LOD 1 triangles do not bias LOD 0 mean area: LOD 0 is one 4x2 right triangle (area 4),
        // LOD 1 is a 1x1 right triangle (area 0.5).
        let verts = [
            vertex(Vec3::ZERO),
            vertex(Vec3::new(4.0, 0.0, 0.0)),
            vertex(Vec3::new(0.0, 2.0, 0.0)),
            vertex(Vec3::new(1.0, 0.0, 0.0)),
            vertex(Vec3::new(0.0, 1.0, 0.0)),
        ];
        let lods = vec![
            Lod {
                start: 0,
                count: 3,
                error: 0.0,
            },
            Lod {
                start: 3,
                count: 3,
                error: 1.0,
            },
        ];
        let multi = ModelMesh::pack("multi", &verts, vec![0, 1, 2, 0, 3, 4], lods).expect("packs");
        let area = mean_tri_area(&multi);
        assert!((area - 4.0).abs() < 1e-2, "got {area}");

        // Degenerate collinear triangle has 0 area.
        let flat = [
            vertex(Vec3::ZERO),
            vertex(Vec3::X),
            vertex(Vec3::new(2.0, 0.0, 0.0)),
        ];
        let degen = ModelMesh::pack("degen", &flat, vec![0, 1, 2], Vec::new()).expect("packs");
        assert_eq!(mean_tri_area(&degen), 0.0);
    }
}
