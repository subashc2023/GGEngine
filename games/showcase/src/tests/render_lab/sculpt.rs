//! Sculpted meshes: the surface where a formula of space is zero, as shapes blended into each
//! other give it.

use std::collections::{BTreeMap, BTreeSet};

use gg_engine::math::{DVec2, DVec3, dvec2, dvec3};

use super::mesh::{Mesh, Vertex};

/// The smaller of two distances, blended where they're within `soft` of each other (Quilez's
/// polynomial).
pub(super) fn join(a: f64, b: f64, soft: f64) -> f64 {
    let near = (soft - (a - b).abs()).max(0.0) / soft;
    a.min(b) - near * near * soft / 4.0
}

/// `a` with `b` taken out of it, its edge blended by `soft`.
pub(super) fn cut(a: f64, b: f64, soft: f64) -> f64 {
    -join(-a, b, soft)
}

pub(super) fn ball(at: DVec3, middle: [f64; 3], radius: f64) -> f64 {
    at.distance(DVec3::from_array(middle)) - radius
}

/// About how far `at` is from an ellipsoid: exact where it's a ball, and near its surface.
pub(super) fn ellipsoid(at: DVec3, middle: [f64; 3], radii: [f64; 3]) -> f64 {
    let (at, radii) = (at - DVec3::from_array(middle), DVec3::from_array(radii));
    let near = (at / radii).length();
    let steep = (at / (radii * radii)).length();
    if steep < 1e-9 {
        return -radii.min_element();
    }
    near * (near - 1.0) / steep
}

/// How far `at` is from a rod from `a` to `b`, `thick` at each.
pub(super) fn rod(at: DVec3, a: [f64; 3], b: [f64; 3], thick: [f64; 2]) -> f64 {
    let (a, b) = (DVec3::from_array(a), DVec3::from_array(b));
    let along = ((at - a).dot(b - a) / (b - a).length_squared()).clamp(0.0, 1.0);
    at.distance(a.lerp(b, along)) - (thick[0] + (thick[1] - thick[0]) * along)
}

/// How far `at` is from a box of half sizes `half` about the origin, its edges rounded by `round`.
pub(super) fn slab(at: DVec3, half: [f64; 3], round: f64) -> f64 {
    let out = at.abs() - (DVec3::from_array(half) - round);
    out.max(DVec3::ZERO).length() + out.max_element().min(0.0) - round
}

/// Lines from `from` to `to`, `fine` apart within each of `about`'s ranges, a middle and how far it
/// goes each way, and up to `coarse` apart farther off.
pub(super) fn lines(from: f64, to: f64, about: &[(f64, f64)], fine: f64, coarse: f64) -> Vec<f64> {
    let mut lines = vec![from];
    let mut at = from;
    while at < to {
        let off = (about.iter())
            .map(|(middle, near)| ((at + fine / 2.0 - middle).abs() - near).max(0.0))
            .fold(f64::MAX, f64::min);
        at += (fine + 0.4 * off).min(coarse);
        lines.push(at);
    }
    lines
}

