//! A model primitive's triangles, optimized for drawing with meshoptimizer.
//!
//! - Identical vertices are merged and unused ones dropped before packing.
//! - Once packed, triangles and vertices are ordered for the GPU's caches, and coarser levels of
//!   detail are simplified over the unpacked grid positions. A draw picks a level by its size on
//!   screen.
//! - Each level is then cut into meshlets, which views cull and draw apart. Runs from glTF and the
//!   cooker do both alike, so a run draws the same mesh from either.

use std::collections::HashMap;
use std::ops::Range;

use gg_core::math::{Vec2, Vec3};
use gg_renderer::{
    Lod, MAX_MESHLET_TRIANGLES, MAX_MESHLET_VERTICES, Meshlet, Meshlets, ModelMesh, PackedVertex,
};
use meshopt::{
    SimplifyOptions, VertexDataAdapter, VertexStream, build_meshlets, compute_meshlet_bounds,
    generate_vertex_remap_multi, optimize_overdraw_in_place_decoder,
    optimize_vertex_cache_in_place, optimize_vertex_fetch_remap, remap_index_buffer,
    remap_vertex_buffer, simplify_with_attributes_and_locks_decoder, typed_to_bytes,
};

/// The most levels a chain holds, level 0 among them: the renderer's
/// [`MAX_LEVELS`](gg_renderer::MAX_LEVELS).
///
/// Each level halves the triangles, so the coarsest has a 128th of level 0's: a million triangles
/// to some eight thousand. Past that, an instance's fixed cost outweighs its triangles. Each
/// further level is also one more for the renderer to sort instances into.
const MAX_LEVELS: usize = gg_renderer::MAX_LEVELS;

/// The fewest triangles a level is simplified toward, and the most the last level can have.
///
/// GPUs shade vertices in warps or waves of 32 or 64. A level of 32 triangles has some 16 to 32
/// vertices, and a level with fewer draws no faster.
const MIN_TRIANGLES: usize = 32;

/// The share of the level before that a coarser level must shed, or the chain ends before it.
///
/// The simplifier stops short where topology forbids, as when every vertex is a seam. A level
/// keeping nine tenths draws almost as slowly, and costs another level's index memory.
const MIN_SHED: f32 = 0.1;

/// How much of the vertex cache's hits the overdraw optimizer may cost level 0.
/// 1.05 is up to 5%, meshoptimizer.h's example.
const OVERDRAW_THRESHOLD: f32 = 1.05;

/// The level of the `count` indices from `start`, whose surface strays `error` from level 0's.
///
/// Panics if they pass what 32 bits count. No primitive the engine reads does.
fn new_lod(start: usize, count: usize, error: f32) -> Lod {
    let bits = |n: usize| u32::try_from(n).expect("a primitive's indices are counted in 32 bits");
    Lod {
        start: bits(start),
        count: bits(count),
        error,
    }
}

/// `lod`'s range of its primitive's indices.
fn range(lod: &Lod) -> Range<usize> {
    let start = lod.start as usize;
    start..start + lod.count as usize
}

/// A primitive's vertices, an array per attribute.
pub(super) struct Vertices<'a> {
    pub(super) positions: &'a mut Vec<[f32; 3]>,
    pub(super) uvs: &'a mut Vec<[f32; 2]>,
    pub(super) colors: &'a mut Vec<[f32; 4]>,
    pub(super) normals: &'a mut Vec<[f32; 3]>,
    pub(super) tangents: &'a mut Vec<[f32; 4]>,
    /// A skinned primitive's joints and weights, as many as its positions; none for the rest.
    pub(super) joints: &'a mut Vec<[u16; 4]>,
    pub(super) weights: &'a mut Vec<[f32; 4]>,
}

impl Vertices<'_> {
    /// The same vertices, for a call that takes them.
    fn again(&mut self) -> Vertices<'_> {
        Vertices {
            positions: self.positions,
            uvs: self.uvs,
            colors: self.colors,
            normals: self.normals,
            tangents: self.tangents,
            joints: self.joints,
            weights: self.weights,
        }
    }

    /// Moves vertex `i` to `remap[i]`, of `count` after the move.
    fn remap(&mut self, count: usize, remap: &[u32]) {
        *self.positions = remap_vertex_buffer(self.positions, count, remap);
        *self.uvs = remap_vertex_buffer(self.uvs, count, remap);
        *self.colors = remap_vertex_buffer(self.colors, count, remap);
        *self.normals = remap_vertex_buffer(self.normals, count, remap);
        *self.tangents = remap_vertex_buffer(self.tangents, count, remap);
        if !self.joints.is_empty() {
            *self.joints = remap_vertex_buffer(self.joints, count, remap);
            *self.weights = remap_vertex_buffer(self.weights, count, remap);
        }
    }
}

/// Merges identical raw vertices and drops unused ones in place.
///
/// Runs before packing so unused vertices from shared glTF accessors don't stretch the packing
/// grid, and duplicate vertices aren't packed twice.
///
/// # Panics
///
/// - The vertex arrays differ in length, or `indices` aren't whole triangles within them.
pub(super) fn dedup(mut vertices: Vertices<'_>, indices: &mut Vec<u32>) {
    let len = vertices.positions.len();
    let skinned = !vertices.joints.is_empty();
    // meshoptimizer's release build has no assertions. It reads past the vertices for an index
    // that is past them.
    assert!(
        [
            vertices.uvs.len(),
            vertices.colors.len(),
            vertices.normals.len(),
            vertices.tangents.len()
        ] == [len; 4]
            && (!skinned || [vertices.joints.len(), vertices.weights.len()] == [len; 2])
            && vertices.joints.len() == vertices.weights.len()
            && indices.len().is_multiple_of(3)
            && indices.iter().all(|&index| (index as usize) < len),
        "a primitive's vertex arrays are of one length, and its indices whole triangles within them"
    );
    let mut streams = vec![
        VertexStream::new(vertices.positions.as_ptr()),
        VertexStream::new(vertices.uvs.as_ptr()),
        VertexStream::new(vertices.colors.as_ptr()),
        VertexStream::new(vertices.normals.as_ptr()),
        VertexStream::new(vertices.tangents.as_ptr()),
    ];
    if skinned {
        streams.push(VertexStream::new(vertices.joints.as_ptr()));
        streams.push(VertexStream::new(vertices.weights.as_ptr()));
    }
    let (count, remap) = generate_vertex_remap_multi(len, &streams, Some(indices));
    *indices = remap_index_buffer(Some(indices.as_slice()), len, &remap);
    vertices.remap(count, &remap);
}

