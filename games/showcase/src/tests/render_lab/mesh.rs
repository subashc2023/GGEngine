//! Meshes made in code, in meters: boxes, turned shapes, tubes, walls with openings, and surfaces
//! given by a formula, each with smooth normals and texture coordinates.

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

use gg_engine::math::{DAffine3, DMat3, DQuat, DVec2, DVec3, dvec2, dvec3, libm};

/// A corner of a [`Mesh`]'s triangles.
#[derive(Clone, Copy)]
pub(super) struct Vertex {
    pub(super) at: DVec3,
    pub(super) normal: DVec3,
    /// In meters unless its maker says otherwise. [`Mesh::texels`] scales it to a texture's.
    pub(super) uv: DVec2,
    /// What its material's color is multiplied by, linear.
    pub(super) tint: DVec3,
}

/// Triangles that share vertices, counterclockwise seen from outside.
#[derive(Clone, Default)]
pub(super) struct Mesh {
    pub(super) vertices: Vec<Vertex>,
    pub(super) triangles: Vec<[u32; 3]>,
}

/// A point of a turned shape's or an outline's line, and the way the shape's outside faces there.
pub(super) type Edge = (DVec2, DVec2);

impl Mesh {
    fn push(&mut self, at: DVec3, normal: DVec3, uv: DVec2) -> u32 {
        self.vertices.push(Vertex {
            at,
            normal,
            uv,
            tint: DVec3::ONE,
        });
        self.vertices.len() as u32 - 1
    }

    pub(super) fn add(&mut self, other: Mesh) {
        let first = self.vertices.len() as u32;
        self.vertices.extend(other.vertices);
        let moved = other.triangles.iter().map(|of| of.map(|at| at + first));
        self.triangles.extend(moved);
    }

    pub(super) fn of(parts: impl IntoIterator<Item = Mesh>) -> Self {
        let mut whole = Self::default();
        parts.into_iter().for_each(|part| whole.add(part));
        whole
    }

    /// Placed by `by`, whose scale may differ by axis but mirrors nothing.
    pub(super) fn placed(mut self, by: DAffine3) -> Self {
        let turn = by.matrix3.inverse().transpose();
        for vertex in &mut self.vertices {
            vertex.at = by.transform_point3(vertex.at);
            vertex.normal = (turn * vertex.normal).normalize();
        }
        self
    }

    pub(super) fn at(self, x: f64, y: f64, z: f64) -> Self {
        self.placed(DAffine3::from_translation(dvec3(x, y, z)))
    }

    /// Turned about +Y by `degrees`, counterclockwise seen from above.
    pub(super) fn turned(self, degrees: f64) -> Self {
        self.rotated(DVec3::Y, degrees)
    }

    pub(super) fn rotated(self, axis: DVec3, degrees: f64) -> Self {
        let turn = DQuat::from_axis_angle(axis, degrees * PI / 180.0);
        self.placed(DAffine3::from_quat(turn))
    }

    /// Its inside out: the same faces seen from the other side.
    pub(super) fn flipped(mut self) -> Self {
        for vertex in &mut self.vertices {
            vertex.normal = -vertex.normal;
        }
        for triangle in &mut self.triangles {
            triangle.swap(1, 2);
        }
        self
    }

    pub(super) fn tinted(mut self, tint: DVec3) -> Self {
        for vertex in &mut self.vertices {
            vertex.tint = tint;
        }
        self
    }

    /// Its texture coordinates so that a texture repeats every `meters`, first moved by `by`.
    pub(super) fn texels(mut self, meters: f64, by: DVec2) -> Self {
        for vertex in &mut self.vertices {
            vertex.uv = vertex.uv / meters + by;
        }
        self
    }

    /// Its texture coordinates turned a quarter, so that a grain along U runs along V.
    pub(super) fn quarter(mut self) -> Self {
        for vertex in &mut self.vertices {
            vertex.uv = dvec2(vertex.uv.y, -vertex.uv.x);
        }
        self
    }