/// The surface where `far`, a distance below 0 inside, is 0, over a grid of `lines` along X, Y and
/// Z, by surface nets. Each corner is moved onto the surface, and its normal is `far`'s slope.
/// The surface must lie within the grid.
///
/// `far` may be off as distances go, but by less than half.
pub(super) fn sculpted(lines: &[Vec<f64>; 3], far: impl Fn(DVec3) -> f64) -> Mesh {
    const BLOCK: usize = 6;
    let count = [0, 1, 2].map(|axis| lines[axis].len());
    let place = |x: usize, y: usize, z: usize| dvec3(lines[0][x], lines[1][y], lines[2][z]);
    let index = |x: usize, y: usize, z: usize| (z * count[1] + y) * count[0] + x;
    // Values where the surface may pass; a block it's far from keeps its middle's sign.
    let mut values = vec![1.0_f64; count.iter().product()];
    for z in (0..count[2]).step_by(BLOCK) {
        for y in (0..count[1]).step_by(BLOCK) {
            for x in (0..count[0]).step_by(BLOCK) {
                let ends = [x, y, z].map(|from| from + BLOCK);
                let last = [0, 1, 2].map(|axis| ends[axis].min(count[axis] - 1));
                let (low, high) = (place(x, y, z), place(last[0], last[1], last[2]));
                let middle = far((low + high) / 2.0);
                let passes = middle.abs() < low.distance(high);
                for k in z..ends[2].min(count[2]) {
                    for j in y..ends[1].min(count[1]) {
                        for i in x..ends[0].min(count[0]) {
                            values[index(i, j, k)] =
                                if passes { far(place(i, j, k)) } else { middle };
                        }
                    }
                }
            }
        }
    }
    let slope = |at: DVec3| {
        const STEP: f64 = 2e-4;
        let along = |way: DVec3| far(at + way * STEP) - far(at - way * STEP);
        dvec3(along(DVec3::X), along(DVec3::Y), along(DVec3::Z)) / (2.0 * STEP)
    };
    let mut mesh = Mesh::default();
    let mut corner = vec![u32::MAX; values.len()];
    let around: [[usize; 3]; 8] = std::array::from_fn(|of| [of & 1, (of >> 1) & 1, (of >> 2) & 1]);
    for z in 0..count[2] - 1 {
        for y in 0..count[1] - 1 {
            for x in 0..count[0] - 1 {
                let held = around.map(|[i, j, k]| values[index(x + i, y + j, z + k)]);
                let inside = held.iter().filter(|value| **value < 0.0).count();
                if inside == 0 || inside == 8 {
                    continue;
                }
                let (mut sum, mut crossings) = (DVec3::ZERO, 0.0);
                for a in 0..8 {
                    for axis in 0..3 {
                        let b = a | (1 << axis);
                        if b == a || (held[a] < 0.0) == (held[b] < 0.0) {
                            continue;
                        }
                        let [p, q] = [a, b].map(|of| {
                            let [i, j, k] = around[of];
                            place(x + i, y + j, z + k)
                        });
                        sum += p.lerp(q, held[a] / (held[a] - held[b]));
                        crossings += 1.0;
                    }
                }
                let mut at = sum / crossings;
                let (low, high) = (place(x, y, z), place(x + 1, y + 1, z + 1));
                let steep = slope(at);
                let down = steep / steep.length_squared().max(1e-6);
                for _ in 0..3 {
                    // Never into another cell's place, where faces would fold.
                    at = (at - down * far(at)).clamp(low, high);
                }
                corner[index(x, y, z)] = mesh.vertices.len() as u32;
                mesh.vertices.push(Vertex {
                    at,
                    normal: slope(at).normalize(),
                    uv: DVec2::ZERO,
                    tint: DVec3::ONE,
                });
            }
        }
    }
    // A quad for each of the grid's edges the surface crosses, between the four cells round it.
    for z in 1..count[2] - 1 {
        for y in 1..count[1] - 1 {
            for x in 1..count[0] - 1 {
                let here = values[index(x, y, z)] < 0.0;
                let next = [
                    values[index(x + 1, y, z)],
                    values[index(x, y + 1, z)],
                    values[index(x, y, z + 1)],
                ];
                for (axis, next) in next.into_iter().enumerate() {
                    if here == (next < 0.0) {
                        continue;
                    }
                    // The other two axes, in the order that turns counterclockwise about this one.
                    let cell = |a: usize, b: usize| {
                        let mut at = [x, y, z];
                        at[(axis + 1) % 3] -= a;
                        at[(axis + 2) % 3] -= b;
                        corner[index(at[0], at[1], at[2])]
                    };
                    let quad = [cell(1, 1), cell(0, 1), cell(0, 0), cell(1, 0)];
                    let [a, b, c, d] = if here {
                        quad
                    } else {
                        [quad[3], quad[2], quad[1], quad[0]]
                    };
                    // Cut along the diagonal that bends less.
                    let normal = |of: u32| mesh.vertices[of as usize].normal;
                    if normal(a).dot(normal(c)) >= normal(b).dot(normal(d)) {
                        mesh.triangles.extend([[a, b, c], [a, c, d]]);
                    } else {
                        mesh.triangles.extend([[a, b, d], [b, c, d]]);
                    }
                }
            }
        }
    }
    mesh
}

