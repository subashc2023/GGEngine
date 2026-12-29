//! Solids given in flat faces: their faces, the light over them, and flat outlines as triangles.

use gg_core::math::{Mat3, Vec2, Vec3, libm};

use crate::shape::{Solid, polygon};

/// How light runs over the edges between a solid's faces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shading {
    /// Smooth where two faces turn by less than 28°, and sharp where they turn more. What's rounded in
    /// two facets or more is smooth.
    #[default]
    Usual,
    /// Each face is lit as one.
    Flat,
    /// Smooth up to a turn of 80°, so sides stand for a round.
    Smooth,
}

impl Shading {
    /// The cosine between two faces over which light runs on.
    fn crease(self) -> f32 {
        match self {
            Self::Usual => 0.88,
            Self::Flat => 2.0,
            Self::Smooth => 0.174,
        }
    }
}

/// A box whose edges are cut `by` metres in, each in so many `facets`.
#[derive(Clone, Debug)]
pub(crate) struct Faceted {
    pub(crate) at: Vec3,
    pub(crate) half: Vec3,
    pub(crate) by: f32,
    pub(crate) facets: u32,
    pub(crate) shading: Shading,
    /// Its faces' planes where x, y and z are over 0, each its normal and how far along it.
    planes: Vec<(Vec3, f32)>,
}

/// An outline of radius and height turned in so many flat sides, its corners at the radius.
#[derive(Clone, Debug)]
pub(crate) struct Sided {
    pub(crate) at: Vec3,
    /// From its own space, its axis along z and a corner along x, to the model's.
    pub(crate) turn: Mat3,
    /// Counterclockwise.
    pub(crate) outline: Vec<Vec2>,
    pub(crate) sides: u32,
    pub(crate) shading: Shading,
    /// The outline as its sides' middles have it.
    flat: Vec<Vec2>,
    /// Half the angle of a side.
    half: f32,
}

/// The most facets of an edge, and sides of what's turned.
pub const MOST_FACETS: u32 = 4;
pub const MOST_SIDES: u32 = 64;

impl Faceted {
    pub(crate) fn new(at: Vec3, half: Vec3, by: f32, facets: u32, shading: Shading) -> Self {
        let mut made = Self {
            at,
            half,
            // A box can be thinner than the least cut.
            by: by.max(1e-5).min(half.min_element()),
            facets: facets.clamp(1, MOST_FACETS),
            shading,
            planes: Vec::new(),
        };
        let own = |face: &Face| {
            let middle: Vec3 = face.points.iter().sum::<Vec3>() / face.points.len() as f32;
            let near = (middle - at).cmpge(Vec3::splat(-1e-6)).all()
                && face.out.cmpge(Vec3::splat(-1e-6)).all();
            near.then(|| (face.out, face.out.dot(face.points[0] - at)))
        };
        made.planes = made.faces().iter().filter_map(own).collect();
        made
    }

    /// The distance from `q`, a place from its middle: exact on its faces, and short past its edges.
    #[inline]
    pub(crate) fn away(&self, q: Vec3) -> f32 {
        let q = q.abs();
        (self.planes.iter()).fold(f32::NEG_INFINITY, |d, (out, far)| d.max(q.dot(*out) - far))
    }