/// Sheds triangles that hardly change what a primitive shows, in place: its surface moves by at most
/// `error`, in its own units, and its colors and normals by as little.
///
/// It's for a mesh made of cells of one size, as `.model` files' are, whose flat sides need few. Its
/// open edges stay, where a mesh of another material meets it, and so do vertices that several joints
/// pull, where it bends.
///
/// # Panics
///
/// - The vertex arrays differ in length, or `indices` aren't whole triangles within them.
pub(super) fn shed(mut vertices: Vertices<'_>, indices: &mut Vec<u32>, error: f32) {
    dedup(vertices.again(), indices);
    let positions: &[[f32; 3]] = vertices.positions;
    let (mut low, mut high) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    for &position in positions {
        low = low.min(Vec3::from(position));
        high = high.max(Vec3::from(position));
    }
    let extent = (high - low).max_element();
    if extent.is_nan() || extent <= 0.0 {
        return;
    }
    // meshoptimizer compares an attribute's change, by its weight, with a distance over the extent.
    // So these say what change is as bad as `error`: a normal's by a tenth, a color's by a fortieth.
    let weigh = |change: f32| error / change / extent;
    let weights = [[weigh(0.1); 3], [weigh(0.025); 3]].concat();
    let attributes: Vec<f32> = (vertices.normals.iter())
        .zip(vertices.colors.iter())
        .flat_map(|(n, c)| [n[0], n[1], n[2], c[0], c[1], c[2]])
        .collect();
    let mut locked = vec![false; positions.len()];
    for (locked, weights) in locked.iter_mut().zip(vertices.weights.iter()) {
        *locked = weights.iter().all(|&weight| weight < 0.999);
    }
    *indices = simplify_with_attributes_and_locks_decoder(
        indices,
        positions,
        &attributes,
        &weights,
        size_of::<[f32; 6]>(),
        &locked,
        0,
        error,
        SimplifyOptions::ErrorAbsolute | SimplifyOptions::LockBorder,
        None,
    );
    dedup(vertices, indices);
}

/// What each trait's straying by 1 counts as, over a patch of the surface: a distance the patch moves,
/// as a share of the patch's width. A draw picks a level whose error spans a pixel, so a patch 10 pixels
/// wide may turn by 11 degrees and one of 2 by 60.
///
/// - Normals are unit vectors.
/// - Texture coordinates are in the mesh's extents, as the texture lies on it. So a texture's slide
///   counts whole over a patch a quarter as wide as the mesh.
/// - Colors are sRGB-encoded, 0 to 1.
/// - Joints are the points [`traits`] gives them. A place that another joint moves is worse than one
///   of another color, as it goes elsewhere.
const NORMAL_ERROR: f32 = 0.5;
const UV_ERROR: f32 = 4.0;
const COLOR_ERROR: f32 = 0.15;
const JOINT_ERROR: f32 = 0.3;

/// What each vertex of a mesh keeps in a coarser level beside its place: its normal, its texture
/// coordinates, its color, and a point of its joints' own, mixed by their weights, which is near
/// another's where the same joints move both as much.
type Traits = [f32; 11];

/// The traits of `mesh`'s vertices, which are at `positions`, and each one's weight: 0 for colors or
/// joints that are all alike, which the simplifier then leaves out.
fn traits(mesh: &ModelMesh, positions: &[[f32; 3]]) -> (Vec<Traits>, Traits) {
    // Far from the others' whatever its index.
    let own = |joint: u16| {
        let mixed = u32::from(joint).wrapping_add(1).wrapping_mul(0x9e37_79b1);
        [0, 10, 20].map(|bits| (mixed >> bits & 1023) as f32 / 1023.0)
    };
    let laid = texture_extents(mesh, positions);
    let traits: Vec<Traits> = (mesh.vertices.iter().zip(mesh.normals()).enumerate())
        .map(|(at, (vertex, normal))| {
            let mut all = [0.0; 11];
            all[..3].copy_from_slice(&normal.to_array());
            for ((kept, uv), laid) in all[3..5].iter_mut().zip(vertex.uv).zip(laid.to_array()) {
                *kept = f32::from(uv) * laid;
            }
            for (kept, color) in all[5..8].iter_mut().zip(&vertex.color[..3]) {
                *kept = f32::from(*color) / 255.0;
            }
            if let Some(skin) = mesh.skin.get(at) {
                for (joint, weight) in skin.joints.into_iter().zip(skin.weights) {
                    let share = f32::from(weight) / f32::from(u16::MAX);
                    for (kept, own) in all[8..].iter_mut().zip(own(joint)) {
                        *kept += own * share;
                    }
                }
            }
            all
        })
        .collect();
    let weigh = |of: Range<usize>, weight: f32| {
        let vary = traits
            .windows(2)
            .any(|pair| pair[0][of.clone()] != pair[1][of.clone()]);
        if vary { weight } else { 0.0 }
    };
    let (n, t) = (NORMAL_ERROR, UV_ERROR);
    let (c, j) = (weigh(5..8, COLOR_ERROR), weigh(8..11, JOINT_ERROR));
    (traits, [n, n, n, t, t, c, c, c, j, j, j])
}

/// How far a step of `mesh`'s packed texture coordinates reaches along its surface on average, in the
/// mesh's extents. 0 if its texture coordinates cover nothing.
fn texture_extents(mesh: &ModelMesh, positions: &[[f32; 3]]) -> Vec2 {
    let (mut low, mut high) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    for &position in positions {
        low = low.min(Vec3::from(position));
        high = high.max(Vec3::from(position));
    }
    let extent = (high - low).max_element();
    let step = mesh.packing.uv_scale;
    let (mut surface, mut texture) = (0.0, 0.0);
    for corners in mesh.indices.as_chunks::<3>().0 {
        let corners = corners.map(|corner| corner as usize);
        let [a, b, c] = corners.map(|at| Vec3::from(positions[at]) / extent);
        surface += (b - a).cross(c - a).length();
        let [a, b, c] = corners.map(|at| Vec2::from(mesh.vertices[at].uv.map(f32::from)) * step);
        texture += (b - a).perp_dot(c - a).abs();
    }
    let unit = (surface / texture).sqrt();
    if unit.is_finite() {
        step * unit
    } else {
        Vec2::ZERO
    }
}

/// The share of level 0's surface under which a level's parts grow. One that keeps more draws as it is.
const MIN_COVER: f32 = 0.96;

/// Grows the parts that a cut-out mesh's coarser `lods` keep, until they cover what level 0's do.
///
/// A tree's leaves are cards apart, which the simplifier can only drop. So a level keeps fewer of them,
/// and the tree would thin in the frame it takes the level.
///
/// - Each part grows about its own center, in vertices that only its level uses. It's kept in the
///   mesh's box.
/// - All grow by one distance, the least that covers as much. So a trunk among the leaves hardly
///   changes, where growing by one ratio would move its ends by meters.
/// - The level's error counts how far that moves a vertex.
fn regrow(mesh: &mut ModelMesh, lods: &mut [Lod]) {
    let part = parts(mesh);
    // In the packing's steps.
    let places: Vec<Vec3> = (mesh.vertices.iter())
        .map(|vertex| Vec3::from_array(vertex.position.map(f32::from)))
        .collect();
    let span = |(low, high): (Vec3, Vec3), place: Vec3| (low.min(place), high.max(place));
    let nothing = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    let (low, high) = places.iter().copied().fold(nothing, span);
    // Each part's area among `indices`' triangles, and the box round them.
    let kept = |indices: &[u32]| {
        let mut kept = vec![(0.0_f32, nothing); places.len()];
        for corners in indices.as_chunks::<3>().0 {
            let [a, b, c] = corners.map(|corner| places[corner as usize]);
            let (area, held) = &mut kept[part[corners[0] as usize] as usize];
            *area += (b - a).cross(c - a).length();
            *held = [a, b, c].into_iter().fold(*held, span);
        }
        kept
    };
    // From a part's center to its box's corner. A part that covers anything is wider than a step.
    let reach = |(least, most): (Vec3, Vec3)| ((most - least) / 2.0).length().max(0.5);
    let whole: f32 = (kept(&mesh.indices[range(&lods[0])]).iter())
        .map(|(area, _)| area)
        .sum();
    let mut moved = 0.0_f32;
    for lod in &mut lods[1..] {
        let level = &mut mesh.indices[range(lod)];
        let kept = kept(level);
        // A part of area `a` that reaches `r` covers `a (1 + d / r)^2` once grown by `d`: these are the
        // sums of `a`, `a / r` and `a / r^2`.
        let [area, linear, square] = kept.iter().fold([0.0; 3], |sums, &(area, held)| {
            let by = area / reach(held);
            [sums[0] + area, sums[1] + by, sums[2] + by / reach(held)]
        });
        if area > 0.0 && area < MIN_COVER * whole {
            let distance = ((linear * linear + square * (whole - area)).sqrt() - linear) / square;
            let mut grown = vec![None; places.len()];
            for index in level {
                let at = *index as usize;
                *index = *grown[at].get_or_insert_with(|| {
                    let (_, held @ (least, most)) = kept[part[at] as usize];
                    let center = (least + most) / 2.0;
                    let room = (high - low).max(Vec3::ONE) / (most - least).max(Vec3::ONE);
                    let growth = Vec3::splat(1.0 + distance / reach(held)).min(room);
                    let half = (most - least) / 2.0 * growth;
                    let shifted = center.min(high - half).max(low + half);
                    let place = (shifted + (places[at] - center) * growth)
                        .round()
                        .clamp(low, high);
                    moved = moved.max(place.distance(places[at]));
                    mesh.vertices.push(PackedVertex {
                        position: place.to_array().map(|c| c as u16),
                        ..mesh.vertices[at]
                    });
                    mesh.vertices.len() as u32 - 1
                });
            }
        }
        lod.error = lod.error.max(moved * mesh.packing.step);
    }
    // A part in a corner of the box can reach past the sphere that held level 0. In f64, as the renderer
    // measures it, because an enormous mesh's squares overflow an f32. The margin is for views' rounding.
    let center = mesh.lods.center.as_dvec3();
    let farthest = (mesh.positions().into_iter())
        .map(|position| position.as_dvec3().distance(center))
        .fold(0.0, f64::max);
    let farthest = farthest * (1.0 + 4.0 * f64::from(f32::EPSILON));
    mesh.lods.radius = mesh
        .lods
        .radius
        .max(farthest.min(f64::from(f32::MAX)) as f32);
}