    /// A grid of `columns` by `rows` quads, whose corners `corner` gives. It faces the way U's
    /// direction crossed with V's points.
    pub(super) fn grid(
        columns: usize,
        rows: usize,
        corner: impl Fn(usize, usize) -> (DVec3, DVec3, DVec2),
    ) -> Self {
        let mut mesh = Self::default();
        for j in 0..=rows {
            for i in 0..=columns {
                let (at, normal, uv) = corner(i, j);
                mesh.push(at, normal, uv);
            }
        }
        let across = columns as u32 + 1;
        for j in 0..rows as u32 {
            for i in 0..columns as u32 {
                let a = j * across + i;
                let (b, c, d) = (a + 1, a + across + 1, a + across);
                for triangle in [[a, b, c], [a, c, d]] {
                    let [p, q, r] = triangle.map(|at| mesh.vertices[at as usize].at);
                    // A pole's quads have one triangle of area.
                    if (q - p).cross(r - p).length_squared() > 1e-22 {
                        mesh.triangles.push(triangle);
                    }
                }
            }
        }
        mesh
    }

    /// The surface `point` gives over U and V from 0 to 1, whose normals are its own slopes'.
    /// Texture coordinates are U and V.
    pub(super) fn surface(columns: usize, rows: usize, point: impl Fn(f64, f64) -> DVec3) -> Self {
        const STEP: f64 = 1e-4;
        Self::grid(columns, rows, |i, j| {
            let (u, v) = (i as f64 / columns as f64, j as f64 / rows as f64);
            // At a pole the slope along one way is none: just off it, it's what it nears.
            let inside = |at: f64| at.clamp(STEP * 2.0, 1.0 - STEP * 2.0);
            let (a, b) = (inside(u), inside(v));
            let along = point(a + STEP, b) - point(a - STEP, b);
            let up = point(a, b + STEP) - point(a, b - STEP);
            (point(u, v), along.cross(up).normalize(), dvec2(u, v))
        })
    }

    /// A quad of `size` in X and Z facing up, its middle at the origin.
    pub(super) fn plate(size: DVec2) -> Self {
        Self::grid(1, 1, |i, j| {
            let at = size * (dvec2(i as f64, 1.0 - j as f64) - 0.5);
            (dvec3(at.x, 0.0, at.y), DVec3::Y, dvec2(at.x, -at.y))
        })
    }

    /// A box of `size` standing on the origin, its edges rounded by `radius` in `steps`, or sharp for
    /// a radius of 0, as what's seen from afar is. Each face
    /// takes its texture coordinates flat, along its longer side.
    pub(super) fn block(size: DVec3, radius: f64, steps: usize) -> Self {
        Self::faces(size, radius, steps, [true; 6])
    }

    /// Only the top of a [`block`](Self::block), down to the middle of its rounded edges, as paving
    /// shows.
    pub(super) fn paver(size: DVec3, radius: f64) -> Self {
        Self::faces(size, radius, 1, [false, false, true, false, false, false])
    }

    /// The faces of a [`block`](Self::block) that `kept` names, the others left out as nothing sees
    /// them: toward +X, -X, +Y, -Y, +Z and -Z.
    pub(super) fn faces(size: DVec3, radius: f64, steps: usize, kept: [bool; 6]) -> Self {
        if steps == 1 && radius > 0.0 && kept.iter().filter(|kept| **kept).count() > 1 {
            return Self::beveled(size, radius, kept);
        }
        let half = size / 2.0;
        let core = half - radius;
        // Where a face's lines cross it: where in the core, and the slope outward.
        let round = |at: usize| libm::tan(FRAC_PI_4 * at as f64 / steps as f64);
        let lines: Vec<(f64, f64)> = if radius > 0.0 {
            let low = (0..=steps).rev().map(|at| (-1.0, -round(at)));
            low.chain((0..=steps).map(|at| (1.0, round(at)))).collect()
        } else {
            vec![(-1.0, 0.0), (1.0, 0.0)]
        };
        let last = lines.len() - 1;
        let faces = [
            (DVec3::X, DVec3::NEG_Z, DVec3::Y),
            (DVec3::NEG_X, DVec3::Z, DVec3::Y),
            (DVec3::Y, DVec3::X, DVec3::NEG_Z),
            (DVec3::NEG_Y, DVec3::X, DVec3::Z),
            (DVec3::Z, DVec3::X, DVec3::Y),
            (DVec3::NEG_Z, DVec3::NEG_X, DVec3::Y),
        ];
        let shown = faces.into_iter().zip(kept).filter(|(_, kept)| *kept);
        Self::of(shown.map(|((out, across, up), _)| {
            let reach = |way: DVec3, of: DVec3| (way * of).element_sum().abs();
            let long = reach(across, size) >= reach(up, size);
            Self::grid(last, last, |i, j| {
                let ((side, slope), (top, rise)) = (lines[i], lines[j]);
                let normal = (out + across * slope + up * rise).normalize();
                let inner = (out + across * side + up * top) * core;
                let at = inner + normal * radius;
                let (u, v) = (at.dot(across), at.dot(up));
                let uv = if long { dvec2(u, v) } else { dvec2(v, -u) };
                (at + DVec3::Y * half.y, normal, uv)
            })
        }))
    }