    fn faces(&self) -> Vec<Face> {
        let inner = (self.half - self.by).max(Vec3::ZERO);
        let count = self.facets;
        let smooth = match self.shading {
            Shading::Usual => count > 1,
            shading => shading == Shading::Smooth,
        };
        let way = |of: [u32; 3]| {
            let part = |i: u32| libm::sinf(std::f32::consts::FRAC_PI_2 * i as f32 / count as f32);
            Vec3::from(of.map(part)).normalize_or(Vec3::X)
        };
        let mut faces = Vec::new();
        // Light faces each corner as the mean of what meets there, so it runs on a little over the flat
        // faces too, and a box looks soft with few facets.
        let lean = libm::sinf(std::f32::consts::FRAC_PI_8 / count as f32);
        let lit = |(middle, way): (Vec3, Vec3)| {
            let least = Vec3::splat(lean).copysign(middle + way);
            let most = (1.0 - lean * lean).sqrt();
            Vec3::select(way.abs().cmplt(Vec3::splat(lean)), least, way)
                .clamp(Vec3::splat(-most), Vec3::splat(most))
                .normalize_or(way)
        };
        let mut add = |signs: Vec3, corners: &[(Vec3, Vec3)]| {
            let points: Vec<Vec3> = (corners.iter())
                .map(|&(middle, way)| self.at + signs * (middle + way * self.by))
                .collect();
            let normals = corners.iter().map(|&corner| signs * lit(corner));
            let normals = if smooth {
                normals.collect()
            } else {
                Vec::new()
            };
            faces.extend(Face::new(points, self.at, normals));
        };
        for corner in 0..8 {
            let signs = [1, 2, 4].map(|bit| if corner & bit == 0 { 1.0 } else { -1.0 });
            // A corner's round, a triangle of triangles.
            for i in 0..count {
                for j in 0..count - i {
                    let k = count - i - j;
                    let of = |a: u32, b: u32, c: u32| (inner, way([a, b, c]));
                    add(
                        signs.into(),
                        &[of(i, j, k), of(i + 1, j, k - 1), of(i, j + 1, k - 1)],
                    );
                    if k > 1 {
                        let next = [
                            of(i + 1, j, k - 1),
                            of(i + 1, j + 1, k - 2),
                            of(i, j + 1, k - 1),
                        ];
                        add(signs.into(), &next);
                    }
                }
            }
        }
        for axis in 0..3 {
            let [u, v] = [(axis + 1) % 3, (axis + 2) % 3];
            let ends = [Vec3::ONE, Vec3::ONE - axes(axis) * 2.0];
            for corner in 0..4 {
                let signs =
                    Vec3::ONE - axes(u) * (2 * (corner & 1)) as f32 - axes(v) * (corner & 2) as f32;
                for facet in 0..count {
                    let of = |facet: u32, end: Vec3| {
                        let mut parts = [0; 3];
                        (parts[u], parts[v]) = (facet, count - facet);
                        (inner * end, way(parts))
                    };
                    let [a, b] = [facet, facet + 1];
                    let strip = [
                        of(a, ends[0]),
                        of(b, ends[0]),
                        of(b, ends[1]),
                        of(a, ends[1]),
                    ];
                    add(signs, &strip);
                }
            }
            for side in [Vec3::ONE, Vec3::ONE - axes(axis) * 2.0] {
                let signs = [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)];
                let corners = signs.map(|(x, y)| {
                    let to = axes(axis) + axes(u) * x + axes(v) * y;
                    (inner * to, axes(axis))
                });
                add(side, &corners);
            }
        }
        faces
    }
}

fn axes(axis: usize) -> Vec3 {
    [Vec3::X, Vec3::Y, Vec3::Z][axis]
}

impl Sided {
    /// `outline` has a point whose radius is over 0.
    pub(crate) fn new(
        at: Vec3,
        turn: Mat3,
        mut outline: Vec<Vec2>,
        sides: u32,
        shading: Shading,
    ) -> Self {
        if area(&outline) < 0.0 {
            outline.reverse();
        }
        let sides = sides.clamp(3, MOST_SIDES);
        let half = std::f32::consts::PI / sides as f32;
        let near = libm::cosf(half);
        Self {
            at,
            turn,
            flat: outline.iter().map(|p| Vec2::new(p.x * near, p.y)).collect(),
            outline,
            sides,
            shading,
            half,
        }
    }

    /// The distance from `p`: exact on its faces, and short past its corners.
    pub(crate) fn away(&self, p: Vec3) -> f32 {
        let q = self.turn.transpose() * (p - self.at);
        let whole = self.half * 2.0;
        let side = (libm::atan2f(q.y, q.x) / whole).floor();
        let (sin, cos) = libm::sincosf((side + 0.5) * whole);
        polygon(Vec2::new(q.x * cos + q.y * sin, q.z), &self.flat, true)
    }