/// The part each of `mesh`'s vertices is in, as one of the part's vertices: triangles that share a
/// place are of one part.
fn parts(mesh: &ModelMesh) -> Vec<u32> {
    fn root(part: &mut [u32], mut at: u32) -> u32 {
        while part[at as usize] != at {
            part[at as usize] = part[part[at as usize] as usize];
            at = part[at as usize];
        }
        at
    }
    let mut first = HashMap::with_capacity(mesh.vertices.len());
    let mut part: Vec<u32> = (0u32..)
        .zip(&mesh.vertices)
        .map(|(at, vertex)| *first.entry(vertex.position).or_insert(at))
        .collect();
    for corners in mesh.indices.as_chunks::<3>().0 {
        let [a, b, c] = corners.map(|corner| root(&mut part, corner));
        part[b as usize] = a;
        let c = root(&mut part, c);
        part[c as usize] = a;
    }
    (0..part.len() as u32)
        .map(|at| root(&mut part, at))
        .collect()
}

/// Optimizes a packed mesh's triangles in place, and builds its levels of detail, finest first.
///
/// - Vertices identical in every packed attribute, skin too, merge. Vertices no triangle uses go.
/// - Level 0 has the input's triangles and windings, in the order and from the corners the vertex
///   cache and overdraw optimizers choose.
/// - Each coarser level is the one before simplified toward half its triangles over the unpacked
///   grid positions, then ordered for the vertex cache. Running on the grid positions ensures
///   coincident seam vertices that differed by floating-point noise (such as `sin(2π)`) share one
///   exact position, so the simplifier keeps them welded as a seam instead of tearing them apart as
///   two open borders.
/// - A level's error counts how far its normals, texture coordinates, colors and joints stray too. So
///   a wall isn't shaded by its bevel, a stripe stays where it is, and cloth bends as the finest
///   level's does.
/// - The chain ends at [`MAX_LEVELS`], or before a level that would shed less than [`MIN_SHED`].
///   No level is simplified toward fewer than [`MIN_TRIANGLES`], though the simplifier may land a
///   few short.
///
/// Afterwards `mesh.indices` holds level 0's triangles, then each coarser level's, over the same
/// vertices. Those are in order of first use from the coarsest level to the finest, so a coarser
/// level reads a shorter range of them. Level 0 uses every vertex, except those grown for a level.
///
/// `cut_out` is for a primitive whose material is masked, as leaves are. Its coarser levels' parts grow
/// to cover what level 0's do ([`regrow`]), in vertices of their own. A skinned one's don't: its joints
/// could move them out of its bounds.
///
/// `keep_order` is for a primitive whose material blends, so its triangles cover each other in
/// draw order. No level is then ordered for the vertex cache or overdraw. Level 0 keeps the input's
/// order, and coarser levels keep the simplifier's.
///
/// # Panics
///
/// - `mesh.skin` is neither empty nor as long as `mesh.vertices`, or `mesh.indices` aren't whole
///   triangles within `mesh.vertices`.
/// - All levels' indices pass what 32 bits count.
pub(super) fn optimize(mesh: &mut ModelMesh, keep_order: bool, cut_out: bool) {
    let len = mesh.vertices.len();
    let skinned = !mesh.skin.is_empty();
    // meshoptimizer's release build has no assertions. It reads past the vertices for an index
    // that is past them.
    assert!(
        (!skinned || mesh.skin.len() == len)
            && mesh.indices.len().is_multiple_of(3)
            && mesh.indices.iter().all(|&index| (index as usize) < len),
        "a mesh's vertices and skin are of one length, and its indices whole triangles within them"
    );

    // Merge vertices that became identical once packed onto the grid, and drop unused ones.
    // Both `PackedVertex` and `SkinVertex` are padding-free `NoUninit` structs.
    let mut streams = vec![VertexStream::new(mesh.vertices.as_ptr())];
    if skinned {
        streams.push(VertexStream::new(mesh.skin.as_ptr()));
    }
    let (count, remap) = generate_vertex_remap_multi(len, &streams, Some(&mesh.indices));
    mesh.indices = remap_index_buffer(Some(mesh.indices.as_slice()), len, &remap);
    mesh.vertices = remap_vertex_buffer(&mesh.vertices, count, &remap);
    if skinned {
        mesh.skin = remap_vertex_buffer(&mesh.skin, count, &remap);
    }

    let positions: Vec<[f32; 3]> = (mesh.positions().iter())
        .map(|position| position.to_array())
        .collect();

    if !keep_order {
        optimize_vertex_cache_in_place(&mut mesh.indices, count);
        // This runs after the vertex cache optimizer, because it takes that optimizer's output.
        optimize_overdraw_in_place_decoder(&mut mesh.indices, &positions, OVERDRAW_THRESHOLD);
    }

    let (traits, weights) = traits(mesh, &positions);
    let unlocked = vec![false; count];

    let mut finer = new_lod(0, mesh.indices.len(), 0.0);
    let mut lods = vec![finer];
    while lods.len() < MAX_LEVELS {
        let triangles = finer.count as usize / 3;
        if triangles <= MIN_TRIANGLES {
            break;
        }
        // Simplify from the level before, not level 0. The README says that is faster and keeps
        // attributes better; the errors add up. The README suggests Sparse for deep chains. Sparse
        // makes relative errors relative to the level's extents, hence the absolute errors the
        // README advises. With no error limit, the target is likelier, and the returned error is
        // what a draw picks the level by (see the README). Not Prune, which the README recommends
        // for a whole mesh. With no error limit, Prune removes parts that topology holds: all of a
        // mesh stuck above the target. Without Prune, a mesh stuck in part sheds the rest.
        let mut step = 0.0;
        let target = (triangles / 2).max(MIN_TRIANGLES) * 3;
        let options = SimplifyOptions::ErrorAbsolute | SimplifyOptions::Sparse;
        let mut level = simplify_with_attributes_and_locks_decoder(
            &mesh.indices[range(&finer)],
            &positions,
            traits.as_flattened(),
            &weights,
            size_of::<Traits>(),
            &unlocked,
            target,
            f32::MAX,
            options,
            Some(&mut step),
        );
        let error = finer.error + step;
        let shed = triangles.saturating_sub(level.len() / 3) as f32;
        // No draw's size on screen is within an error that isn't finite, such as one from opposite
        // infinities. A run takes no level that has no triangles.
        if shed < MIN_SHED * triangles as f32 || !error.is_finite() || level.is_empty() {
            break;
        }
        if !keep_order {
            optimize_vertex_cache_in_place(&mut level, count);
        }
        finer = new_lod(mesh.indices.len(), level.len(), error);
        lods.push(finer);
        mesh.indices.extend(level);
    }

    if cut_out && !skinned && lods.len() > 1 {
        regrow(mesh, &mut lods);
    }
    let count = mesh.vertices.len();

    // Levels share vertices. The README orders each level only for the vertex cache, then runs one
    // vertex fetch pass over all their indices from the coarsest on. So a coarser level's vertices
    // are a short range at the start. GPUs that transform only a sequential range of vertices need
    // that, and on any GPU, a distant instance's draw reads less memory.
    let mut by_use = Vec::with_capacity(mesh.indices.len());
    for lod in lods.iter().rev() {
        by_use.extend_from_slice(&mesh.indices[range(lod)]);
    }
    let remap = optimize_vertex_fetch_remap(&by_use, count);
    // meshopt cuts the table to the vertices used. That's all of them, because level 0 uses each but
    // those grown for a level.
    assert_eq!(remap.len(), count, "a level uses every vertex");
    mesh.indices = remap_index_buffer(Some(mesh.indices.as_slice()), count, &remap);
    mesh.vertices = remap_vertex_buffer(&mesh.vertices, count, &remap);
    if skinned {
        mesh.skin = remap_vertex_buffer(&mesh.skin, count, &remap);
    }
    mesh.lods.levels = lods;
}

