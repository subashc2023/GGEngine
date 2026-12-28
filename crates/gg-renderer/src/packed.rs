//! Models' meshes as the GPU holds them.
//!
//! Each vertex packs into 8- and 16-bit fields: 24 bytes, where a [`ModelVertex`] takes 64. The
//! model shaders unpack them. A model's mesh has its levels cut into meshlets of up to
//! [`MAX_MESHLET_VERTICES`] vertices and [`MAX_MESHLET_TRIANGLES`] triangles as it's packed. Each
//! meshlet has a bounding sphere and a normal cone, and views cull it by them.
//!
//! A mesh's buffer holds, in order, each part starting at a word:
//!
//! 1. A [`Header`], in two vertices' room: how its vertices unpack, and where its other parts are.
//! 2. Its vertices.
//! 3. If it has meshlets: each one's [`GpuMeshlet`], their vertices' indices among the mesh's, and
//!    a word a triangle ([`triangle_words`]).
//! 4. Or, if it's skinned: each vertex's [`SkinVertex`]. Skinning keeps a mesh from being cut into
//!    meshlets.
//!
//! Shaders reach every part through the buffer's address. See how `shaders/model.slang` and
//! `shaders/skin.slang` read them.

use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::math::{BVec3, Vec2, Vec3, linear_to_srgb};

use crate::mesh::{bad_mesh, check, check_lods};
use crate::{Lod, Lods, ModelVertex, ShaderData};

/// The most vertices a meshlet has.
///
/// It is NVIDIA's recommended mesh shader output, and meshoptimizer's README's. It is
/// `MAX_VERTICES` in `shaders/model.slang`.
pub const MAX_MESHLET_VERTICES: u32 = 64;

/// The most triangles a meshlet has: 124, not NVIDIA's 126, because meshoptimizer takes a multiple
/// of 4.
///
/// It is `MAX_TRIANGLES` in `shaders/model.slang`.
pub const MAX_MESHLET_TRIANGLES: u32 = 124;

/// A model mesh's vertex as the GPU holds it.
///
/// `PackedVertex` in `shaders/model.slang` unpacks it to a [`ModelVertex`]'s fields, within the
/// precision they're kept at.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ShaderData)]
pub struct PackedVertex {
    /// In steps of its mesh's [`Packing::step`] from its offset.
    pub position: [u16; 3],
    /// Its bitangent's sign, its tangent's W: 1 or -1.
    pub sign: i16,
    /// Its normal and tangent, each kept within a few thousandths of a degree.
    ///
    /// Each is a unit vector folded onto an octahedron and unfolded onto a square. Its two
    /// coordinates are signed 16-bit fractions of 1 (Cigolle et al., "A Survey of Efficient
    /// Representations for Independent Unit Vectors", 2014).
    pub normal: [i16; 2],
    pub tangent: [i16; 2],
    /// Its texture coordinates, as unsigned 16-bit fractions of its mesh's box of them
    /// ([`Packing`]).
    pub uv: [u16; 2],
    /// Unsigned 8-bit fractions of 1: red, green and blue sRGB-encoded, and alpha linear.
    ///
    /// The sRGB encoding keeps dark colors apart.
    pub color: [u8; 4],
}

const _: () = {
    assert!(size_of::<PackedVertex>() == 24);
    assert!(offset_of!(PackedVertex, position) == 0);
    assert!(offset_of!(PackedVertex, sign) == 6);
    assert!(offset_of!(PackedVertex, normal) == 8);
    assert!(offset_of!(PackedVertex, tangent) == 12);
    assert!(offset_of!(PackedVertex, uv) == 16);
    assert!(offset_of!(PackedVertex, color) == 20);
};

/// A skinned vertex's joints and weights, after its mesh's vertices in the buffer.
///
/// It is `SkinVertex` in `shaders/skin.slang`. Each frame, the renderer moves the vertex to where
/// its joints carry it, each joint as drawn that frame and by its weight.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, NoUninit)]
pub struct SkinVertex {
    /// Indices into the joint matrices a frame gives its mesh
    /// ([`Draws::skin`](crate::Draws::skin)).
    pub joints: [u16; 4],
    /// Unsigned 16-bit fractions of 1 that add up to 1 within their rounding.
    ///
    /// A vertex whose weights add up to 0 stays where it is.
    pub weights: [u16; 4],
}

const _: () = {
    assert!(size_of::<SkinVertex>() == 16);
    assert!(offset_of!(SkinVertex, joints) == 0);
    assert!(offset_of!(SkinVertex, weights) == 8);
};

impl SkinVertex {
    /// A vertex moved by `joints` by `weights`.
    ///
    /// The weights are scaled to add up to 1, as glTF's nearly do, and each is rounded to 16 bits.
    /// Weights that aren't finite, or are below 0, count as 0. So a vertex whose weights add up to
    /// 0 stays put.
    pub fn new(joints: [u16; 4], weights: [f32; 4]) -> Self {
        let weights = weights.map(|weight| {
            if weight.is_finite() {
                weight.max(0.0)
            } else {
                0.0
            }
        });
        let total: f32 = weights.iter().sum();
        let weights = if total > 0.0 && total.is_finite() {
            weights.map(|weight| (weight / total * 65_535.0).round() as u16)
        } else {
            [0; 4]
        };
        Self { joints, weights }
    }
}

/// How a mesh's [`PackedVertex`]es unpack: position is `offset + step * position`, and texture
/// coordinates are `uv_offset + uv_scale * uv`.
///
/// `step` is the least power of two that spans the mesh's longest side in 65,534 steps. `offset`
/// is a multiple of it. So meshes within a factor of two in size share one grid. An edge that two
/// of them share keeps its ends together. Boxes fitted to each mesh would round those ends apart.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
pub struct Packing {
    pub offset: Vec3,
    pub step: f32,
    pub uv_offset: Vec2,
    pub uv_scale: Vec2,
}

const _: () = {
    assert!(size_of::<Packing>() == 32);
    assert!(offset_of!(Packing, offset) == 0);
    assert!(offset_of!(Packing, step) == 12);
    assert!(offset_of!(Packing, uv_offset) == 16);
    assert!(offset_of!(Packing, uv_scale) == 24);
};