    fn faces(&self) -> Vec<Face> {
        let whole = self.half * 2.0;
        let crease = self.shading.crease();
        let round = libm::cosf(whole) > crease;
        let normals = normals(&self.flat, crease);
        let count = self.outline.len();
        let place = |p: Vec3| self.at + self.turn * p;
        let mut faces = Vec::new();
        for side in 0..self.sides {
            let ways = [side as f32, side as f32 + 0.5, side as f32 + 1.0].map(|at| {
                let (sin, cos) = libm::sincosf(at * whole);
                Vec3::new(cos, sin, 0.0)
            });
            for (i, &a) in self.outline.iter().enumerate() {
                let b = self.outline[(i + 1) % count];
                if a.x.max(b.x) < 1e-6 {
                    continue;
                }
                let mut points = Vec::new();
                let mut lit = Vec::new();
                for (to, at, normal) in [
                    (0, a, normals[i][0]),
                    (2, a, normals[i][0]),
                    (2, b, normals[i][1]),
                    (0, b, normals[i][1]),
                ] {
                    if to == 2 && at.x < 1e-6 {
                        continue;
                    }
                    points.push(place(ways[to] * at.x + Vec3::Z * at.y));
                    // A tip has no way round, so it takes its side's.
                    let way = ways[if round && at.x > 1e-6 { to } else { 1 }];
                    lit.push(self.turn * (way * normal.x + Vec3::Z * normal.y));
                }
                let along = b - a;
                let flat = Vec2::new(along.y, -along.x * libm::cosf(self.half));
                let out = self.turn * (ways[1] * flat.x + Vec3::Z * flat.y);
                faces.push(Face {
                    points,
                    out: out.normalize_or(Vec3::Z),
                    normals: lit,
                });
            }
        }
        faces
    }
}

/// A flat convex outline of a solid.
#[derive(Clone, Debug)]
pub(crate) struct Face {
    pub(crate) points: Vec<Vec3>,
    pub(crate) out: Vec3,
    /// The way light takes each corner to face, or none where that's `out`.
    pub(crate) normals: Vec<Vec3>,
}

impl Face {
    /// One of a solid round `within`, or none if it's as good as a line.
    fn new(points: Vec<Vec3>, within: Vec3, normals: Vec<Vec3>) -> Option<Self> {
        let sides = points[1..].windows(2);
        let out: Vec3 = sides
            .map(|pair| (pair[0] - points[0]).cross(pair[1] - points[0]))
            .sum();
        let whole = out.length();
        let mut out = out / whole;
        if whole < 1e-10 {
            return None;
        }
        if out.dot(points[0] - within) < 0.0 {
            out = -out;
        }
        Some(Self {
            points,
            out,
            normals,
        })
    }

    /// The way light takes it to face at `at`, a point of it.
    pub(crate) fn normal(&self, at: Vec3) -> Vec3 {
        if self.normals.is_empty() {
            return self.out;
        }
        let count = self.points.len();
        let next = |i: usize| (i + 1) % count;
        // On a side, by how far along. So the face across it has the same there.
        let size = (self.points[1] - self.points[0]).length().max(1e-9);
        for i in 0..count {
            let (a, b) = (self.points[i], self.points[next(i)]);
            let along = b - a;
            let t = ((at - a).dot(along) / along.length_squared().max(1e-20)).clamp(0.0, 1.0);
            if (at - a - along * t).length() < size * 1e-3 {
                let mixed = self.normals[i] + (self.normals[next(i)] - self.normals[i]) * t;
                return mixed.normalize_or(self.out);
            }
        }
        // Inside, by each corner's share of the outline round the point (Wachspress).
        let area = |a: Vec3, b: Vec3, c: Vec3| (b - a).cross(c - a).length().max(1e-20);
        let sum = (0..count).fold(Vec3::ZERO, |sum, i| {
            let (before, here, after) = (
                self.points[(i + count - 1) % count],
                self.points[i],
                self.points[next(i)],
            );
            let share =
                area(before, here, after) / (area(at, before, here) * area(at, here, after));
            sum + self.normals[i] * share
        });
        sum.normalize_or(self.out)
    }
}