/// How much the meshlet builder weighs facing a meshlet's triangles one way against filling it.
///
/// Facing them one way narrows the cones views cull by. The value is the README's suggestion for
/// cone culling.
const CONE_WEIGHT: f32 = 0.25;

/// Cuts each of `mesh`'s levels into meshlets, as [`ModelMesh`]'s holds them, in the levels'
/// order.
///
/// A meshlet has at most [`MAX_MESHLET_VERTICES`] vertices and [`MAX_MESHLET_TRIANGLES`]
/// triangles. It has the sphere round its vertices as they unpack (where they draw), and the cone
/// its triangles face within. Each triangle is in one meshlet of its level.
pub(super) fn cut(mesh: &mut ModelMesh) {
    let positions: Vec<[f32; 3]> = (mesh.positions().iter())
        .map(|position| position.to_array())
        .collect();
    let adapter = VertexDataAdapter::new(typed_to_bytes(&positions), size_of::<[f32; 3]>(), 0)
        .expect("positions are whole vertices of 12 bytes from 0");
    let mut meshlets = Meshlets::default();
    for lod in &mesh.lods.levels {
        let start = lod.start as usize;
        let indices = &mesh.indices[start..start + lod.count as usize];
        let built = build_meshlets(
            indices,
            &adapter,
            MAX_MESHLET_VERTICES as usize,
            MAX_MESHLET_TRIANGLES as usize,
            CONE_WEIGHT,
        );
        let first = meshlets.meshlets.len() as u32;
        let (vertices, triangles) = (meshlets.vertices.len(), meshlets.triangles.len());
        for (meshlet, cut) in built.meshlets.iter().zip(built.iter()) {
            let bounds = compute_meshlet_bounds(cut, &adapter);
            let [x, y, z] = bounds.cone_axis_s8;
            meshlets.meshlets.push(Meshlet {
                vertices: vertices as u32 + meshlet.vertex_offset,
                vertex_count: meshlet.vertex_count,
                triangles: triangles as u32 + meshlet.triangle_offset,
                triangle_count: meshlet.triangle_count,
                center: Vec3::from_array(bounds.center),
                radius: bounds.radius,
                cone: [x, y, z, bounds.cone_cutoff_s8],
            });
        }
        meshlets.vertices.extend_from_slice(&built.vertices);
        // Each meshlet's triangles start at a word, because the builder's padding is kept.
        meshlets.triangles.extend_from_slice(&built.triangles);
        let count = meshlets.meshlets.len() as u32 - first;
        meshlets.levels.push([first, count]);
    }
    mesh.meshlets = meshlets;
}

#[cfg(test)]
mod tests {
    use super::*;
    use gg_core::math::libm;

    /// A primitive's vertices and indices, as `optimize` takes them.
    #[derive(Clone, PartialEq)]
    struct Mesh {
        positions: Vec<[f32; 3]>,
        uvs: Vec<[f32; 2]>,
        colors: Vec<[f32; 4]>,
        normals: Vec<[f32; 3]>,
        tangents: Vec<[f32; 4]>,
        indices: Vec<u32>,
    }

    /// A vertex as its packed bytes, so vertices compare and sort in any order.
    type Key = [u8; size_of::<gg_renderer::PackedVertex>()];