/// Which way a curve through space bends in the plane of X and Y: the point on the line through
/// `points` nearest in X, its Y.
pub(super) fn along(points: &[[f64; 2]], x: f64) -> f64 {
    let last = points.len() - 1;
    let after = points
        .iter()
        .position(|of| of[0] >= x)
        .unwrap_or(last)
        .max(1);
    let point = |at: isize| {
        let [x, y] = points[at.clamp(0, last as isize) as usize];
        dvec2(x, y)
    };
    let at = after as isize;
    let [a, b, c, d] = [-2, -1, 0, 1].map(|by| point(at + by));
    let t = ((x - b.x) / (c.x - b.x)).clamp(0.0, 1.0);
    // Hermite's, its slopes the neighbors' (Catmull and Rom's over uneven steps).
    let slope = |from: DVec2, to: DVec2| {
        if to.x > from.x {
            (to.y - from.y) / (to.x - from.x) * (c.x - b.x)
        } else {
            0.0
        }
    };
    let (m, n) = (slope(a, c), slope(b, d));
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * b.y
        + (t3 - 2.0 * t2 + t) * m
        + (3.0 * t2 - 2.0 * t3) * c.y
        + (t3 - t2) * n
}

/// `mesh` with an edge cut in half wherever one of `lines`, each a distance from a line that is to
/// part the mesh, isn't straight along it to within `by`, near where that line is 0. Each middle
/// is put on the surface where `far` is 0. Both faces at an edge cut it alike, so none part.
pub(super) fn refined(
    mesh: &Mesh,
    far: impl Fn(DVec3) -> f64,
    lines: &[fn(DVec3) -> f64],
    by: f64,
) -> Mesh {
    let slope = |at: DVec3| {
        const STEP: f64 = 2e-4;
        let along = |way: DVec3| far(at + way * STEP) - far(at - way * STEP);
        dvec3(along(DVec3::X), along(DVec3::Y), along(DVec3::Z)) / (2.0 * STEP)
    };
    let mut fine = Mesh {
        vertices: mesh.vertices.clone(),
        triangles: Vec::new(),
    };
    let mut middles = BTreeMap::new();
    for triangle in &mesh.triangles {
        let cut = [0, 1, 2].map(|side| {
            let (from, to) = (triangle[side], triangle[(side + 1) % 3]);
            *middles
                .entry((from.min(to), from.max(to)))
                .or_insert_with(|| {
                    let [a, b] = [from.min(to), from.max(to)].map(|of| mesh.vertices[of as usize]);
                    let long = a.at.distance(b.at);
                    let mut at = (a.at + b.at) / 2.0;
                    let bends = |line: &fn(DVec3) -> f64| {
                        let middle = line(at);
                        middle.abs() < 0.6 * long
                            && ((line(a.at) + line(b.at)) / 2.0 - middle).abs() > by
                    };
                    if !lines.iter().any(bends) {
                        return None;
                    }
                    for _ in 0..3 {
                        let steep = slope(at);
                        at -= steep * (far(at) / steep.length_squared().max(1e-6));
                    }
                    fine.vertices.push(Vertex {
                        at,
                        normal: slope(at).normalize(),
                        uv: (a.uv + b.uv) / 2.0,
                        tint: a.tint,
                    });
                    Some(fine.vertices.len() as u32 - 1)
                })
        });
        // Its outline, corners and middles, from a corner whose own side is cut if one is.
        let first = (0..3).find(|&side| cut[side].is_some()).unwrap_or(0);
        let [a, b, c] = [0, 1, 2].map(|by| triangle[(first + by) % 3]);
        let [ab, bc, ca] = [0, 1, 2].map(|by| cut[(first + by) % 3]);
        match (ab, bc, ca) {
            (Some(ab), Some(bc), Some(ca)) => {
                fine.triangles
                    .extend([[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]]);
            }
            (Some(ab), Some(bc), None) => {
                fine.triangles
                    .extend([[ab, b, bc], [a, ab, bc], [a, bc, c]]);
            }
            (Some(ab), None, Some(ca)) => {
                fine.triangles
                    .extend([[a, ab, ca], [ab, b, c], [ab, c, ca]]);
            }
            (Some(ab), None, None) => fine.triangles.extend([[a, ab, c], [ab, b, c]]),
            _ => fine.triangles.push([a, b, c]),
        }
    }
    fine
}