/// `solid`'s faces, if all of them are flat.
pub(crate) fn faces(solid: &Solid) -> Option<Vec<Face>> {
    match solid {
        Solid::Block { at, half, rounded } if *rounded <= 0.0 => {
            let mut faces = Vec::new();
            for axis in 0..3 {
                let [u, v] = [axes((axis + 1) % 3), axes((axis + 2) % 3)];
                for out in [axes(axis), -axes(axis)] {
                    let corners = [u + v, v - u, -u - v, u - v].map(|to| *at + *half * (out + to));
                    faces.push(Face {
                        points: corners.to_vec(),
                        out,
                        normals: Vec::new(),
                    });
                }
            }
            Some(faces)
        }
        Solid::Faceted(faceted) => Some(faceted.faces()),
        Solid::Sided(sided) => Some(sided.faces()),
        Solid::Slab {
            at,
            outline,
            half,
            bevel,
            rounded,
            axis,
            shading,
        } if *bevel <= 0.0 && *rounded <= 0.0 => {
            let [right, up] = axis.plane();
            let mut outline = outline.clone();
            if area(&outline) < 0.0 {
                outline.reverse();
            }
            let through = axis.unit() * *half;
            let place = |p: Vec2| *at + right * p.x + up * p.y;
            let mut faces = Vec::new();
            let ring = (0..outline.len() as u32).map(|i| (i, outline[i as usize]));
            for triangle in triangles(vec![ring.collect()]) {
                for through in [through, -through] {
                    faces.push(Face {
                        points: triangle
                            .map(|i| place(outline[i as usize]) + through)
                            .to_vec(),
                        out: through.normalize_or(Vec3::Z),
                        normals: Vec::new(),
                    });
                }
            }
            let normals = normals(&outline, shading.crease());
            for (i, &a) in outline.iter().enumerate() {
                let b = outline[(i + 1) % outline.len()];
                let along = b - a;
                if along.length() < 1e-7 {
                    continue;
                }
                let lit = |of: Vec2| right * of.x + up * of.y;
                let [one, other] = normals[i].map(lit);
                let [a, b] = [a, b].map(place);
                faces.push(Face {
                    points: vec![a - through, b - through, b + through, a + through],
                    out: lit(Vec2::new(along.y, -along.x)).normalize_or(Vec3::Z),
                    normals: vec![one, other, other, one],
                });
            }
            Some(faces)
        }
        _ => None,
    }
}

/// The way light takes each side of a counterclockwise outline to face, at its start and its end. Two
/// sides whose turn's cosine is over `crease` share one, nearer the longer's.
fn normals(outline: &[Vec2], crease: f32) -> Vec<[Vec2; 2]> {
    let count = outline.len();
    let side = |i: usize| {
        let along = outline[(i + 1) % count] - outline[i];
        (
            Vec2::new(along.y, -along.x).normalize_or_zero(),
            along.length(),
        )
    };
    let mixed = |i: usize, other: usize| {
        let ((own, long), (other, far)) = (side(i), side(other));
        match own.dot(other) > crease {
            true => (own * long + other * far).normalize_or(own),
            false => own,
        }
    };
    (0..count)
        .map(|i| [mixed(i, (i + count - 1) % count), mixed(i, (i + 1) % count)])
        .collect()
}

/// Twice the area an outline goes round, over 0 if it does so counterclockwise.
fn area(outline: &[Vec2]) -> f32 {
    let next = outline.iter().cycle().skip(1);
    outline.iter().zip(next).map(|(a, b)| a.perp_dot(*b)).sum()
}

/// Two axes across `out`, so that seen against it they go right and up.
pub(crate) fn across(out: Vec3) -> [Vec3; 2] {
    let other = if out.x.abs() < 0.7 { Vec3::X } else { Vec3::Y };
    let right = other.cross(out).normalize_or(Vec3::X);
    [right, out.cross(right)]
}

/// The angle of a way whose cosine and sine are as `x` and `y`, from over 0 to a whole turn.
pub(crate) fn turn(x: f32, y: f32) -> f32 {
    let angle = libm::atan2f(y, x);
    if angle > 1e-4 {
        angle
    } else {
        angle + std::f32::consts::TAU
    }
}

/// A corner's number and place.
type Corner = (u32, Vec2);

/// Flat outlines as triangles of their corners' numbers. Those that go clockwise are holes in the
/// others.
pub(crate) fn triangles(loops: Vec<Vec<Corner>>) -> Vec<[u32; 3]> {
    let of = |ring: &[Corner]| area(&ring.iter().map(|(_, at)| *at).collect::<Vec<_>>());
    let (mut rings, mut holes): (Vec<_>, Vec<_>) =
        loops.into_iter().partition(|ring| of(ring) > 0.0);
    let right = |ring: &[Corner]| ring.iter().fold(f32::MIN, |most, (_, at)| most.max(at.x));
    // From the right, so that a hole's bridge never crosses one still to come.
    holes.sort_by(|a, b| right(b).total_cmp(&right(a)));
    for at in 0..holes.len() {
        let hole = holes[at].clone();
        let Some(ring) = (rings.iter_mut()).find(|ring| within(ring, hole[0].1)) else {
            continue;
        };
        let mut bridges: Vec<(f32, usize, usize)> = Vec::new();
        for (i, (_, a)) in ring.iter().enumerate() {
            for (j, (_, b)) in hole.iter().enumerate() {
                bridges.push(((*a - *b).length_squared(), i, j));
            }
        }
        bridges.sort_by(|a, b| a.0.total_cmp(&b.0));
        let clear = |&&(_, i, j): &&(f32, usize, usize)| {
            let (a, b) = (ring[i], hole[j]);
            [&ring[..]]
                .into_iter()
                .chain(holes[at..].iter().map(|hole| &hole[..]))
                .all(|ring| {
                    let next = ring.iter().cycle().skip(1);
                    ring.iter().zip(next).all(|(c, d)| {
                        let own = [a.0, b.0].iter().any(|id| [c.0, d.0].contains(id));
                        own || !meet([a.1, b.1], [c.1, d.1])
                    })
                })
        };
        let Some(&(_, i, j)) = bridges.iter().find(clear) else {
            continue;
        };
        let round = (0..=hole.len()).map(|k| hole[(j + k) % hole.len()]);
        let bridged: Vec<Corner> = round.chain([ring[i]]).collect();
        ring.splice(i + 1..i + 1, bridged);
    }
    let mut made = Vec::new();
    for ring in &rings {
        clip(ring, &mut made);
    }
    made
}