    /// A [`block`](Self::block) whose edges are one flat strip each, shaded round as its corners'
    /// normals turn over it: 24 vertices, a corner of each face's.
    fn beveled(size: DVec3, radius: f64, kept: [bool; 6]) -> Self {
        let half = size / 2.0;
        let mut mesh = Self::default();
        let sign = |corner: usize| {
            DVec3::from_array(
                [0, 1, 2].map(|axis| if corner >> axis & 1 == 1 { 1.0 } else { -1.0 }),
            )
        };
        // Which face of an axis a corner is on, in `kept`'s order.
        let face = |corner: usize, axis: usize| 2 * axis + usize::from(corner >> axis & 1 == 0);
        for corner in 0..8 {
            for axis in 0..3 {
                let way = sign(corner);
                let out = DVec3::AXES[axis] * way[axis];
                let at = (half - radius) * way + out * radius;
                // The same flat coordinates a finer block's faces have, along the longer side.
                let (across, up) = match (axis, way[axis] > 0.0) {
                    (0, true) => (DVec3::NEG_Z, DVec3::Y),
                    (0, false) => (DVec3::Z, DVec3::Y),
                    (1, true) => (DVec3::X, DVec3::NEG_Z),
                    (1, false) => (DVec3::X, DVec3::Z),
                    (_, true) => (DVec3::X, DVec3::Y),
                    (_, false) => (DVec3::NEG_X, DVec3::Y),
                };
                let reach = |way: DVec3| (way * size).element_sum().abs();
                let (u, v) = (at.dot(across), at.dot(up));
                let long = reach(across) >= reach(up);
                let uv = if long { dvec2(u, v) } else { dvec2(v, -u) };
                mesh.push(at + DVec3::Y * half.y, out, uv);
            }
        }
        let vertex = |corner: usize, axis: usize| (3 * corner + axis) as u32;
        let mut polygon = |corners: &[u32]| {
            let of = |at: u32| mesh.vertices[at as usize];
            let [a, b, c] = [corners[0], corners[1], corners[2]].map(of);
            let out: DVec3 = corners.iter().map(|at| of(*at).normal).sum();
            let turned = (b.at - a.at).cross(c.at - a.at).dot(out) < 0.0;
            for after in 2..corners.len() {
                let [b, c] = [corners[after - 1], corners[after]];
                let [b, c] = if turned { [c, b] } else { [b, c] };
                mesh.triangles.push([corners[0], b, c]);
            }
        };
        for axis in 0..3 {
            let (next, last) = ((axis + 1) % 3, (axis + 2) % 3);
            for side in 0..2 {
                // The face, round its corners.
                let corner = |a: usize, b: usize| side << axis | a << next | b << last;
                let round = [corner(0, 0), corner(1, 0), corner(1, 1), corner(0, 1)];
                if kept[face(round[0], axis)] {
                    polygon(&round.map(|corner| vertex(corner, axis)));
                }
                // The four edges along the axis, by the pair of faces each is between.
                let edge =
                    |a: usize, b: usize| [a << next | b << last, 1 << axis | a << next | b << last];
                for (a, b) in [(side, 0), (side, 1)] {
                    let [low, high] = edge(a, b);
                    if kept[face(low, next)] && kept[face(low, last)] {
                        polygon(&[
                            vertex(low, next),
                            vertex(high, next),
                            vertex(high, last),
                            vertex(low, last),
                        ]);
                    }
                }
            }
        }
        for corner in 0..8 {
            if [0, 1, 2].iter().all(|axis| kept[face(corner, *axis)]) {
                polygon(&[vertex(corner, 0), vertex(corner, 1), vertex(corner, 2)]);
            }
        }
        // Only the corners a face kept has.
        let shown: Vec<bool> = (0..24).map(|at| kept[face(at / 3, at % 3)]).collect();
        let mut places = [0; 24];
        let mut count = 0;
        for (place, shown) in places.iter_mut().zip(&shown) {
            *place = count;
            count += u32::from(*shown);
        }
        let mut kept = shown.iter();
        mesh.vertices.retain(|_| *kept.next().expect("a corner"));
        for triangle in &mut mesh.triangles {
            *triangle = triangle.map(|at| places[at as usize]);
        }
        mesh
    }