/// What a mesh's buffer starts with: `Header` in `shaders/model.slang`.
///
/// It holds the mesh's [`Packing`], and where its meshlets' parts and its [`SkinVertex`]es start.
/// Those starts are in words from the buffer's start, 0 for none. It takes two vertices' room, so
/// the vertices follow it in place.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
struct Header {
    packing: Packing,
    meshlets: u32,
    meshlet_vertices: u32,
    triangles: u32,
    skin: u32,
}

/// How many vertices' room a [`Header`] takes: `HEADER` in `shaders/model.slang`.
pub(crate) const HEADER_VERTICES: usize = 2;

const _: () = {
    assert!(size_of::<Header>() == HEADER_VERTICES * size_of::<PackedVertex>());
    assert!(size_of::<Header>() == 48);
    assert!(offset_of!(Header, packing) == 0);
    assert!(offset_of!(Header, meshlets) == 32);
    assert!(offset_of!(Header, meshlet_vertices) == 36);
    assert!(offset_of!(Header, triangles) == 40);
    assert!(offset_of!(Header, skin) == 44);
};

/// What draws a meshlet, in a mesh's buffer: `Meshlet` in `shaders/model.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, NoUninit)]
struct GpuMeshlet {
    vertices: u32,
    vertex_count: u32,
    /// In words from the start of the mesh's triangles.
    triangles: u32,
    triangle_count: u32,
}

const _: () = {
    assert!(size_of::<GpuMeshlet>() == 16);
    assert!(offset_of!(GpuMeshlet, vertices) == 0);
    assert!(offset_of!(GpuMeshlet, vertex_count) == 4);
    assert!(offset_of!(GpuMeshlet, triangles) == 8);
    assert!(offset_of!(GpuMeshlet, triangle_count) == 12);
};

/// What culls a meshlet, in the renderer's table of them: `MeshletBounds` in `shaders/meshlets.slang`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
pub(crate) struct MeshletBounds {
    center: Vec3,
    radius: f32,
    /// [`Meshlet::cone`]'s bytes, the axis's X lowest.
    cone: u32,
    pub(crate) triangles: u32,
}

const _: () = {
    assert!(size_of::<MeshletBounds>() == 24);
    assert!(offset_of!(MeshletBounds, center) == 0);
    assert!(offset_of!(MeshletBounds, radius) == 12);
    assert!(offset_of!(MeshletBounds, cone) == 16);
    assert!(offset_of!(MeshletBounds, triangles) == 20);
};

/// Some of a mesh's triangles, of few vertices. Views cull and draw them apart from the rest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meshlet {
    /// Its first vertex in [`Meshlets::vertices`], and how many it has, 1 to
    /// [`MAX_MESHLET_VERTICES`].
    pub vertices: u32,
    pub vertex_count: u32,
    /// Its first triangle in [`Meshlets::triangles`], and how many, 1 to [`MAX_MESHLET_TRIANGLES`].
    ///
    /// A triangle is three bytes, each a corner's place among the meshlet's vertices. Triangles
    /// wind like the mesh's.
    pub triangles: u32,
    pub triangle_count: u32,
    /// The center of a sphere round its triangles, in the mesh's space, and its radius.
    pub center: Vec3,
    pub radius: f32,
    /// The cone its triangles face within, in bytes, as meshoptimizer's `meshopt_Bounds` gives it.
    ///
    /// The bytes are its axis's X, Y and Z, then its cutoff. Each is a signed fraction of 127,
    /// rounded so the cone holds every triangle's normal. Let `d` be the way from the camera to the
    /// sphere's center. Where `dot(d, axis) >= cutoff * length(d) + radius`, the camera sees only
    /// backs. A cutoff of 127 holds for no camera.
    pub cone: [i8; 4],
}

/// A mesh's meshlets, each level cut into its own.
///
/// A mesh drawn whole has none, such as a skinned one or one whose material blends.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meshlets {
    pub meshlets: Vec<Meshlet>,
    /// Indices among the mesh's vertices.
    pub vertices: Vec<u32>,
    /// A byte per corner.
    pub triangles: Vec<u8>,
    /// Each level's first meshlet and count, in the mesh's levels' order.
    pub levels: Vec<[u32; 2]>,
}

/// A model's mesh as the GPU draws it.
///
/// It holds packed vertices, triangle indices, and levels of detail among them with the sphere
/// round its vertices. It also holds meshlets if they were cut. A skinned mesh has no
/// meshlets; it holds what moves each vertex instead.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelMesh {
    pub packing: Packing,
    pub vertices: Vec<PackedVertex>,
    /// Three per triangle, into `vertices`.
    pub indices: Vec<u32>,
    pub lods: Lods,
    pub meshlets: Meshlets,
    /// For a skinned mesh, what moves each of `vertices`. Empty for the rest.
    ///
    /// A skinned mesh's packing and sphere hold its vertices wherever its clips take them
    /// ([`pack_skinned`](Self::pack_skinned)).
    pub skin: Vec<SkinVertex>,
}

impl ModelMesh {
    /// Packs mesh `name`'s `vertices`, with `indices` and `levels` among them.
    ///
    /// Without `levels`, it packs one level of all the indices. The mesh gets the sphere round its
    /// vertices as they unpack, and views cull it by that sphere. It gets no meshlets, which are
    /// cut after packing. Nothing else is checked: [`Meshes::add_model`] checks it.
    ///
    /// A coordinate that isn't finite packs as its axis's least finite one. A normal or tangent
    /// that isn't a finite vector of some length packs as +Z or +X. No mesh the engine reads has
    /// them, and such a vertex draws nothing sensible either way. A tangent along its normal packs
    /// square to it, because the model shaders' tangent space needs that.
    ///
    /// Fails with `renderer.bad_mesh` for vertices its grid can't reach within an f32. Those would
    /// unpack to coordinates that aren't finite. Examples: one at -f32::MAX beside one at 0, from
    /// an offset of -2^128; or one at f32::MAX beside one at 0, at 2^128.
    ///
    /// [`Meshes::add_model`]: crate::Meshes::add_model
    pub fn pack(
        name: &str,
        vertices: &[ModelVertex],
        indices: Vec<u32>,
        levels: Vec<Lod>,
    ) -> Result<Self> {
        Self::pack_within(name, vertices, indices, levels, None)
    }