    /// A flat mesh's normal and tangent, facing +Z.
    const FACING: ([f32; 3], [f32; 4]) = ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]);

    impl Mesh {
        /// A mesh facing +Z.
        fn facing(
            positions: Vec<[f32; 3]>,
            uvs: Vec<[f32; 2]>,
            colors: Vec<[f32; 4]>,
            indices: Vec<u32>,
        ) -> Self {
            let count = positions.len();
            Self {
                positions,
                uvs,
                colors,
                normals: vec![FACING.0; count],
                tangents: vec![FACING.1; count],
                indices,
            }
        }

        fn pack_raw(&mut self) -> gg_core::Result<ModelMesh> {
            let vertices = Vertices {
                positions: &mut self.positions,
                uvs: &mut self.uvs,
                colors: &mut self.colors,
                normals: &mut self.normals,
                tangents: &mut self.tangents,
                joints: &mut Vec::new(),
                weights: &mut Vec::new(),
            };
            dedup(vertices, &mut self.indices);
            let vertices: Vec<_> = (0..self.positions.len())
                .map(|i| gg_renderer::ModelVertex {
                    position: self.positions[i].into(),
                    uv: self.uvs[i].into(),
                    color: self.colors[i].into(),
                    normal: self.normals[i].into(),
                    tangent: self.tangents[i].into(),
                })
                .collect();
            ModelMesh::pack("test", &vertices, self.indices.clone(), Vec::new())
        }

        fn optimize(&mut self) -> ModelMesh {
            self.optimize_keeping(false)
        }

        fn optimize_keeping(&mut self, keep_order: bool) -> ModelMesh {
            let mut packed = self.pack_raw().expect("packs");
            optimize(&mut packed, keep_order, false);
            packed
        }
    }

    fn key(mesh: &ModelMesh, index: u32) -> Key {
        *bytemuck::bytes_of(&mesh.vertices[index as usize])
            .first_chunk()
            .expect("packed vertex bytes")
    }

    /// The triangles of `indices`, sorted: a set of triangles, whatever order they and their
    /// corners come in. Each triangle is its vertices' keys from the least, keeping winding.
    fn triangles(mesh: &ModelMesh, indices: &[u32]) -> Vec<[Key; 3]> {
        let mut tris: Vec<[Key; 3]> = (indices.as_chunks::<3>().0.iter())
            .map(|corners| {
                let keys = corners.map(|corner| key(mesh, corner));
                let least = (0..3).min_by_key(|&i| keys[i]).unwrap();
                [0, 1, 2].map(|i| keys[(least + i) % 3])
            })
            .collect();
        tris.sort_unstable();
        tris
    }

    /// A grid of `n` by `n` quads, two triangles each, over a hill with a ripple, so that no
    /// collapse is free at any level.
    fn grid(n: u32) -> Mesh {
        let (mut positions, mut uvs, mut colors, mut indices) = (vec![], vec![], vec![], vec![]);
        for y in 0..=n {
            for x in 0..=n {
                let (u, v) = (x as f32 / n as f32, y as f32 / n as f32);
                let ripple = ((x * 73) ^ (y * 151)) % 7;
                let height = 4.0 * u * (1.0 - u) * v * (1.0 - v) + ripple as f32 * 0.002;
                positions.push([u, v, height]);
                uvs.push([u, v]);
                colors.push([u, v, 0.5, 1.0]);
            }
        }
        let at = |x, y| y * (n + 1) + x;
        for y in 0..n {
            for x in 0..n {
                let (a, b, c, d) = (at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1));
                indices.extend([a, b, c, c, b, d]);
            }
        }
        Mesh::facing(positions, uvs, colors, indices)
    }

    /// A cube of six faces of `n` by `n` quads.
    /// Face `f`'s UVs run from `f` to `f + 0.5` across, so its edges are seams.
    fn cube(n: u32) -> Mesh {
        let (mut positions, mut uvs, mut colors, mut indices) = (vec![], vec![], vec![], vec![]);
        for face in 0..6u32 {
            let (axis, far) = (face as usize / 2, (face % 2) as f32);
            let (s, t) = ((axis + 1) % 3, (axis + 2) % 3);
            let first = positions.len() as u32;
            for j in 0..=n {
                for i in 0..=n {
                    let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
                    let mut position = [0.0; 3];
                    (position[axis], position[s], position[t]) = (far, u, v);
                    positions.push(position);
                    uvs.push([face as f32 + 0.5 * u, v]);
                    colors.push([1.0; 4]);
                }
            }
            let at = |i, j| first + j * (n + 1) + i;
            for j in 0..n {
                for i in 0..n {
                    let (a, b, c, d) = (at(i, j), at(i + 1, j), at(i, j + 1), at(i + 1, j + 1));
                    indices.extend(if face % 2 == 0 {
                        [a, c, b, b, c, d]
                    } else {
                        [a, b, c, c, b, d]
                    });
                }
            }
        }
        Mesh::facing(positions, uvs, colors, indices)
    }

    /// `grid`, but its triangles whose first corner fails `weld` get vertices and a UV of their
    /// own, so each of their vertices is a seam.
    fn unwelded(grid: &Mesh, weld: impl Fn([f32; 3]) -> bool) -> Mesh {
        let mut mesh = Mesh {
            indices: vec![],
            ..grid.clone()
        };
        for (triangle, corners) in grid.indices.as_chunks::<3>().0.iter().enumerate() {
            if weld(grid.positions[corners[0] as usize]) {
                mesh.indices.extend(corners);
                continue;
            }
            for &corner in corners {
                mesh.indices.push(mesh.positions.len() as u32);
                mesh.positions.push(grid.positions[corner as usize]);
                // Past the grid's own UVs, which are within 0 to 1.
                mesh.uvs.push([2.0 + triangle as f32, 0.0]);
                mesh.colors.push([1.0; 4]);
                mesh.normals.push(FACING.0);
                mesh.tangents.push(FACING.1);
            }
        }
        mesh
    }

    /// A grid whose quads each tilt their normals their own way, like hard edges.
    /// Vertices of one position and different normals stay apart, a seam no level collapses across.
    #[test]
    fn hard_edges_keep_their_normals_apart() {
        let input = grid(16);
        let mut faceted = Mesh {
            indices: vec![],
            positions: vec![],
            uvs: vec![],
            colors: vec![],
            normals: vec![],
            tangents: vec![],
        };
        for (triangle, corners) in input.indices.as_chunks::<3>().0.iter().enumerate() {
            // Each quad's two triangles share a normal of their own.
            let normal = [(triangle / 2 % 3) as f32, 0.0, 1.0];
            for &corner in corners {
                let i = corner as usize;
                faceted.indices.push(faceted.positions.len() as u32);
                faceted.positions.push(input.positions[i]);
                faceted.uvs.push(input.uvs[i]);
                faceted.colors.push(input.colors[i]);
                faceted.normals.push(normal);
                faceted.tangents.push(FACING.1);
            }
        }
        let raw = faceted.clone().pack_raw().expect("packs");
        let input_tris = triangles(&raw, &raw.indices);
        let packed = faceted.optimize();
        check("faceted by normals", &packed);
        assert_eq!(
            triangles(&packed, &packed.indices[range(&packed.lods.levels[0])]),
            input_tris
        );
        for lod in &packed.lods.levels {
            for triangle in packed.indices[range(lod)].as_chunks::<3>().0 {
                let normal = |i: u32| packed.vertices[i as usize].normal;
                assert!(
                    normal(triangle[0]) == normal(triangle[1])
                        && normal(triangle[1]) == normal(triangle[2]),
                    "{lod:?} has a triangle across a hard edge"
                );
            }
        }
    }

    /// Checks what holds of any output.
    ///
    /// - Levels' indices run one after another to the end, whole triangles within the vertices.
    /// - Level 0 uses every vertex. Each level uses a range of the vertices from 0, in the order of
    ///   first use from the coarsest.
    /// - Errors are finite, 0 for level 0, and not falling.
    fn check(name: &str, mesh: &ModelMesh) {
        let vertices = mesh.vertices.len();
        let lods = &mesh.lods.levels;
        assert!(
            mesh.skin.is_empty() || mesh.skin.len() == vertices,
            "{name}"
        );
        assert!(
            mesh.indices
                .iter()
                .all(|&index| (index as usize) < vertices),
            "{name}"
        );
        let mut next = 0;
        for (level, lod) in lods.iter().enumerate() {
            assert_eq!(lod.start, next, "{name}: levels' indices one after another");
            assert_eq!(lod.count % 3, 0, "{name}: whole triangles");
            next += lod.count;
            let mut used = vec![false; vertices];
            for &index in &mesh.indices[range(lod)] {
                used[index as usize] = true;
            }
            let distinct = used.iter().filter(|&&used| used).count();
            assert!(
                used[..distinct].iter().all(|&used| used),
                "{name}: level {level} uses a range of the vertices from 0"
            );
            if level == 0 {
                assert_eq!(distinct, vertices, "{name}: level 0 uses every vertex");
            }
        }
        assert_eq!(next as usize, mesh.indices.len(), "{name}: to the end");
        assert_eq!(lods[0].error, 0.0, "{name}");
        for pair in lods.windows(2) {
            assert!(pair[0].error <= pair[1].error, "{name}: {lods:?}");
        }
        assert!(lods.iter().all(|lod| lod.error.is_finite()), "{name}");
    }

    /// A 64 by 64 grid gets a full chain, each level with fewer triangles and more error than the
    /// one before. Level 0 has the input's triangles.
    #[test]
    fn a_grid_gets_a_chain_of_levels() {
        let mut mesh = grid(64);
        let raw = mesh.clone().pack_raw().expect("packs");
        let input = triangles(&raw, &raw.indices);
        let packed = mesh.optimize();
        check("grid", &packed);
        let lods = &packed.lods.levels;
        assert_eq!(lods.len(), MAX_LEVELS);
        assert_eq!(lods[0].count as usize, 64 * 64 * 6);
        for pair in lods.windows(2) {
            assert!(pair[1].count < pair[0].count, "{lods:?}");
            assert!(pair[1].error > pair[0].error, "{lods:?}");
        }
        assert_eq!(triangles(&packed, &packed.indices[range(&lods[0])]), input);
    }

    /// What only a stripe's color or its joint holds doesn't smear in coarser levels: few of their
    /// triangles are partly of it.
    #[test]
    fn a_stripe_stays_sharp_in_every_level() {
        let smears = |by_joint: bool| {
            let mut mesh = grid(64);
            mesh.colors.iter_mut().for_each(|color| *color = [1.0; 4]);
            let mut packed = mesh.pack_raw().expect("packs");
            let within: Vec<bool> = (packed.positions().iter())
                .map(|at| (0.4..0.6).contains(&at.x))
                .collect();
            for (vertex, &within) in packed.vertices.iter_mut().zip(&within) {
                vertex.color[0] = if within && !by_joint { 0 } else { 255 };
            }
            if by_joint {
                let skin = |&within: &bool| {
                    gg_renderer::SkinVertex::new([u16::from(within), 0, 0, 0], [1.0, 0.0, 0.0, 0.0])
                };
                packed.skin = within.iter().map(skin).collect();
            }
            optimize(&mut packed, false, false);
            let positions = packed.positions();
            let smeared = |lod: &Lod| {
                let (mut all, mut mixed) = (0.0, 0.0);
                for corners in packed.indices[range(lod)].as_chunks::<3>().0 {
                    let corners = corners.map(|at| at as usize);
                    let [a, b, c] = corners.map(|at| positions[at]);
                    let area = (b - a).cross(c - a).length();
                    let [x, y, z] = corners.map(|at| {
                        let joint = packed.skin.get(at).map(|skin| skin.joints);
                        (packed.vertices[at].color, joint)
                    });
                    all += area;
                    mixed += if x == y && y == z { 0.0 } else { area };
                }
                mixed / all
            };
            let levels = packed.lods.levels.iter().take(5);
            levels.map(smeared).collect::<Vec<f32>>()
        };
        for by_joint in [false, true] {
            let shares = smears(by_joint);
            assert_eq!(shares.len(), 5);
            assert!(
                shares.iter().all(|&share| share < 0.08),
                "{by_joint}: {shares:?}"
            );
        }
    }

    /// A glass's lip doesn't shade its walls: while a level is fine enough to draw up close, hardly any
    /// of it has a corner whose normal is over 20 degrees off its triangle's.
    #[test]
    fn a_glasss_lip_doesnt_shade_its_walls() {
        // Up the outside, over a lip of 1.25 mm, and down the inside. Each row is a radius, a height and
        // a normal.
        let lip = (0..=6).map(|i| {
            let (sin, cos) = libm::sincosf(std::f32::consts::PI * i as f32 / 6.0);
            ([0.03725 + 0.00125 * cos, 0.09 + 0.00125 * sin], [cos, sin])
        });
        let mut rows = vec![([0.0385, 0.0], [1.0, 0.0])];
        rows.extend(lip);
        rows.push(([0.036, 0.0], [-1.0, 0.0]));
        let sides = 48;
        let (mut positions, mut normals, mut indices) = (vec![], vec![], vec![]);
        for ([radius, height], [out, up]) in &rows {
            for side in 0..sides {
                let (sin, cos) = libm::sincosf(std::f32::consts::TAU * side as f32 / sides as f32);
                positions.push([radius * cos, radius * sin, *height]);
                normals.push([out * cos, out * sin, *up]);
            }
        }
        for row in 0..rows.len() as u32 - 1 {
            for side in 0..sides {
                let (a, b) = (row * sides + side, row * sides + (side + 1) % sides);
                indices.extend([a, b, a + sides, a + sides, b, b + sides]);
            }
        }
        let count = positions.len();
        let mut mesh = Mesh {
            normals,
            ..Mesh::facing(
                positions,
                vec![[0.0; 2]; count],
                vec![[1.0; 4]; count],
                indices,
            )
        };
        let packed = mesh.optimize();
        check("glass", &packed);
        let (positions, normals) = (packed.positions(), packed.normals());
        let strayed = |lod: &Lod| {
            let (mut all, mut off) = (0.0, 0.0);
            for corners in packed.indices[range(lod)].as_chunks::<3>().0 {
                let corners = corners.map(|at| at as usize);
                let [a, b, c] = corners.map(|at| positions[at]);
                let facing = (b - a).cross(c - a);
                let area = facing.length();
                all += area;
                if corners
                    .iter()
                    .any(|&at| facing.dot(normals[at]) < 0.94 * area)
                {
                    off += area;
                }
            }
            off / all
        };
        let shares: Vec<f32> = packed.lods.levels.iter().take(3).map(strayed).collect();
        assert_eq!(shares.len(), 3);
        assert!(shares.iter().all(|&share| share < 0.08), "{shares:?}");
    }

    /// A tree's cards cover in each coarser level what they do in the finest, and stay in its box.
    /// A level's error counts how far they grow. A trunk among them hardly grows, so it doesn't keep the
    /// tree at its finest level.
    #[test]
    fn a_trees_leaves_cover_as_much_in_every_level() {
        let mut random = 1_u32;
        let mut next = || {
            random = random.wrapping_mul(48_271) % 0x7fff_ffff;
            random as f32 / 0x7fff_ffff as f32 - 0.5
        };
        let (mut positions, mut uvs, mut indices) = (vec![], vec![], vec![]);
        for _ in 0..1000 {
            let mut point = || Vec3::new(next(), next(), next());
            let (center, along, up) = (point() * 4.0, point() * 0.3, point() * 0.3);
            let first = positions.len() as u32;
            for (u, v) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                positions.push((center + along * (2.0 * u - 1.0) + up * (2.0 * v - 1.0)).into());
                uvs.push([u, v]);
            }
            indices.extend([0, 1, 2, 2, 1, 3].map(|corner| first + corner));
        }
        // The trunk, ten times as long as a card.
        let first = positions.len() as u32;
        for (x, z) in [(-0.1, -0.1), (0.1, -0.1), (0.1, 0.1), (-0.1, 0.1)] {
            positions.extend([[x, -1.9, z], [x, 1.9, z]]);
            uvs.extend([[0.0, 0.0], [0.0, 1.0]]);
        }
        for side in 0..4 {
            let (a, b) = (2 * side, 2 * ((side + 1) % 4));
            indices.extend([a, a + 1, b, b, a + 1, b + 1].map(|corner| first + corner));
        }
        let colors = vec![[1.0; 4]; positions.len()];
        let mut packed = Mesh::facing(positions, uvs, colors, indices)
            .pack_raw()
            .expect("packs");
        let around = packed.unskinned_box();
        let mut thinned = packed.clone();
        optimize(&mut thinned, false, false);
        optimize(&mut packed, false, true);
        cut(&mut packed);
        packed
            .check("tree")
            .unwrap_or_else(|error| panic!("{error:#}"));
        assert_eq!(packed.unskinned_box(), around);
        let positions = packed.positions();
        let area = |lod: &Lod| -> f32 {
            (packed.indices[range(lod)].as_chunks::<3>().0.iter())
                .map(|corners| corners.map(|at| positions[at as usize]))
                .map(|[a, b, c]| (b - a).cross(c - a).length())
                .sum()
        };
        let lods = &packed.lods.levels;
        assert!(lods.len() > 4, "{lods:?}");
        for lod in lods {
            let covers = area(lod) / area(&lods[0]);
            assert!((0.95..1.05).contains(&covers), "{covers}: {lod:?}");
        }
        for pair in lods.windows(2) {
            assert!(pair[0].error < pair[1].error, "{lods:?}");
        }
        let (grown, thin) = (lods[1].error, thinned.lods.levels[1].error);
        assert!(grown < 1.5 * thin, "{grown} against {thin}");
        let far = |at: &Vec3| at.distance(packed.lods.center) <= packed.lods.radius;
        assert!(positions.iter().all(far), "its sphere holds it");
    }

    /// A small grid's chain ends at the floor, before the cap.
    /// Its last level is the first at or under the floor. That level is simplified toward the floor
    /// rather than past it, and lands within a tenth.
    #[test]
    fn a_small_mesh_stops_at_the_floor() {
        for n in [8, 5] {
            let mut mesh = grid(n);
            let packed = mesh.optimize();
            check("small grid", &packed);
            let lods = &packed.lods.levels;
            assert!(lods.len() > 1 && lods.len() < MAX_LEVELS, "{lods:?}");
            let triangles: Vec<usize> = lods.iter().map(|lod| lod.count as usize / 3).collect();
            let (last, finer) = triangles.split_last().unwrap();
            assert!(*last <= MIN_TRIANGLES, "{triangles:?}");
            assert!(*last >= MIN_TRIANGLES * 9 / 10, "{triangles:?}");
            assert!(finer.iter().all(|&n| n > MIN_TRIANGLES), "{triangles:?}");
        }
    }

    /// Errors are in the mesh's own units: a mesh eight times as large has levels of the same
    /// triangles and eight times the errors.
    #[test]
    fn errors_are_in_the_meshs_own_units() {
        let mut small = grid(32);
        let mut large = small.clone();
        large.positions.iter_mut().flatten().for_each(|c| *c *= 8.0);
        let (small, large) = (small.optimize(), large.optimize());
        let (small_lods, large_lods) = (&small.lods.levels, &large.lods.levels);
        assert!(small_lods.len() > 2, "{small_lods:?}");
        assert_eq!(small_lods.len(), large_lods.len());
        for (small, large) in small_lods.iter().zip(large_lods) {
            assert_eq!(small.count, large.count);
            assert!(
                (large.error - 8.0 * small.error).abs() <= 1e-5 * large.error,
                "{small:?} {large:?}"
            );
        }
    }

    /// Identical vertices merge, unused ones go, and the triangles keep their vertices' attributes.
    #[test]
    fn identical_vertices_merge_and_unused_ones_go() {
        // A square of two triangles, whose corners 0 and 2 are held twice, and a vertex that no
        // triangle uses.
        let mut mesh = Mesh::facing(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [5.0, 5.0, 5.0],
            ],
            vec![
                [0.0, 0.0],
                [1.0, 0.0],
                [1.0, 1.0],
                [0.0, 1.0],
                [0.0, 0.0],
                [1.0, 1.0],
                [9.0, 9.0],
            ],
            vec![[1.0; 4]; 7],
            vec![0, 1, 2, 4, 5, 3],
        );
        let raw = mesh.clone().pack_raw().expect("packs");
        let input = triangles(&raw, &raw.indices);
        let packed = mesh.optimize();
        check("square", &packed);
        assert_eq!(packed.vertices.len(), 4);
        assert!(!packed.positions().contains(&Vec3::splat(5.0)));
        assert_eq!(triangles(&packed, &packed.indices), input);
    }

    /// A primitive that blends keeps level 0's triangles in order, each from its first corner.
    /// The triangles cover each other in that order. The primitive still gets coarser levels.
    #[test]
    fn a_primitive_that_blends_keeps_its_triangles_order() {
        let input = grid(16);
        let raw = input.clone().pack_raw().expect("packs");
        let mut mesh = input.clone();
        let packed = mesh.optimize_keeping(true);
        check("blended grid", &packed);
        let keys = |mesh: &ModelMesh, indices: &[u32]| -> Vec<Key> {
            indices.iter().map(|&index| key(mesh, index)).collect()
        };
        let lods = &packed.lods.levels;
        let finest = &packed.indices[range(&lods[0])];
        assert_eq!(keys(&packed, finest), keys(&raw, &raw.indices));
        assert!(lods.len() > 1, "{lods:?}");
        // A mesh ordered for the GPU's caches changes its order.
        let mut ordered = input;
        let ordered = ordered.optimize();
        let finest = &ordered.indices[range(&ordered.lods.levels[0])];
        assert_ne!(keys(&ordered, finest), keys(&raw, &raw.indices));
    }

    /// A triangle has one level, all of it, with no error.
    #[test]
    fn a_triangle_has_one_level() {
        let mut mesh = Mesh::facing(
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            vec![[1.0, 0.5, 0.25, 1.0]; 3],
            vec![2, 1, 0],
        );
        let raw = mesh.clone().pack_raw().expect("packs");
        let input = triangles(&raw, &raw.indices);
        let packed = mesh.optimize();
        check("triangle", &packed);
        assert_eq!(
            packed.lods.levels,
            [Lod {
                start: 0,
                count: 3,
                error: 0.0
            }]
        );
        assert_eq!(triangles(&packed, &packed.indices), input);
    }

    /// A cube's edges are seams.
    /// Faces' vertices at one position stay apart, because their UVs differ. No level of a finer
    /// cube has a triangle across faces.
    #[test]
    fn a_cube_keeps_its_seams() {
        let mut mesh = cube(1);
        let packed = mesh.optimize();
        check("cube", &packed);
        assert_eq!(packed.vertices.len(), 24, "four to a face, none shared");
        assert_eq!(
            packed.lods.levels.len(),
            1,
            "12 triangles are under the floor"
        );

        let mut mesh = cube(8);
        let vertices = mesh.positions.len();
        let packed = mesh.optimize();
        check("fine cube", &packed);
        assert_eq!(packed.vertices.len(), vertices, "no seam welded");
        let lods = &packed.lods.levels;
        assert!(lods.len() > 1, "{lods:?}");
        for lod in lods {
            for triangle in packed.indices[range(lod)].as_chunks::<3>().0 {
                let face = |i: u32| {
                    let u = packed.packing.uv_offset.x
                        + packed.packing.uv_scale.x * f32::from(packed.vertices[i as usize].uv[0]);
                    (u + 0.01).floor()
                };
                assert!(
                    face(triangle[0]) == face(triangle[1])
                        && face(triangle[1]) == face(triangle[2]),
                    "{lod:?} has a triangle of more than one face"
                );
            }
        }
    }

    /// A mesh of only seams, such as a faceted one, can't be simplified: it has one level.
    #[test]
    fn a_mesh_that_cant_be_simplified_has_one_level() {
        let mut mesh = unwelded(&grid(16), |_| false);
        let packed = mesh.optimize();
        check("faceted", &packed);
        assert_eq!(packed.lods.levels.len(), 1, "{:?}", packed.lods.levels);
    }

    /// A mesh stuck in part, such as a half-faceted grid, still gets levels of the rest.
    #[test]
    fn a_mesh_stuck_in_part_still_gets_levels() {
        let mut mesh = unwelded(&grid(32), |corner| corner[0] < 0.5);
        let packed = mesh.optimize();
        check("half faceted", &packed);
        assert!(packed.lods.levels.len() > 1, "{:?}", packed.lods.levels);
    }

    /// The same input gives the same output, down to the bit.
    #[test]
    fn the_same_input_gives_the_same_output() {
        let run = || {
            let packed = grid(48).optimize();
            let error_bits: Vec<u32> = packed
                .lods
                .levels
                .iter()
                .map(|lod| lod.error.to_bits())
                .collect();
            (packed, error_bits)
        };
        assert!(run() == run());
    }

    /// `mesh` packed, optimized into levels, and cut into meshlets.
    fn cut_mesh(mut mesh: Mesh) -> ModelMesh {
        let mut packed = mesh.optimize();
        cut(&mut packed);
        packed
    }

    /// `corners` of a triangle, from its least on, keeping its winding.
    fn rotated(corners: [u32; 3]) -> [u32; 3] {
        let least = (0..3).min_by_key(|&i| corners[i]).unwrap();
        [0, 1, 2].map(|i| corners[(least + i) % 3])
    }

    /// Each level's meshlets hold its triangles once each, and the mesh holds together.
    /// The triangles wind as they did, within a meshlet's limits and its sphere.
    #[test]
    fn each_levels_meshlets_hold_its_triangles() {
        for (name, input) in [("grid", grid(48)), ("cube", cube(12))] {
            let mesh = cut_mesh(input);
            mesh.check(name).unwrap_or_else(|error| panic!("{error:#}"));
            let positions = mesh.positions();
            let meshlets = &mesh.meshlets;
            assert_eq!(meshlets.levels.len(), mesh.lods.levels.len(), "{name}");
            for (lod, &[first, count]) in mesh.lods.levels.iter().zip(&meshlets.levels) {
                let start = lod.start as usize;
                let indices = &mesh.indices[start..start + lod.count as usize];
                let mut level: Vec<_> = (indices.as_chunks::<3>().0.iter())
                    .map(|&corners| rotated(corners))
                    .collect();
                let mut held = Vec::new();
                for meshlet in &meshlets.meshlets[first as usize..(first + count) as usize] {
                    let vertex = |corner: u8| {
                        meshlets.vertices[(meshlet.vertices + u32::from(corner)) as usize]
                    };
                    let start = meshlet.triangles as usize;
                    let bytes =
                        &meshlets.triangles[start..start + 3 * meshlet.triangle_count as usize];
                    for corners in bytes.as_chunks::<3>().0 {
                        held.push(rotated(corners.map(vertex)));
                    }
                    for i in meshlet.vertices..meshlet.vertices + meshlet.vertex_count {
                        let p = positions[meshlets.vertices[i as usize] as usize];
                        let apart = p.distance(meshlet.center);
                        assert!(
                            apart <= meshlet.radius * 1.0001 + 1e-6,
                            "{name}: {meshlet:?}"
                        );
                    }
                }
                level.sort_unstable();
                held.sort_unstable();
                assert_eq!(held, level, "{name}: a level's triangles, each once");
            }
        }
    }

    /// Where a meshlet's cone, as culling tests it, says a camera sees only backs, the camera does.
    /// No triangle faces a camera on the cone's axis, behind its sphere, at any distance.
    #[test]
    fn a_meshlets_cone_hides_only_triangles_facing_away() {
        let mesh = cut_mesh(cube(12));
        let positions = mesh.positions();
        let meshlets = &mesh.meshlets;
        let mut tested = 0;
        for meshlet in &meshlets.meshlets {
            let [x, y, z, cutoff] = meshlet.cone.map(|c| f32::from(c) / 127.0);
            let axis = Vec3::new(x, y, z);
            // A cone with no axis belongs to a meshlet facing every way. It hides that meshlet
            // from no camera.
            let Some(way) = axis.try_normalize() else {
                continue;
            };
            for distance in [1.5, 4.0, 40.0] {
                let camera = meshlet.center - way * meshlet.radius * distance;
                let d = meshlet.center - camera;
                if d.dot(axis) < cutoff * d.length() + meshlet.radius {
                    continue;
                }
                tested += 1;
                let start = meshlet.triangles as usize;
                let bytes = &meshlets.triangles[start..start + 3 * meshlet.triangle_count as usize];
                for corners in bytes.as_chunks::<3>().0 {
                    let [a, b, c] = corners.map(|corner| {
                        let vertex =
                            meshlets.vertices[(meshlet.vertices + u32::from(corner)) as usize];
                        positions[vertex as usize]
                    });
                    let normal = (b - a).cross(c - a);
                    assert!(
                        normal.dot(a - camera) >= -1e-4 * normal.length(),
                        "{meshlet:?} shows a triangle's front to {camera}"
                    );
                }
            }
        }
        assert!(
            tested > 0,
            "some cones hide their meshlets from some cameras"
        );
    }

    /// Inputs that make no sense don't panic or hang, and give levels that hold what any do.
    #[test]
    fn meshes_that_make_no_sense_dont_panic() {
        type Edit = fn(&mut Mesh);
        let cases: [(&str, Edit); 10] = [
            ("some not a number", |mesh| {
                mesh.positions
                    .iter_mut()
                    .step_by(7)
                    .for_each(|p| p[1] = f32::NAN);
            }),
            ("all not a number", |mesh| {
                (mesh.positions.iter_mut()).for_each(|p| *p = [f32::NAN; 3]);
            }),
            ("some infinite", |mesh| {
                mesh.positions
                    .iter_mut()
                    .step_by(5)
                    .for_each(|p| p[0] = f32::INFINITY);
            }),
            // The simplifier's error for these is not a number: the chain ends before it.
            ("opposite infinities", |mesh| {
                for (i, p) in mesh.positions.iter_mut().enumerate() {
                    p[2] = [f32::INFINITY, f32::NEG_INFINITY][i % 2];
                }
            }),
            ("extent past a float", |mesh| {
                for (i, p) in mesh.positions.iter_mut().enumerate() {
                    p[0] = [3e38, -3e38][i % 2];
                }
            }),
            ("enormous", |mesh| {
                mesh.positions.iter_mut().flatten().for_each(|c| *c *= 1e38);
            }),
            ("tiny", |mesh| {
                mesh.positions
                    .iter_mut()
                    .flatten()
                    .for_each(|c| *c *= 1e-40);
            }),
            ("one point", |mesh| {
                mesh.positions.iter_mut().for_each(|p| *p = [1.0; 3]);
            }),
            ("degenerate triangles", |mesh| {
                (mesh.indices.as_chunks_mut::<3>().0.iter_mut().step_by(2))
                    .for_each(|t| t[1] = t[0]);
            }),
            ("no triangles", |mesh| mesh.indices.clear()),
        ];
        for (name, edit) in cases {
            let mut mesh = grid(16);
            edit(&mut mesh);
            if let Ok(mut packed) = mesh.pack_raw() {
                let mut grown = packed.clone();
                optimize(&mut packed, false, false);
                check(name, &packed);
                optimize(&mut grown, false, true);
                let holds = |mesh: &ModelMesh| mesh.check(name).is_ok();
                assert_eq!(holds(&grown), holds(&packed), "{name}, cut out");
            }
        }
    }
}