    /// `line` turned about Y in `sides`: each point's X is its radius. Its line goes with the
    /// outside on its right. Texture coordinates are meters round the widest part and along it.
    pub(super) fn turned_from(line: &[Edge], sides: usize) -> Self {
        let mut lengths = vec![0.0];
        let mut widest: f64 = 0.0;
        for pair in line.windows(2) {
            lengths.push(lengths[lengths.len() - 1] + pair[0].0.distance(pair[1].0));
            widest = widest.max(pair[1].0.x);
        }
        Self::grid(sides, line.len() - 1, |i, j| {
            let turn = TAU * (i % sides) as f64 / sides as f64;
            let way = dvec3(libm::sin(turn), 0.0, libm::cos(turn));
            let (at, normal) = line[j];
            let around = TAU * widest * i as f64 / sides as f64;
            (
                way * at.x + DVec3::Y * at.y,
                way * normal.x + DVec3::Y * normal.y,
                dvec2(around, lengths[j]),
            )
        })
    }

    /// A tube along `path`, as thick as `radius` says at each of its points, in `sides`, its ends
    /// closed by half balls.
    pub(super) fn tube(path: &[DVec3], radius: impl Fn(usize) -> f64, sides: usize) -> Self {
        let last = path.len() - 1;
        let along = |at: usize| (path[(at + 1).min(last)] - path[at.max(1) - 1]).normalize();
        // The side way carried along, so that the tube never twists.
        let mut side = along(0).any_orthonormal_vector();
        let mut rings: Vec<(DVec3, DVec3, DVec3, DVec3, f64)> = Vec::new();
        for (at, &point) in path.iter().enumerate() {
            let way = along(at);
            side = (side - way * side.dot(way)).normalize();
            rings.push((point, way, side, way.cross(side), radius(at)));
        }
        // A thin tube's ends are too small to look round.
        let cap = if sides > 9 { 3 } else { 1 };
        let rows = path.len() + 2 * cap;
        let mut length = 0.0;
        let lengths: Vec<f64> = (0..path.len())
            .map(|at| {
                length += path[at].distance(path[at.max(1) - 1]);
                length
            })
            .collect();
        Self::grid(sides, rows - 1, |i, j| {
            let at = j.saturating_sub(cap).min(last);
            let (point, way, across, up, radius) = rings[at];
            // How far past the end the cap's ring leans: none along the tube.
            let lean = if j < cap {
                -FRAC_PI_2 * (cap - j) as f64 / cap as f64
            } else if j > last + cap {
                FRAC_PI_2 * (j - last - cap) as f64 / cap as f64
            } else {
                0.0
            };
            let turn = TAU * (i % sides) as f64 / sides as f64;
            let out = across * libm::cos(turn) + up * libm::sin(turn);
            let normal = out * libm::cos(lean) + way * libm::sin(lean);
            let uv = dvec2(
                TAU * radius * i as f64 / sides as f64,
                lengths[at] + radius * libm::sin(lean),
            );
            (point + normal * radius, normal, uv)
        })
    }

    /// A ball of `radius` about the origin.
    pub(super) fn ball(radius: f64, sides: usize) -> Self {
        let rings = sides / 2;
        let line: Vec<Edge> = (0..=rings)
            .map(|at| PI * at as f64 / rings as f64)
            .map(|turn| dvec2(libm::sin(turn), -libm::cos(turn)))
            .map(|way| (way * radius, way))
            .collect();
        let mut ball = Self::turned_from(&line, sides);
        for vertex in &mut ball.vertices {
            vertex.normal = vertex.normal.normalize();
        }
        ball
    }
}

/// A line through `points`, each an X, a Y and the radius its corner is rounded by, in `steps`.
/// Its outside is on the right of its way. A corner of radius 0 is sharp, and one without room for its
/// radius is rounded as far as its sides let it.
pub(super) fn rounded(points: &[[f64; 3]], steps: usize) -> Vec<Edge> {
    let right = |way: DVec2| dvec2(way.y, -way.x);
    let mut line = Vec::new();
    let last = points.len() - 1;
    for (at, &[x, y, radius]) in points.iter().enumerate() {
        let corner = dvec2(x, y);
        let to = |other: usize| dvec2(points[other][0], points[other][1]);
        if at == 0 {
            line.push((corner, right((to(1) - corner).normalize())));
            continue;
        }
        let into = (corner - to(at - 1)).normalize();
        if at == last {
            line.push((corner, right(into)));
            continue;
        }
        let onward = (to(at + 1) - corner).normalize();
        if radius <= 0.0 {
            line.extend([(corner, right(into)), (corner, right(onward))]);
            continue;
        }
        // The arc that meets both sides, its middle on the corner's bisector.
        let bend = libm::acos(into.dot(onward).clamp(-1.0, 1.0));
        let slope = libm::tan(bend / 2.0);
        // As much as both sides have room for.
        let room = corner.distance(to(at - 1)).min(corner.distance(to(at + 1))) * 0.49;
        let back = (radius * slope).min(room);
        let radius = back / slope;
        let turns = into.perp_dot(onward).signum();
        let start = corner - into * back;
        let middle = start - right(into) * radius * turns;
        for step in 0..=steps {
            let turn = bend * turns * step as f64 / steps as f64;
            let normal = DVec2::from_angle(turn).rotate(right(into));
            line.push((middle + normal * radius * turns, normal));
        }
    }
    line
}