    /// Packs `vertices` like [`pack`](Self::pack), as a skinned mesh moved by `skin`.
    ///
    /// Its grid and sphere hold the vertices and also `reach`, a box given by its least and
    /// greatest corners. So vertices skinned within the box pack too, and views cull the mesh
    /// there.
    ///
    /// Fails like `pack`, for vertices or a box its grid can't reach.
    ///
    /// # Panics
    ///
    /// - If `skin` isn't as many as `vertices`.
    pub fn pack_skinned(
        name: &str,
        vertices: &[ModelVertex],
        indices: Vec<u32>,
        levels: Vec<Lod>,
        skin: Vec<SkinVertex>,
        reach: [Vec3; 2],
    ) -> Result<Self> {
        assert_eq!(skin.len(), vertices.len(), "a skinned vertex each");
        let mut mesh = Self::pack_within(name, vertices, indices, levels, Some(reach))?;
        mesh.skin = skin;
        Ok(mesh)
    }

    /// [`pack`](Self::pack), with the grid and sphere also holding `reach`, if given.
    fn pack_within(
        name: &str,
        vertices: &[ModelVertex],
        indices: Vec<u32>,
        levels: Vec<Lod>,
        reach: Option<[Vec3; 2]>,
    ) -> Result<Self> {
        let corners: Vec<Vec3> = (reach.into_iter())
            .flat_map(|[low, high]| {
                (0..8).map(move |corner: u32| {
                    let pick = BVec3::new(corner & 1 != 0, corner & 2 != 0, corner & 4 != 0);
                    Vec3::select(pick, high, low)
                })
            })
            .collect();
        let points = (vertices.iter().map(|v| v.position)).chain(corners.iter().copied());
        let (offset, step) = grid(bounds(points.map(|point| point.to_array())));
        let (uv_offset, uv_scale) = uv_box(bounds(vertices.iter().map(|v| v.uv.to_array())));
        let packing = Packing {
            offset,
            step,
            uv_offset,
            uv_scale,
        };
        let packed: Vec<PackedVertex> = (vertices.iter())
            .map(|vertex| {
                let position = vertex.position.to_array();
                let uv = vertex.uv.to_array();
                let color = vertex.color.to_array();
                let (normal, tangent) =
                    normal_and_tangent(vertex.normal, vertex.tangent.truncate());
                PackedVertex {
                    position: [0, 1, 2].map(|i| quantize(position[i], offset[i], step)),
                    sign: if vertex.tangent.w < 0.0 { -1 } else { 1 },
                    normal: octahedral(normal),
                    tangent: octahedral(tangent),
                    uv: [0, 1].map(|i| quantize(uv[i], uv_offset[i], uv_scale[i])),
                    color: [0, 1, 2, 3].map(|i| {
                        unorm8(if i < 3 {
                            linear_to_srgb(color[i])
                        } else {
                            color[i]
                        })
                    }),
                }
            })
            .collect();
        let levels = if levels.is_empty() {
            vec![Lod {
                start: 0,
                count: indices.len() as u32,
                error: 0.0,
            }]
        } else {
            levels
        };
        let mut mesh = Self {
            packing,
            vertices: packed,
            indices,
            lods: Lods {
                levels,
                center: Vec3::ZERO,
                radius: 0.0,
            },
            meshlets: Meshlets::default(),
            skin: Vec::new(),
        };
        // Checked as they unpack, not only by the grid. The grid's offset and step can be finite
        // while a vertex unpacks past an f32.
        let positions = mesh.positions();
        if let Some(i) = positions.iter().position(|position| !position.is_finite()) {
            return Err(bad_mesh(
                name,
                format!(
                    "has vertex {i} at {}, which unpacks to {} from {:?}: its vertices span more \
                     than packed vertices reach with what an f32 holds",
                    vertices[i].position, positions[i], mesh.packing
                ),
            ));
        }
        // The box's nearest corners on the grid.
        let mut held = positions;
        held.extend(corners.iter().map(|&corner| {
            let steps = ((corner - offset) / step).round();
            offset + steps.clamp(Vec3::ZERO, Vec3::splat(65_535.0)) * step
        }));
        (mesh.lods.center, mesh.lods.radius) = sphere(&held);
        Ok(mesh)
    }

    /// The box round its vertices as they unpack, as its least and most corners.
    ///
    /// None if it's skinned (its clips move the vertices) or has no vertices.
    pub fn unskinned_box(&self) -> Option<[Vec3; 2]> {
        let first = self
            .vertices
            .first()
            .filter(|_| self.skin.is_empty())?
            .position;
        let (low, high) = (self.vertices.iter()).fold((first, first), |(low, high), vertex| {
            let at = vertex.position;
            (
                std::array::from_fn(|i| low[i].min(at[i])),
                std::array::from_fn(|i| high[i].max(at[i])),
            )
        });
        let Packing { offset, step, .. } = self.packing;
        Some([low, high].map(|steps| offset + Vec3::from_array(steps.map(f32::from)) * step))
    }

    /// Its vertices' positions, unpacked as the model shaders do.
    pub fn positions(&self) -> Vec<Vec3> {
        let Packing { offset, step, .. } = self.packing;
        (self.vertices.iter())
            .map(|vertex| offset + Vec3::from_array(vertex.position.map(f32::from)) * step)
            .collect()
    }

    /// Its vertices' unit normals, unpacked as the model shaders do.
    pub fn normals(&self) -> Vec<Vec3> {
        (self.vertices.iter())
            .map(|vertex| unfolded(vertex.normal))
            .collect()
    }