/// Whether an outline holds `at`.
fn within(ring: &[Corner], at: Vec2) -> bool {
    let next = ring.iter().cycle().skip(1);
    let crossed = ring.iter().zip(next).filter(|((_, a), (_, b))| {
        (a.y > at.y) != (b.y > at.y) && at.x < (b.x - a.x) * (at.y - a.y) / (b.y - a.y) + a.x
    });
    crossed.count() % 2 == 1
}

/// Whether two lines cross between their ends.
fn meet([a, b]: [Vec2; 2], [c, d]: [Vec2; 2]) -> bool {
    let side = |a: Vec2, b: Vec2, p: Vec2| (b - a).perp_dot(p - a);
    side(a, b, c) * side(a, b, d) <= 0.0 && side(c, d, a) * side(c, d, b) <= 0.0
}

/// Cuts an outline into triangles, the plumpest corner first.
fn clip(ring: &[Corner], made: &mut Vec<[u32; 3]>) {
    let mut left = ring.to_vec();
    // How plump the triangle at a corner is, or `None` if it isn't one to cut.
    let plump = |left: &[Corner], i: usize| -> Option<f32> {
        let count = left.len();
        let [(ia, a), (ib, b), (ic, c)] = [i + count - 1, i, i + 1].map(|at| left[at % count]);
        let whole = (b - a).perp_dot(c - a);
        let long = (b - a)
            .length_squared()
            .max((c - b).length_squared())
            .max((a - c).length_squared());
        if whole <= long * 1e-5 {
            return None;
        }
        let least = -whole * 1e-4;
        let blocks = |&(id, p): &Corner| {
            ![ia, ib, ic].contains(&id)
                && (b - a).perp_dot(p - a) >= least
                && (c - b).perp_dot(p - b) >= least
                && (a - c).perp_dot(p - c) >= least
        };
        (!left.iter().any(blocks)).then_some(whole / long)
    };
    let mut ears: Vec<Option<f32>> = (0..left.len()).map(|i| plump(&left, i)).collect();
    while left.len() > 3 {
        let best = (ears.iter().enumerate())
            .filter_map(|(i, ear)| ear.map(|ear| (i, ear)))
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)));
        let count = left.len();
        // With none to cut, corners on one line are all that's left.
        let (i, cut) = best.map_or((flattest(&left), false), |(i, _)| (i, true));
        if cut {
            made.push([i + count - 1, i, i + 1].map(|at| left[at % count].0));
        }
        left.remove(i);
        ears.remove(i);
        let count = left.len();
        for i in [i + count - 1, i] {
            ears[i % count] = plump(&left, i % count);
        }
        if !cut {
            ears = (0..count).map(|i| plump(&left, i)).collect();
        }
    }
    if left.len() == 3 && plump(&left, 1).is_some() {
        made.push([0, 1, 2].map(|at: usize| left[at].0));
    }
}

/// The corner whose triangle is the thinnest.
fn flattest(ring: &[Corner]) -> usize {
    let count = ring.len();
    let thin = |i: usize| {
        let [a, b, c] = [i + count - 1, i, i + 1].map(|at| ring[at % count].1);
        (b - a).perp_dot(c - a).abs()
    };
    (0..count)
        .min_by(|&a, &b| thin(a).total_cmp(&thin(b)))
        .unwrap_or(0)
}