/// A smooth line through `points` (Catmull and Rom's), `steps` between each two, its outside on the
/// right.
pub(super) fn curve(points: &[[f64; 2]], steps: usize) -> Vec<Edge> {
    let last = points.len() as isize - 1;
    let point = |at: isize| {
        let [x, y] = points[at.clamp(0, last) as usize];
        dvec2(x, y)
    };
    let mut line = Vec::new();
    for at in 0..last {
        let [a, b, c, d] = [-1, 0, 1, 2].map(|by| point(at + by));
        for step in 0..=steps {
            if step == steps && at < last - 1 {
                continue;
            }
            let t = step as f64 / steps as f64;
            let place = 0.5
                * (b * 2.0
                    + (c - a) * t
                    + (a * 2.0 - b * 5.0 + c * 4.0 - d) * t * t
                    + (b * 3.0 - a - c * 3.0 + d) * t * t * t);
            let slope = 0.5
                * ((c - a)
                    + (a * 2.0 - b * 5.0 + c * 4.0 - d) * 2.0 * t
                    + (b * 3.0 - a - c * 3.0 + d) * 3.0 * t * t);
            let way = slope.normalize();
            line.push((place, dvec2(way.y, -way.x)));
        }
    }
    line
}

/// A smooth path through `points`, `steps` between each two.
pub(super) fn path(points: &[DVec3], steps: usize) -> Vec<DVec3> {
    let last = points.len() as isize - 1;
    let mut line = Vec::new();
    for at in 0..last {
        let [a, b, c, d] = [-1, 0, 1, 2].map(|by| points[(at + by).clamp(0, last) as usize]);
        for step in 0..steps {
            let t = step as f64 / steps as f64;
            line.push(
                0.5 * (b * 2.0
                    + (c - a) * t
                    + (a * 2.0 - b * 5.0 + c * 4.0 - d) * t * t
                    + (b * 3.0 - a - c * 3.0 + d) * t * t * t),
            );
        }
    }
    line.push(points[last as usize]);
    line
}

/// An opening in a [`wall`]: its middle, its width, its sill, and where its top is or its round
/// arch springs from. A sill at the wall's foot or under it is none.
#[derive(Clone, Copy)]
pub(super) struct Opening {
    pub(super) x: f64,
    pub(super) width: f64,
    pub(super) sill: f64,
    pub(super) top: f64,
    pub(super) arched: bool,
}