/// `strip`, a band of a surface, as the bottom of a groove `deep` under it, with the groove's
/// sides. The surface round it stays joined to them.
pub(super) fn sunk(strip: &Mesh, deep: f64) -> Mesh {
    let mut groove = strip.clone();
    for vertex in &mut groove.vertices {
        vertex.at -= vertex.normal * deep;
    }
    // An edge of one face alone is the band's own.
    let mut edges = BTreeSet::new();
    for triangle in &strip.triangles {
        for (&from, &to) in triangle.iter().zip(triangle.iter().cycle().skip(1)) {
            if !edges.remove(&(to, from)) {
                edges.insert((from, to));
            }
        }
    }
    // Its sides, whose corners are shared along the band: one at the surface, and one below it.
    let mut sides: BTreeMap<u32, (u32, DVec3)> = BTreeMap::new();
    for &(from, to) in &edges {
        let [a, b] = [from, to].map(|of| strip.vertices[of as usize]);
        // A side faces into the groove, over the band.
        let into = a.normal.cross(b.at - a.at).normalize_or_zero();
        for of in [from, to] {
            let corner = sides.entry(of).or_insert_with(|| {
                let on = groove.vertices.len() as u32;
                let low = groove.vertices[of as usize];
                groove.vertices.extend([strip.vertices[of as usize], low]);
                (on, DVec3::ZERO)
            });
            corner.1 += into;
        }
    }
    for (of, (on, into)) in &sides {
        let normal = into.normalize_or(strip.vertices[*of as usize].normal);
        for at in [*on, on + 1] {
            groove.vertices[at as usize].normal = normal;
        }
    }
    for (from, to) in &edges {
        let (a, b) = (sides[from].0, sides[to].0);
        groove.triangles.extend([[a, b, b + 1], [a, b + 1, a + 1]]);
    }
    groove
}

/// `mesh` in two: where `inside` is below 0, then the rest. Triangles it passes through are cut
/// where it's 0, so the seam is as smooth as `inside` is.
pub(super) fn split(mesh: &Mesh, inside: impl Fn(DVec3) -> f64) -> [Mesh; 2] {
    let values: Vec<f64> = mesh.vertices.iter().map(|of| inside(of.at)).collect();
    let mut parts = [Mesh::default(), Mesh::default()];
    // Each part's corner for each of the mesh's, and for each edge cut, once.
    let mut known = [vec![u32::MAX; values.len()], vec![u32::MAX; values.len()]];
    let mut cuts = [BTreeMap::new(), BTreeMap::new()];
    for triangle in &mesh.triangles {
        for (part, of) in parts.iter_mut().zip(0..2) {
            let within = |at: u32| (values[at as usize] < 0.0) == (of == 0);
            let mut corners: Vec<u32> = Vec::with_capacity(4);
            for (&from, &to) in triangle.iter().zip(triangle.iter().cycle().skip(1)) {
                if within(from) {
                    let slot = &mut known[of][from as usize];
                    if *slot == u32::MAX {
                        *slot = part.vertices.len() as u32;
                        part.vertices.push(mesh.vertices[from as usize]);
                    }
                    corners.push(*slot);
                }
                if within(from) != within(to) {
                    let edge = (from.min(to), from.max(to));
                    let corner = cuts[of].entry(edge).or_insert_with(|| {
                        let [a, b] = [edge.0, edge.1].map(|at| at as usize);
                        let (p, q) = (&mesh.vertices[a], &mesh.vertices[b]);
                        let by = values[a] / (values[a] - values[b]);
                        part.vertices.push(Vertex {
                            at: p.at.lerp(q.at, by),
                            normal: p.normal.lerp(q.normal, by).normalize(),
                            uv: p.uv.lerp(q.uv, by),
                            tint: p.tint,
                        });
                        part.vertices.len() as u32 - 1
                    });
                    corners.push(*corner);
                }
            }
            for after in 2..corners.len() {
                part.triangles
                    .push([corners[0], corners[after - 1], corners[after]]);
            }
        }
    }
    parts
}