    /// Checks that mesh `name`'s parts hold together.
    ///
    /// - Indices make whole triangles of its vertices.
    /// - Levels lie among them, as [`Meshes::add_lods`](crate::Meshes::add_lods) checks them.
    /// - The packing is finite, with a step above 0.
    /// - Meshlets, if any, are a run per level. Each meshlet's corners are among its own vertices,
    ///   it is within its sizes, its vertices are among the mesh's, and its sphere is finite.
    ///
    /// Shaders read what the mesh says where it says, so a mesh that doesn't hold together could
    /// read past its buffer.
    ///
    /// Fails with `renderer.bad_mesh`, saying where.
    pub fn check(&self, name: &str) -> Result<()> {
        check(name, &self.vertices, &self.indices)?;
        check_lods(name, &self.indices, &self.lods)?;
        let bad = |problem: String| Err(bad_mesh(name, problem));
        let Packing {
            offset,
            step,
            uv_offset,
            uv_scale,
        } = self.packing;
        if !(offset.is_finite() && uv_offset.is_finite() && uv_scale.is_finite())
            || !(step.is_finite() && step > 0.0)
        {
            return bad(format!("packs its vertices by {:?}", self.packing));
        }
        if !self.skin.is_empty() {
            if self.skin.len() != self.vertices.len() {
                return bad(format!(
                    "has {} skinned vertices, of its {} vertices",
                    self.skin.len(),
                    self.vertices.len()
                ));
            }
            if !(self.meshlets.meshlets.is_empty() && self.meshlets.levels.is_empty()) {
                return bad(
                    "is skinned and cut into meshlets, which skinning would leave behind"
                        .to_owned(),
                );
            }
        }
        let Meshlets {
            meshlets,
            vertices,
            triangles,
            levels,
        } = &self.meshlets;
        if meshlets.is_empty() && levels.is_empty() {
            return Ok(());
        }
        if levels.len() != self.lods.levels.len() {
            return bad(format!(
                "has meshlets for {} levels, of its {}",
                levels.len(),
                self.lods.levels.len()
            ));
        }
        for (i, &[first, count]) in levels.iter().enumerate() {
            let end = u64::from(first) + u64::from(count);
            if count == 0 || end > meshlets.len() as u64 {
                return bad(format!(
                    "has level {i} of meshlets {first} on, {count} of them, of its {}",
                    meshlets.len()
                ));
            }
        }
        if let Some(index) = vertices
            .iter()
            .find(|&&i| i as usize >= self.vertices.len())
        {
            return bad(format!(
                "has a meshlet's vertex {index}, past its {} vertices",
                self.vertices.len()
            ));
        }
        for (i, meshlet) in meshlets.iter().enumerate() {
            let Meshlet {
                vertices: first,
                vertex_count,
                triangles: start,
                triangle_count,
                center,
                radius,
                ..
            } = *meshlet;
            let ends = [
                (u64::from(first) + u64::from(vertex_count), vertices.len()),
                (
                    u64::from(start) + 3 * u64::from(triangle_count),
                    triangles.len(),
                ),
            ];
            let sized = (1..=MAX_MESHLET_VERTICES).contains(&vertex_count)
                && (1..=MAX_MESHLET_TRIANGLES).contains(&triangle_count);
            if !sized || ends.iter().any(|&(end, len)| end > len as u64) {
                return bad(format!("has meshlet {i}, {meshlet:?}, past what it holds"));
            }
            let corners = &triangles[start as usize..(start + 3 * triangle_count) as usize];
            if let Some(corner) = corners.iter().find(|&&c| u32::from(c) >= vertex_count) {
                return bad(format!(
                    "has meshlet {i} with a corner of its vertex {corner}, of its {vertex_count}"
                ));
            }
            if !(center.is_finite() && radius.is_finite() && radius >= 0.0) {
                return bad(format!(
                    "has meshlet {i} in a sphere at {center} of radius {radius}"
                ));
            }
        }
        Ok(())
    }

    /// Its GPU buffer's bytes, laid out as the [module](self) says.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let Meshlets {
            meshlets,
            vertices,
            triangles,
            ..
        } = &self.meshlets;
        let words = |bytes: usize| (bytes / 4) as u32;
        let header_bytes = size_of::<Header>();
        let start = header_bytes + size_of_val(self.vertices.as_slice());
        let (gpu_meshlets, meshlet_vertices) = if meshlets.is_empty() {
            (0, 0)
        } else {
            let at = start + meshlets.len() * size_of::<GpuMeshlet>();
            (words(start), words(at))
        };
        let triangles_at = if meshlets.is_empty() {
            0
        } else {
            meshlet_vertices + vertices.len() as u32
        };
        // A skinned mesh has no meshlets (`check`), so its skin follows its vertices.
        let skin = if self.skin.is_empty() {
            0
        } else {
            words(start)
        };
        let header = Header {
            packing: self.packing,
            meshlets: gpu_meshlets,
            meshlet_vertices,
            triangles: triangles_at,
            skin,
        };
        let skin_bytes = size_of_val(self.skin.as_slice());
        let mut bytes = Vec::with_capacity(start + self.meshlets_bytes() + skin_bytes);
        bytes.extend_from_slice(bytemuck::bytes_of(&header));
        bytes.extend_from_slice(bytemuck::cast_slice(&self.vertices));
        bytes.extend_from_slice(bytemuck::cast_slice(&self.skin));
        let mut first = 0;
        for meshlet in meshlets {
            let gpu = GpuMeshlet {
                vertices: meshlet.vertices,
                vertex_count: meshlet.vertex_count,
                triangles: first,
                triangle_count: meshlet.triangle_count,
            };
            first += meshlet.triangle_count;
            bytes.extend_from_slice(bytemuck::bytes_of(&gpu));
        }
        bytes.extend_from_slice(bytemuck::cast_slice(vertices));
        for meshlet in meshlets {
            let corners = &triangles[meshlet.triangles as usize..];
            let (corners, _) = corners.as_chunks();
            for word in triangle_words(&corners[..meshlet.triangle_count as usize]) {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
        }
        bytes
    }

    fn meshlets_bytes(&self) -> usize {
        let Meshlets {
            meshlets, vertices, ..
        } = &self.meshlets;
        let triangles: usize = (meshlets.iter())
            .map(|meshlet| meshlet.triangle_count as usize)
            .sum();
        meshlets.len() * size_of::<GpuMeshlet>() + size_of_val(vertices.as_slice()) + triangles * 4
    }

    /// What culls each of its meshlets, in order.
    pub(crate) fn meshlet_bounds(&self) -> Vec<MeshletBounds> {
        (self.meshlets.meshlets.iter())
            .map(|meshlet| MeshletBounds {
                center: meshlet.center,
                radius: meshlet.radius,
                cone: u32::from_le_bytes(meshlet.cone.map(|byte| byte as u8)),
                triangles: meshlet.triangle_count,
            })
            .collect()
    }
}