/// A wall of `size` standing on the plane z = 0's X axis, half its thickness each side, its
/// `openings` from left to right. The openings' edges are rounded by `radius`.
pub(super) fn wall(size: DVec3, openings: &[Opening], radius: f64) -> Mesh {
    const ARCH: usize = 24;
    const ROUND: usize = 3;
    let half = size.z / 2.0;
    let mut mesh = Mesh::default();
    // The face toward +Z, as strips up and down: each from X to X, with its feet and tops there.
    let mut strips: Vec<[DVec2; 4]> = Vec::new();
    let mut strip = |x: [f64; 2], low: [f64; 2], high: [f64; 2]| {
        strips.push([
            dvec2(x[0], low[0]),
            dvec2(x[1], low[1]),
            dvec2(x[1], high[1]),
            dvec2(x[0], high[0]),
        ]);
    };
    let mut from = -size.x / 2.0;
    for opening in openings {
        let reach = opening.width / 2.0 + radius;
        let (left, right) = (opening.x - reach, opening.x + reach);
        strip([from, left], [0.0; 2], [size.y; 2]);
        if opening.sill > radius {
            strip([left, right], [0.0; 2], [opening.sill - radius; 2]);
        }
        if opening.arched {
            let over = |step: usize| {
                let turn = PI * (1.0 - step as f64 / ARCH as f64);
                let x = opening.x + reach * libm::cos(turn);
                (x, opening.top + reach * libm::sin(turn))
            };
            for step in 0..ARCH {
                let ((a, low), (b, high)) = (over(step), over(step + 1));
                strip([a, b], [low, high], [size.y; 2]);
            }
        } else {
            strip([left, right], [opening.top + radius; 2], [size.y; 2]);
        }
        from = right;
    }
    strip([from, size.x / 2.0], [0.0; 2], [size.y; 2]);
    for corners in strips {
        for face in [1.0, -1.0] {
            let quad = corners.map(|at| {
                mesh.push(
                    at.extend(half * face),
                    DVec3::Z * face,
                    dvec2(at.x * face, at.y),
                )
            });
            let [a, b, c, d] = quad;
            mesh.triangles.extend(if face > 0.0 {
                [[a, b, c], [a, c, d]]
            } else {
                [[a, c, b], [a, d, c]]
            });
        }
    }
    // Its ends and its top.
    for face in [1.0, -1.0] {
        let end = Mesh::grid(1, 1, |i, j| {
            let (z, y) = (half * (1.0 - 2.0 * i as f64) * face, size.y * j as f64);
            let at = dvec3(face * size.x / 2.0, y, z);
            (at, DVec3::X * face, dvec2(z, y))
        });
        mesh.add(end);
    }
    mesh.add(Mesh::plate(dvec2(size.x, size.z)).at(0.0, size.y, 0.0));
    // Round each opening: up its right side, over, down its left, and along its sill.
    for opening in openings {
        let reach = opening.width / 2.0;
        let (left, right) = (opening.x - reach, opening.x + reach);
        let open = opening.sill <= radius;
        let sill = if open { 0.0 } else { opening.sill };
        // Each point: where, the way into the opening, and the miter its rounding is set back by.
        let mut sides: Vec<Vec<(DVec2, DVec2, DVec2)>> = Vec::new();
        let foot = if open { 0.0 } else { 1.0 };
        let over = if opening.arched { 0.0 } else { 1.0 };
        sides.push(vec![
            (dvec2(right, sill), DVec2::NEG_X, dvec2(-1.0, foot)),
            (dvec2(right, opening.top), DVec2::NEG_X, dvec2(-1.0, -over)),
        ]);
        if opening.arched {
            let arch = (0..=ARCH).map(|step| {
                let turn = PI * step as f64 / ARCH as f64;
                let way = dvec2(libm::cos(turn), libm::sin(turn));
                (dvec2(opening.x, opening.top) + way * reach, -way, -way)
            });
            sides.push(arch.collect());
        } else {
            sides.push(vec![
                (dvec2(right, opening.top), DVec2::NEG_Y, dvec2(-1.0, -1.0)),
                (dvec2(left, opening.top), DVec2::NEG_Y, dvec2(1.0, -1.0)),
            ]);
        }
        sides.push(vec![
            (dvec2(left, opening.top), DVec2::X, dvec2(1.0, -over)),
            (dvec2(left, sill), DVec2::X, dvec2(1.0, foot)),
        ]);
        if !open {
            sides.push(vec![
                (dvec2(left, sill), DVec2::Y, dvec2(1.0, 1.0)),
                (dvec2(right, sill), DVec2::Y, dvec2(-1.0, 1.0)),
            ]);
        }
        for side in sides {
            let rows = 2 * ROUND + 1;
            mesh.add(Mesh::grid(side.len() - 1, rows, |i, j| {
                let (at, normal, miter) = side[i];
                let face = if j <= ROUND { 1.0 } else { -1.0 };
                let step = if j <= ROUND { j } else { rows - j };
                let turn = FRAC_PI_2 * step as f64 / ROUND as f64;
                let (into, ahead) = (libm::sin(turn), libm::cos(turn));
                let at = at - miter * radius * (1.0 - into);
                let z = face * (half - radius * (1.0 - ahead));
                let along = side[0].0.distance(side[i].0);
                (
                    at.extend(z),
                    (normal * into).extend(ahead * face),
                    dvec2(z, along),
                )
            }));
        }
    }
    mesh
}

/// The turn that takes +Y to `way`.
pub(super) fn upright(way: DVec3) -> DAffine3 {
    let side = way.any_orthonormal_vector();
    DAffine3::from_mat3(DMat3::from_cols(side, way, side.cross(way)))
}