/// A meshlet's `triangles` as the GPU holds them, a word each: `triangle_corners` in
/// `shaders/shading.slang`.
///
/// - From bit 0, six bits a corner: its place among the meshlet's vertices.
/// - Then seven bits each for its second and third corners: the first triangle that starts with
///   that corner's vertex, or 127 for none.
///
/// A meshlet drawn indexed through vertex shaders shades a vertex for each triangle that starts
/// with it, which tells its pixels their triangle. Other corners reuse a vertex shaded so.
fn triangle_words(triangles: &[[u8; 3]]) -> impl Iterator<Item = u32> {
    let mut starts = [127; MAX_MESHLET_VERTICES as usize];
    for (triangle, &[a, ..]) in triangles.iter().enumerate().rev() {
        starts[usize::from(a)] = triangle as u32;
    }
    triangles.iter().map(move |corners| {
        let [a, b, c] = corners.map(u32::from);
        a | b << 6 | c << 12 | starts[b as usize] << 18 | starts[c as usize] << 25
    })
}

const _: () = assert!(MAX_MESHLET_VERTICES <= 64 && MAX_MESHLET_TRIANGLES < 127);

/// The sphere round finite `positions` as they unpack.
///
/// It is centered on their box's center and reaches out to the farthest position. It is measured
/// in f64, so the farthest of positions near an f32's limits doesn't overflow. Its radius is at
/// most `f32::MAX`, which every view keeps whole.
fn sphere(positions: &[Vec3]) -> (Vec3, f32) {
    let wide = |p: Vec3| p.to_array().map(f64::from);
    let mut box_ = [(f64::INFINITY, f64::NEG_INFINITY); 3];
    for &p in positions {
        for (axis, c) in box_.iter_mut().zip(wide(p)) {
            *axis = (axis.0.min(c), axis.1.max(c));
        }
    }
    if positions.is_empty() {
        return (Vec3::ZERO, 0.0);
    }
    // As an f32 holds it, because the radius is measured from it.
    let center = Vec3::from_array(box_.map(|(low, high)| (low / 2.0 + high / 2.0) as f32));
    let farthest = (positions.iter()).fold(0.0, |farthest: f64, &p| {
        let apart = (wide(p).into_iter().zip(wide(center))).map(|(c, m)| (c - m) * (c - m));
        farthest.max(apart.sum::<f64>().sqrt())
    });
    // Rounded up, so it holds the farthest.
    let farthest = farthest.min(f64::from(f32::MAX));
    let mut radius = farthest as f32;
    if f64::from(radius) < farthest {
        radius = f32::from_bits(radius.to_bits() + 1);
    }
    (center, radius)
}

/// Each axis's least and greatest finite value in `points`, or 0 for an axis with none.
fn bounds<const N: usize>(points: impl Iterator<Item = [f32; N]>) -> [(f32, f32); N] {
    let mut axes = [(f32::INFINITY, f32::NEG_INFINITY); N];
    for point in points {
        for (axis, c) in axes.iter_mut().zip(point) {
            if c.is_finite() {
                *axis = (axis.0.min(c), axis.1.max(c));
            }
        }
    }
    axes.map(|(low, high)| if low <= high { (low, high) } else { (0.0, 0.0) })
}

/// The grid of positions within `axes` ([`Packing`]): its offset and step.
fn grid(axes: [(f32, f32); 3]) -> (Vec3, f32) {
    // In f64, which holds the extent of any two finite f32s. It rounds alike on every platform,
    // because no transcendental is taken.
    let extent = (axes.iter()).fold(0.0, |most: f64, &(low, high)| {
        most.max(f64::from(high) - f64::from(low))
    });
    let step = power_of_two_at_least(extent / 65_534.0);
    let offset = axes.map(|(low, _)| ((f64::from(low) / step).floor() * step) as f32);
    (Vec3::from_array(offset), step as f32)
}

/// The least power of two at least `x`, a finite number of 0 or more.
///
/// It is also at least the least normal f32, so it's a step that packs. It is 1 for 0, a mesh of
/// one point.
fn power_of_two_at_least(x: f64) -> f64 {
    if x == 0.0 {
        return 1.0;
    }
    let mut step = f64::from(f32::MIN_POSITIVE);
    while step < x {
        step *= 2.0;
    }
    step
}

/// The box of texture coordinates within `axes` ([`Packing`]): its offset and scale.
fn uv_box(axes: [(f32, f32); 2]) -> (Vec2, Vec2) {
    let scale = axes.map(|(low, high)| ((f64::from(high) - f64::from(low)) / 65_535.0) as f32);
    (Vec2::new(axes[0].0, axes[1].0), Vec2::from_array(scale))
}

/// `value` as a 16-bit count of `step`s past `offset`, rounded to the nearest and clamped.
///
/// 0 for a value that isn't finite, or for a step of 0, like an axis of one value has.
fn quantize(value: f32, offset: f32, step: f32) -> u16 {
    if !(value.is_finite() && step > 0.0) {
        return 0;
    }
    let steps = (f64::from(value) - f64::from(offset)) / f64::from(step);
    steps.round().clamp(0.0, 65_535.0) as u16
}

/// The unit normal and tangent a vertex packs.
///
/// - The normal is `normal`, or +Z if it isn't a finite vector of some length.
/// - The tangent is `tangent`, or +X if it isn't a finite vector of some length.
/// - A tangent along the normal, within about a twentieth of a degree, becomes a vector square to
///   the normal. A tool can leave such tangents where texture coordinates have no area.
///
/// The model shaders normalize the tangent's part square to the normal. A tangent along the
/// normal, packed, would have none of that part. Packed, each is within a few thousandths of a
/// degree.
fn normal_and_tangent(normal: Vec3, tangent: Vec3) -> (Vec3, Vec3) {
    let normal = normal.try_normalize().unwrap_or(Vec3::Z);
    let tangent = tangent.try_normalize().unwrap_or(Vec3::X);
    if normal.cross(tangent).length() < 1e-3 {
        (normal, normal.any_orthonormal_vector())
    } else {
        (normal, tangent)
    }
}

/// Unit vector `v` packed as [`PackedVertex`] says.
fn octahedral(v: Vec3) -> [i16; 2] {
    let p = v / (v.x.abs() + v.y.abs() + v.z.abs());
    let sign = |c: f32| if c >= 0.0 { 1.0 } else { -1.0 };
    let folded = if p.z < 0.0 {
        Vec2::new((1.0 - p.y.abs()) * sign(p.x), (1.0 - p.x.abs()) * sign(p.y))
    } else {
        p.truncate()
    };
    folded
        .to_array()
        .map(|c| (c.clamp(-1.0, 1.0) * 32_767.0).round() as i16)
}

/// The vector [`PackedVertex`]'s two coordinates unfold to, like `model.slang` unfolds them.
fn unfolded(packed: [i16; 2]) -> Vec3 {
    let [x, y] = packed.map(|c| f32::from(c) / 32_767.0);
    let mut v = Vec3::new(x, y, 1.0 - x.abs() - y.abs());
    let t = (-v.z).max(0.0);
    v.x += if v.x >= 0.0 { -t } else { t };
    v.y += if v.y >= 0.0 { -t } else { t };
    v.normalize()
}

/// `value`, 0 to 1, as an 8-bit fraction rounded to the nearest. 0 for NaN.
fn unorm8(value: f32) -> u8 {
    if value.is_nan() {
        return 0;
    }
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes;
    use gg_core::math::{Vec4, libm};

    fn vertex(position: Vec3) -> ModelVertex {
        ModelVertex {
            position,
            uv: Vec2::ZERO,
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        }
    }

    /// Skinned weights add up to 1 within their rounding, at any total they had before.
    ///
    /// They add up to 0 where none is above 0 or one isn't finite. A skinned mesh's grid and sphere
    /// hold its reach as well as its vertices. Its weights follow its vertices where its header
    /// says. It refuses meshlets and a weight short.
    #[test]
    fn a_skinned_mesh_packs_within_its_reach_with_its_weights() {
        let weighed = SkinVertex::new([3, 1, 0, 0], [2.0, 2.0, 0.0, 0.0]);
        assert_eq!(weighed.weights, [32_768, 32_768, 0, 0]);
        assert_eq!(
            SkinVertex::new([0; 4], [-1.0, 0.0, 0.0, 0.0]).weights,
            [0; 4]
        );
        assert_eq!(
            SkinVertex::new([0; 4], [f32::NAN, 1.0, 0.0, 0.0]).weights,
            [0, 65_535, 0, 0]
        );
        let vertices = [vertex(Vec3::ZERO), vertex(Vec3::X), vertex(Vec3::Y)];
        let skin = vec![weighed; 3];
        let reach = [Vec3::new(-4.0, -1.0, 0.0), Vec3::new(2.0, 5.0, 1.0)];
        let indices = vec![0, 1, 2];
        let mesh = ModelMesh::pack_skinned("skinned", &vertices, indices, Vec::new(), skin, reach)
            .expect("packs");
        mesh.check("skinned").expect("holds together");
        assert!(
            mesh.packing.offset.cmple(reach[0]).all(),
            "{:?}",
            mesh.packing
        );
        let far = mesh.packing.offset + Vec3::splat(65_535.0 * mesh.packing.step);
        assert!(far.cmpge(reach[1]).all(), "{far}");
        for corner in [reach[0], reach[1]] {
            let apart = corner.distance(mesh.lods.center);
            assert!(
                apart <= mesh.lods.radius + mesh.packing.step,
                "{corner} in the sphere"
            );
        }
        let bytes = mesh.bytes();
        let word = |at: usize| u32::from_le_bytes(bytes[4 * at..4 * at + 4].try_into().unwrap());
        // The header's last word, after its packing's eight and its meshlets' three.
        let skin_at = (size_of::<Header>() + 3 * size_of::<PackedVertex>()) / 4;
        assert_eq!(word(11) as usize, skin_at);
        let halves = [0, 1, 2, 3].map(|i| [word(skin_at + i) & 0xFFFF, word(skin_at + i) >> 16]);
        let joints = weighed.joints.map(u32::from);
        let weights = weighed.weights.map(u32::from);
        assert_eq!(halves.as_flattened(), [joints, weights].as_flattened());
        assert_eq!(mesh.unskinned_box(), None, "its clips move its vertices");
        let mut cut = mesh.clone();
        cut.meshlets.levels = vec![[0, 1]];
        assert!(cut.check("cut").is_err(), "skinned and cut into meshlets");
        let mut short = mesh;
        short.skin.pop();
        assert!(short.check("short").is_err(), "a skinned vertex short");
    }

    /// Positions unpack within half a step.
    ///
    /// The step is a power of two, the offset is a multiple of it, and the longest side spans
    /// 65,534 steps or fewer.
    #[test]
    fn positions_unpack_within_half_a_step() {
        let points = [
            Vec3::new(-3.25, 0.5, 10.0),
            Vec3::new(7.0, 0.1, 10.0),
            Vec3::new(1.0, 2.0, 10.25),
            Vec3::new(0.3, 1.7, 10.1),
        ];
        let vertices: Vec<_> = points.iter().map(|&p| vertex(p)).collect();
        let mesh = ModelMesh::pack("square", &vertices, vec![0, 1, 2, 1, 3, 2], vec![]).unwrap();
        let step = mesh.packing.step;
        assert_eq!(step.to_bits() & 0x007f_ffff, 0, "a power of two: {step}");
        assert!(
            10.25 / step <= 65_534.0 && 10.25 / step > 32_767.0,
            "{step}"
        );
        let offset = mesh.packing.offset / step;
        assert_eq!(offset, offset.round(), "a multiple of the step");
        for (unpacked, point) in mesh.positions().iter().zip(points) {
            assert!(
                (*unpacked - point).abs().max_element() <= step / 2.0,
                "{unpacked} {point}"
            );
        }
        // So does the box, at its least and most corners.
        let [low, high] = mesh.unskinned_box().expect("unskinned, with vertices");
        let want = [Vec3::new(-3.25, 0.1, 10.0), Vec3::new(7.0, 2.0, 10.25)];
        assert!((low - want[0]).abs().max_element() <= step / 2.0, "{low}");
        assert!((high - want[1]).abs().max_element() <= step / 2.0, "{high}");
        // The sphere holds them as they unpack, because that is what draws.
        let Lods { center, radius, .. } = mesh.lods;
        let apart = |p: &Vec3| p.as_dvec3().distance(center.as_dvec3());
        assert!(
            mesh.positions()
                .iter()
                .all(|p| apart(p) <= f64::from(radius))
        );
        // One level, of every index.
        assert_eq!(
            mesh.lods.levels,
            [Lod {
                start: 0,
                count: 6,
                error: 0.0
            }]
        );
        assert!(mesh.check("square").is_ok());
    }

    /// Two meshes of like sizes share their grid, so an edge both have keeps its ends together.
    #[test]
    fn meshes_of_like_sizes_put_shared_corners_alike() {
        let edge = [
            Vec3::new(1.0, 0.123_456, 0.0),
            Vec3::new(1.0, 0.987_654, 0.0),
        ];
        let left = [edge[0], edge[1], Vec3::new(-0.6, 0.5, 0.0)];
        let right = [edge[0], edge[1], Vec3::new(2.5, 0.25, 0.0)];
        let pack = |points: [Vec3; 3]| {
            let vertices: Vec<_> = points.iter().map(|&p| vertex(p)).collect();
            ModelMesh::pack("half", &vertices, vec![0, 1, 2], vec![]).unwrap()
        };
        let (left, right) = (pack(left), pack(right));
        assert_eq!(left.packing.step, right.packing.step);
        assert_eq!(left.positions()[..2], right.positions()[..2]);
    }

    /// Attributes unpack nearly as they were.
    ///
    /// - Normals and tangents unfold within a few thousandths of a degree, keeping the sign.
    /// - Colors unpack within an 8-bit step of their sRGB encoding.
    /// - Texture coordinates unpack within a 16-bit step of their box.
    #[test]
    fn attributes_unpack_nearly_as_they_were() {
        let normals = [
            Vec3::new(0.3, -0.5, 0.81),
            Vec3::new(-0.2, 0.1, -0.97),
            Vec3::new(0.0, 0.0, -1.0),
            Vec3::new(1.0, 0.0, 0.0),
        ];
        for normal in normals {
            let normal = normal.normalize();
            let back = unfolded(octahedral(normal));
            let (a, b) = (normal.as_dvec3(), back.as_dvec3());
            let radians = libm::atan2(a.cross(b).length(), a.dot(b));
            let degrees = radians * 180.0 / std::f64::consts::PI;
            assert!(degrees < 5e-3, "{normal} {back} {degrees}");
        }
        // What isn't a finite vector of some length packs as +Z for a normal, and +X for a tangent.
        let (normal, tangent) = normal_and_tangent(Vec3::NAN, Vec3::ZERO);
        let unpacked = [normal, tangent].map(|v| unfolded(octahedral(v)));
        assert_eq!(unpacked, [Vec3::Z, Vec3::X]);
        let mut corner = vertex(Vec3::ZERO);
        corner.tangent = Vec4::new(0.0, 1.0, 0.0, -1.0);
        corner.color = Vec4::new(1.0, 0.5, 0.0, 0.25);
        corner.uv = Vec2::new(-2.0, 0.75);
        let mut other = vertex(Vec3::ONE);
        other.uv = Vec2::new(3.0, 0.25);
        let mesh = ModelMesh::pack("corner", &[corner, other, other], vec![0, 1, 2], vec![]);
        let mesh = mesh.unwrap();
        let packed = mesh.vertices[0];
        assert_eq!(packed.sign, -1);
        assert_eq!(mesh.vertices[1].sign, 1);
        assert_eq!(packed.color, [255, 188, 0, 64]);
        let Packing {
            uv_offset,
            uv_scale,
            ..
        } = mesh.packing;
        let uv = uv_offset + Vec2::from_array(packed.uv.map(f32::from)) * uv_scale;
        assert!(
            (uv - corner.uv).abs().max_element() <= uv_scale.max_element(),
            "{uv}"
        );
    }

    /// A tangent nearly along its normal packs square to the normal.
    ///
    /// That holds either way along, and for +X standing in for a tangent along a normal of +X.
    /// Unpacked, the tangent's part square to the normal is about as long as the tangent. The model
    /// shaders normalize that part. A tangent off its normal packs as it was.
    #[test]
    fn tangents_along_their_normals_pack_square_to_them() {
        let unpacked = |normal: Vec3, tangent: Vec3| {
            let mut corner = vertex(Vec3::ZERO);
            corner.normal = normal;
            corner.tangent = tangent.extend(1.0);
            let corners = [corner; 3];
            let mesh = ModelMesh::pack("along", &corners, vec![0, 1, 2], vec![]).unwrap();
            let packed = mesh.vertices[0];
            (unfolded(packed.normal), unfolded(packed.tangent))
        };
        let tilted = Vec3::new(0.3, -0.5, 0.81).normalize();
        let along = [
            (tilted, tilted),
            (Vec3::Y, Vec3::NEG_Y),
            (Vec3::Z, Vec3::new(1e-5, 0.0, 1.0)),
            (Vec3::X, Vec3::ZERO),
        ];
        for (normal, tangent) in along {
            let (n, t) = unpacked(normal, tangent);
            let square = (t - n * n.dot(t)).length();
            assert!(square > 0.99, "{normal} {tangent}: {square}");
            assert!(n.dot(normal) > 0.9999, "{normal}: {n}");
        }
        let off = Vec3::new(0.2, 0.0, 1.0).normalize();
        let (_, t) = unpacked(Vec3::Z, off);
        assert!(t.dot(off) > 0.9999, "{off}: {t}");
    }

    /// A buffer holds its header, then its vertices, then its meshlets' parts where the header
    /// says. Each part is a run of words. A triangle's word names the triangles that start with its
    /// other corners' vertices.
    #[test]
    fn a_buffer_holds_its_header_then_its_vertices_then_its_meshlets() {
        let vertices: Vec<_> = (0..3).map(|i| vertex(Vec3::splat(i as f32))).collect();
        let mut mesh = ModelMesh::pack("one meshlet", &vertices, vec![0, 1, 2], vec![]).unwrap();
        let plain = mesh.bytes();
        assert_eq!(
            plain.len(),
            (HEADER_VERTICES + 3) * size_of::<PackedVertex>()
        );
        let word = |bytes: &[u8], i: usize| {
            u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        };
        assert_eq!([word(&plain, 8), word(&plain, 9), word(&plain, 10)], [0; 3]);
        mesh.meshlets = Meshlets {
            meshlets: vec![Meshlet {
                vertices: 0,
                vertex_count: 3,
                triangles: 0,
                triangle_count: 2,
                center: Vec3::ONE,
                radius: 2.0,
                cone: [0, 0, 127, 127],
            }],
            vertices: vec![2, 1, 0],
            triangles: vec![0, 1, 2, 1, 2, 0],
            levels: vec![[0, 1]],
        };
        assert!(mesh.check("one meshlet").is_ok());
        let bytes = mesh.bytes();
        let at = (HEADER_VERTICES + 3) * size_of::<PackedVertex>() / 4;
        assert_eq!(
            [word(&bytes, 8), word(&bytes, 9), word(&bytes, 10)],
            [at as u32, at as u32 + 4, at as u32 + 7]
        );
        assert_eq!(
            [word(&bytes, at), word(&bytes, at + 1), word(&bytes, at + 3)],
            [0, 3, 2]
        );
        assert_eq!([word(&bytes, at + 4), word(&bytes, at + 6)], [2, 0]);
        // Each triangle's corners, and which triangles start with its second and third.
        let packed = |corners: [u32; 3], starts: [u32; 2]| {
            let [a, b, c] = corners;
            a | b << 6 | c << 12 | starts[0] << 18 | starts[1] << 25
        };
        assert_eq!(word(&bytes, at + 7), packed([0, 1, 2], [1, 127]));
        assert_eq!(word(&bytes, at + 8), packed([1, 2, 0], [127, 0]));
        assert_eq!(bytes.len(), (at + 9) * 4);
        let bounds = mesh.meshlet_bounds();
        assert_eq!(bounds[0].cone, 0x7f7f_0000);
    }

    /// A mesh whose meshlets would read past what it holds is refused.
    #[test]
    fn meshlets_that_dont_hold_together_are_refused() {
        let vertices: Vec<_> = (0..3).map(|i| vertex(Vec3::splat(i as f32))).collect();
        let mut good = ModelMesh::pack("good", &vertices, vec![0, 1, 2], vec![]).unwrap();
        good.meshlets = Meshlets {
            meshlets: vec![Meshlet {
                vertices: 0,
                vertex_count: 3,
                triangles: 0,
                triangle_count: 1,
                center: Vec3::ONE,
                radius: 2.0,
                cone: [0; 4],
            }],
            vertices: vec![0, 1, 2],
            triangles: vec![0, 1, 2],
            levels: vec![[0, 1]],
        };
        assert!(good.check("good").is_ok());
        type Edit = fn(&mut ModelMesh);
        let cases: [(&str, Edit); 9] = [
            ("a vertex past the mesh's", |m| m.meshlets.vertices[1] = 3),
            ("a corner past its vertices", |m| {
                m.meshlets.triangles[2] = 3
            }),
            ("vertices past the array", |m| {
                m.meshlets.meshlets[0].vertices = 1
            }),
            ("triangles past the array", |m| {
                m.meshlets.meshlets[0].triangle_count = 2
            }),
            ("too many vertices", |m| {
                m.meshlets.meshlets[0].vertex_count = 65
            }),
            ("no triangles", |m| {
                m.meshlets.meshlets[0].triangle_count = 0
            }),
            ("a level past its meshlets", |m| {
                m.meshlets.levels[0] = [1, 1]
            }),
            ("levels other than the mesh's", |m| {
                m.meshlets.levels.push([0, 1])
            }),
            ("a sphere not finite", |m| {
                m.meshlets.meshlets[0].radius = f32::NAN
            }),
        ];
        for (case, edit) in cases {
            let mut mesh = good.clone();
            edit(&mut mesh);
            let error = mesh.check("m").expect_err(case);
            assert_eq!(error.code(), codes::RENDERER_BAD_MESH, "{case}");
        }
        let mut unpackable = good.clone();
        unpackable.packing.step = 0.0;
        assert!(unpackable.check("m").is_err());
    }

    /// What isn't finite packs without panicking, and the rest still packs within its box.
    #[test]
    fn what_isnt_finite_packs() {
        let mut odd = vertex(Vec3::new(f32::NAN, f32::INFINITY, 1.0));
        odd.normal = Vec3::NAN;
        odd.color = Vec4::NAN;
        let far = vertex(Vec3::new(-3e38, 3e38, 2.0));
        let vertices = [odd, far, vertex(Vec3::ZERO)];
        let mesh = ModelMesh::pack("odd", &vertices, vec![0, 1, 2], vec![]).unwrap();
        assert!(mesh.packing.step.is_finite() && mesh.packing.offset.is_finite());
        assert!(mesh.lods.radius.is_finite(), "{:?}", mesh.lods);
        assert_eq!(mesh.vertices[0].color, [0; 4]);
        assert!(mesh.check("odd").is_ok());
    }

    /// Vertices farther apart than the grid reaches within an f32 are refused.
    ///
    /// Packed, they would unpack where a coordinate isn't finite: from an offset of -2^128, or at
    /// 2^128 from an offset of 0.
    #[test]
    fn vertices_past_what_the_grid_reaches_are_refused() {
        for far in [-f32::MAX, f32::MAX] {
            let vertices = [vertex(Vec3::new(far, 0.0, 0.0)), vertex(Vec3::ZERO)];
            let packed = ModelMesh::pack("far", &vertices, vec![0, 1, 1], vec![]);
            let error = packed.expect_err("past the grid");
            assert_eq!(error.code(), codes::RENDERER_BAD_MESH, "{far}");
            assert!(
                error.to_string().contains("\"far\" has vertex 0"),
                "{error}"
            );
        }
    }
}
