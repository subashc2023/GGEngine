//! A shape's surface as triangles.
//!
//! Dual contouring (Ju and others, 2002): each cell the surface crosses has one vertex, placed where
//! the surface's planes there meet. So a box keeps its edges at any step, where marching cubes
//! would cut them off.
//!
//! What's flat all over, in a game or by its maker's word, takes no grid ([`flat`](crate::flat)).
//!
//! Space is a tree of blocks of 8 cells a side. A block that the shape's bounds say the surface
//! misses is skipped whole, and each one left asks only the solids near it.

use gg_core::math::{IVec3, Mat3, Vec3};

use crate::Places;
use crate::field::{Points, Spare, TAPS};
use crate::finish::{Finish, Spot, Surface};
use crate::rig::Bone;
use crate::shape::Shape;

/// Triangles of one surface.
#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub surface: Surface,
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    /// Linear RGB.
    pub colors: Vec<Vec3>,
    /// The bones that move each vertex and their shares, for a model with bones.
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    /// Three a triangle, counterclockwise seen from outside.
    pub indices: Vec<u32>,
    /// Whether it's a shape's flat faces as they are, with no triangle to shed.
    pub exact: bool,
    /// The line that made most of it, with [`GIVEN`](crate::GIVEN)'s bit.
    pub line: u32,
    /// The line that made what each vertex is of.
    pub(crate) lines: Vec<u32>,
}

impl Mesh {
    pub(crate) fn push(&mut self, at: Vec3, normal: Vec3, finish: &Finish, rigged: bool) -> u32 {
        let index = self.positions.len() as u32;
        self.positions.push(at);
        self.normals.push(normal);
        self.colors.push(finish.color.clamp(Vec3::ZERO, Vec3::ONE));
        self.lines.push(finish.line);
        if rigged {
            self.joints.push(finish.pull.0.map(|(bone, _)| bone));
            self.weights.push(finish.pull.0.map(|(_, weight)| weight));
        }
        index
    }
}

impl Mesh {
    /// Says which line made most of it.
    pub(crate) fn name(&mut self) {
        let mut counts: std::collections::BTreeMap<u32, usize> = std::collections::BTreeMap::new();
        for &at in &self.indices {
            *counts.entry(self.lines[at as usize]).or_default() += 1;
        }
        let most = counts
            .into_iter()
            .max_by_key(|&(line, count)| (count, line));
        self.line = most.map_or(0, |(line, _)| line);
    }

    /// Places over the triangle of `corners`, about `apart` metres from each other, past its corners.
    pub(crate) fn spots(&self, corners: &[u32; 3], apart: f32) -> impl Iterator<Item = Vec3> {
        let [a, b, c] = corners.map(|at| self.positions[at as usize]);
        let long = (b - a).length().max((c - a).length()).max((c - b).length());
        let count = (long / apart).ceil().min(200.0) as u32;
        (0..=count).flat_map(move |i| {
            (0..=count - i).filter_map(move |j| {
                let corner = [i, j, count - i - j].contains(&count);
                let at = a + ((b - a) * i as f32 + (c - a) * j as f32) / count.max(1) as f32;
                (!corner).then_some(at)
            })
        })
    }

    /// Its vertices and, over triangles wider than `apart`, places between them, with their lines.
    pub(crate) fn places(&self, apart: f32) -> impl Iterator<Item = (Vec3, u32)> {
        let corners = self
            .positions
            .iter()
            .copied()
            .zip(self.lines.iter().copied());
        let wide = if self.exact { &self.indices[..] } else { &[] };
        let between = wide.as_chunks::<3>().0.iter().flat_map(move |corners| {
            let line = self.lines[corners[0] as usize];
            self.spots(corners, apart).map(move |at| (at, line))
        });
        corners.chain(between)
    }

    /// Leaves out the triangles whose vertices are all `hidden`.
    pub(crate) fn leave_out(&mut self, hidden: &[bool]) {
        if !hidden.contains(&true) {
            return;
        }
        let shown = |corners: &&[u32; 3]| !corners.iter().all(|&at| hidden[at as usize]);
        let kept = self.indices.as_chunks::<3>().0.iter().filter(shown);
        self.indices = kept.flatten().copied().collect();
        self.trim();
    }

    /// Adds the vertex `t` of the way between two.
    pub(crate) fn between(&mut self, ends: [u32; 2], t: f32) -> u32 {
        let [a, b] = ends.map(|end| end as usize);
        let mix = |a: Vec3, b: Vec3| a + (b - a) * t;
        let near = if t < 0.5 { a } else { b };
        self.positions
            .push(mix(self.positions[a], self.positions[b]));
        let normal = mix(self.normals[a], self.normals[b]);
        self.normals.push(normal.normalize_or(self.normals[near]));
        self.colors.push(mix(self.colors[a], self.colors[b]));
        self.lines.push(self.lines[near]);
        if !self.joints.is_empty() {
            self.joints.push(self.joints[near]);
            self.weights.push(self.weights[near]);
        }
        self.positions.len() as u32 - 1
    }

    /// Leaves out each place that `from` moves `deep` or more inside `shape`, given the way out of the
    /// surface there. It asks what of the shape is near each block of `long` metres.
    pub(crate) fn uncover(
        &mut self,
        shape: &Shape,
        from: impl Fn(Vec3) -> Vec3,
        deep: f32,
        long: f32,
    ) {
        // Ground that goes on is meshed up to a block past its box.
        let (low, high) = shape.bounds();
        let (low, high) = (low - long, high + long);
        let mut near: Places<IVec3, (Shape, bool)> = Places::default();
        let covered: Vec<bool> = (self.positions.iter().zip(&self.normals))
            .map(|(&at, &out)| {
                let at = at + from(out);
                if !(at.cmpge(low).all() && at.cmple(high).all()) {
                    return false;
                }
                let block = (at / long).floor().as_ivec3();
                let (shape, may) = near.entry(block).or_insert_with(|| {
                    let (near, least, _) = shape.near((block.as_vec3() + 0.5) * long, long * 0.87);
                    (near, least < -deep)
                });
                *may && shape.at(at) < -deep
            })
            .collect();
        self.leave_out(&covered);
    }

    /// Leaves out vertices no triangle has.
    pub(crate) fn trim(&mut self) {
        let mut kept = vec![u32::MAX; self.positions.len()];
        let mut order = Vec::new();
        for index in &mut self.indices {
            let at = *index as usize;
            if kept[at] == u32::MAX {
                kept[at] = order.len() as u32;
                order.push(at);
            }
            *index = kept[at];
        }
        fn pick<T: Copy>(held: &mut Vec<T>, order: &[usize]) {
            if !held.is_empty() {
                *held = order.iter().map(|&at| held[at]).collect();
            }
        }
        pick(&mut self.positions, &order);
        pick(&mut self.normals, &order);
        pick(&mut self.colors, &order);
        pick(&mut self.lines, &order);
        pick(&mut self.joints, &order);
        pick(&mut self.weights, &order);
    }
}

/// Cells along a block's side.
const SIDE: usize = 8;

/// Samples along it, and in a whole block.
const ENDS: usize = SIDE + 1;
const SAMPLES: usize = ENDS * ENDS * ENDS;

/// The most blocks a surface may cross: about 3 million vertices.
const MOST_BLOCKS: usize = 60_000;

/// The cosine between a cell's planes under which it holds an edge.
const CREASE: f32 = 0.88;

/// No vertex.
const NONE: u16 = u16::MAX;

/// Where the grid's corners lie, in steps from whole ones.
///
/// Sides are mostly at round numbers, and so are steps. A side right on the grid leaves its corner's
/// cell without the planes that meet there, so the grid stands aside from round numbers.
const ASIDE: Vec3 = Vec3::new(0.382, 0.414, 0.293);

/// A block the surface may cross, in blocks from the origin, with the shape as it's needed there.
struct Block {
    at: IVec3,
    shape: Shape,
}

/// A block's part of the surface.
struct Piece {
    at: IVec3,
    shape: Shape,
    /// Each cell's vertex.
    cells: Vec<u16>,
    vertices: Vec<Vertex>,
    /// The planes of each vertex on an edge, a run of them each.
    planes: Vec<Vec3>,
    /// Each grid edge the surface crosses: its cell, its axis, and whether it goes from in to out.
    faces: Vec<(u16, u8, bool)>,
}

#[derive(Clone, Copy)]
struct Vertex {
    at: Vec3,
    normal: Vec3,
    /// Its planes, if it's on an edge.
    edge: Option<(u32, u32)>,
}

/// `shape`'s surface at a spacing of `step`, a mesh for each of its surfaces, or none if it has no
/// surface or is thinner than a step.
///
/// Its cells lie the same way from the origin whatever the shape, so pieces made apart meet.
pub(crate) fn mesh(shape: &Shape, step: f32, bones: &[Bone]) -> Result<Vec<Mesh>, String> {
    let mut blocks = Vec::new();
    find(shape, step, &mut blocks)?;
    let mut work = Work::default();
    // A crossed edge's ends are within a step of the surface.
    work.spare.band = step * 1.8;
    let pieces: Vec<Piece> = (blocks.into_iter())
        .filter_map(|block| work.piece(block, step))
        .collect();
    Ok(join(&pieces, step, !bones.is_empty()))
}

/// Finds the blocks that `shape`'s surface may cross.
fn find(shape: &Shape, step: f32, blocks: &mut Vec<Block>) -> Result<(), String> {
    let (low, high) = shape.bounds();
    let long = step * SIDE as f32;
    let aside = ASIDE * step;
    let first = ((low - aside - step) / long).floor().as_ivec3();
    let last = ((high - aside + step) / long).floor().as_ivec3();
    let across = (last - first).max_element() + 1;
    let whole = (across.max(1) as u32).next_power_of_two() as i32;
    let asks = shape.asks();
    let mut stack = vec![(first, whole, shape.clone())];
    while let Some((at, size, shape)) = stack.pop() {
        if at.cmpgt(last).any() {
            continue;
        }
        let half = long * size as f32 / 2.0;
        let middle = at.as_vec3() * long + aside + half;
        // Past its corners by a step, as slopes and refined points may be, and as far as paint asks.
        let reach = half * 1.732_051 + step + asks;
        let (near, least, most) = shape.near(middle, reach);
        if least > 0.0 || most < 0.0 {
            continue;
        }
        if size == 1 {
            if blocks.len() == MOST_BLOCKS {
                return Err(format!(
                    "its step of {step:.4} m is too fine for its size: the mesh would pass 3 \
                     million vertices"
                ));
            }
            blocks.push(Block { at, shape: near });
            continue;
        }
        let half = size / 2;
        for corner in (0..8).rev() {
            let to = IVec3::new(corner & 1, corner >> 1 & 1, corner >> 2 & 1);
            stack.push((at + to * half, half, near.clone()));
        }
    }
    Ok(())
}

fn sample(x: usize, y: usize, z: usize) -> usize {
    x + ENDS * (y + ENDS * z)
}

fn cell(x: usize, y: usize, z: usize) -> usize {
    x + SIDE * (y + SIDE * z)
}

/// The ends of a cell's edge from its corner: the two axes across it.
fn across(axis: usize) -> [IVec3; 2] {
    let axes = [IVec3::X, IVec3::Y, IVec3::Z];
    [axes[(axis + 1) % 3], axes[(axis + 2) % 3]]
}

/// A grid's edge that the surface crosses, between two places along it and the distances there.
struct Crossing {
    from: Vec3,
    along: Vec3,
    near: (f32, f32),
    far: (f32, f32),
}

impl Crossing {
    /// Where the line between its ends is 0.
    fn at(&self) -> f32 {
        let (a, b) = (self.near, self.far);
        a.0 + (b.0 - a.0) * (a.1 / (a.1 - b.1)).clamp(0.0, 1.0)
    }

    /// Takes the distance `d` where [`at`](Self::at) says for the end on its side.
    fn narrow(&mut self, d: f32) {
        let at = (self.at(), d);
        if (d < 0.0) == (self.near.1 < 0.0) {
            self.near = at;
            self.far.1 /= 2.0;
        } else {
            self.far = at;
            self.near.1 /= 2.0;
        }
    }
}

/// Room for a block's numbers, kept from block to block.
#[derive(Default)]
struct Work {
    spare: Spare,
    points: Points,
    field: Vec<f32>,
    /// The grid's edges the surface crosses: where, and which way is out.
    crossings: Vec<(Vec3, Vec3)>,
    /// By axis and sample, the crossing on the grid's edge from there.
    on: Vec<u16>,
    taps: Vec<f32>,
}

impl Work {
    fn piece(&mut self, block: Block, step: f32) -> Option<Piece> {
        let Block { at, shape } = block;
        let from = (at.as_vec3() * SIDE as f32 + ASIDE) * step;
        let place =
            |x: usize, y: usize, z: usize| from + Vec3::new(x as f32, y as f32, z as f32) * step;
        self.points.clear();
        for z in 0..ENDS {
            for y in 0..ENDS {
                for x in 0..ENDS {
                    self.points.push(place(x, y, z));
                }
            }
        }
        self.field.resize(SAMPLES, 0.0);
        shape.fill(&self.points, &mut self.field, &mut self.spare);
        let inside = |d: f32| d < 0.0;
        let first = inside(self.field[0]);
        if self.field.iter().all(|&d| inside(d) == first) {
            return None;
        }

        // Where the surface crosses the grid's edges.
        self.on.clear();
        self.on.resize(SAMPLES * 3, NONE);
        let mut ends = Vec::new();
        let mut faces = Vec::new();
        let strides = [1, ENDS, ENDS * ENDS];
        for z in 0..ENDS {
            for y in 0..ENDS {
                for x in 0..ENDS {
                    let index = sample(x, y, z);
                    let here = self.field[index];
                    for axis in 0..3 {
                        if [x, y, z][axis] == SIDE {
                            continue;
                        }
                        let there = self.field[index + strides[axis]];
                        if inside(here) == inside(there) {
                            continue;
                        }
                        let along = [Vec3::X, Vec3::Y, Vec3::Z][axis];
                        self.on[axis * SAMPLES + index] = ends.len() as u16;
                        ends.push(Crossing {
                            from: place(x, y, z),
                            along: along * step,
                            near: (0.0, here),
                            far: (1.0, there),
                        });
                        if x < SIDE && y < SIDE && z < SIDE {
                            faces.push((cell(x, y, z) as u16, axis as u8, inside(here)));
                        }
                    }
                }
            }
        }
        let crossed = self.crossed(&shape, &mut ends, step);
        let slopes = self.slopes(&shape, &crossed, step * 0.04);
        self.crossings.clear();
        self.crossings.extend(crossed.into_iter().zip(slopes));

        // Each cell's vertex, where the planes on its edges meet.
        let mut cells = vec![NONE; SIDE * SIDE * SIDE];
        let mut vertices: Vec<Vertex> = Vec::new();
        let mut planes = Vec::new();
        for z in 0..SIDE {
            for y in 0..SIDE {
                for x in 0..SIDE {
                    let corner = IVec3::new(x as i32, y as i32, z as i32);
                    let mut found = [(Vec3::ZERO, Vec3::ZERO); 12];
                    let mut count = 0;
                    for axis in 0..3 {
                        let [u, v] = across(axis);
                        for to in [IVec3::ZERO, u, v, u + v] {
                            let end = (corner + to).as_uvec3();
                            let index = sample(end.x as usize, end.y as usize, end.z as usize);
                            let on = self.on[axis * SAMPLES + index];
                            if on != NONE {
                                found[count] = self.crossings[usize::from(on)];
                                count += 1;
                            }
                        }
                    }
                    if count == 0 {
                        continue;
                    }
                    cells[cell(x, y, z)] = vertices.len() as u16;
                    let from = place(x, y, z);
                    vertices.push(vertex(&found[..count], from, step, &mut planes));
                }
            }
        }

        // A smooth vertex goes onto the surface. Its normal stays the mean of its cell's crossings,
        // since one measured at the vertex would reach round an edge just past the cell.
        let smooth: Vec<usize> = (0..vertices.len())
            .filter(|&at| vertices[at].edge.is_none())
            .collect();
        self.points.clear();
        smooth
            .iter()
            .for_each(|&at| self.points.push(vertices[at].at));
        self.taps.resize(smooth.len(), 0.0);
        shape.fill(&self.points, &mut self.taps, &mut self.spare);
        for (&at, &d) in smooth.iter().zip(&self.taps) {
            let vertex = &mut vertices[at];
            vertex.at -= vertex.normal * d.clamp(-step * 0.5, step * 0.5);
        }
        Some(Piece {
            at,
            shape,
            cells,
            vertices,
            planes,
            faces,
        })
    }

    /// Where `shape`'s surface crosses each of `ends`, to a thousandth of a `step`.
    ///
    /// It narrows each by the line between its ends' distances, halving the one that stays (the
    /// Illinois rule). A box's distances inside don't change along a side near it, where a line
    /// alone would crawl.
    fn crossed(&mut self, shape: &Shape, ends: &mut [Crossing], step: f32) -> Vec<Vec3> {
        const ROUNDS: u32 = 10;
        let mut crossed: Vec<Vec3> = ends
            .iter()
            .map(|end| end.from + end.along * end.at())
            .collect();
        // Most are there after a round or two, so only the rest are asked again.
        let mut left: Vec<usize> = (0..ends.len()).collect();
        for _ in 0..ROUNDS {
            self.points.clear();
            left.iter().for_each(|&at| self.points.push(crossed[at]));
            self.taps.resize(left.len(), 0.0);
            shape.fill(&self.points, &mut self.taps, &mut self.spare);
            let mut taps = self.taps.iter();
            left.retain(|&at| {
                let d = *taps.next().expect("one each");
                if d.abs() <= step * 1e-3 {
                    return false;
                }
                ends[at].narrow(d);
                crossed[at] = ends[at].from + ends[at].along * ends[at].at();
                true
            });
            if left.is_empty() {
                break;
            }
        }
        crossed
    }

    /// The way out of `shape` at each of `places`, by distances `away` apart.
    fn slopes(&mut self, shape: &Shape, places: &[Vec3], away: f32) -> Vec<Vec3> {
        let mut slopes = vec![Vec3::ZERO; places.len()];
        let mut points = std::mem::take(&mut self.points);
        self.taps.resize(places.len(), 0.0);
        for tap in TAPS {
            points.clear();
            places.iter().for_each(|&at| points.push(at + tap * away));
            shape.fill(&points, &mut self.taps, &mut self.spare);
            for (slope, &d) in slopes.iter_mut().zip(&self.taps) {
                *slope += tap * d;
            }
        }
        self.points = points;
        slopes
            .into_iter()
            .map(|slope| slope.normalize_or(Vec3::Z))
            .collect()
    }
}

/// The vertex of the cell at `from` whose edges the surface crosses at `found`, each a place and the
/// way out there. One on an edge adds its planes to `planes`.
fn vertex(found: &[(Vec3, Vec3)], from: Vec3, step: f32, planes: &mut Vec<Vec3>) -> Vertex {
    let share = 1.0 / found.len() as f32;
    let middle = found.iter().fold(Vec3::ZERO, |sum, (at, _)| sum + *at) * share;
    let mean = (found.iter()).fold(Vec3::ZERO, |sum, (_, out)| sum + *out);
    let creased = (found.iter()).any(|(_, a)| (found.iter()).any(|(_, b)| a.dot(*b) < CREASE));
    if !creased {
        return Vertex {
            at: middle,
            normal: mean.normalize_or(Vec3::Z),
            edge: None,
        };
    }
    // The least squares of the distances to the planes, held a little to the middle, so that planes
    // that hardly differ don't send it far.
    const HELD: f32 = 0.005;
    let mut squares = Mat3::from_diagonal(Vec3::splat(HELD * found.len() as f32));
    let mut sum = Vec3::ZERO;
    for (at, out) in found {
        let along = |by: f32| *out * by;
        squares += Mat3::from_cols(along(out.x), along(out.y), along(out.z));
        sum += *out * out.dot(*at - middle);
    }
    let at = middle + squares.inverse() * sum;
    let at = at.clamp(from, from + step);
    let first = planes.len() as u32;
    planes.extend(found.iter().map(|(_, out)| *out));
    Vertex {
        at: if at.is_finite() { at } else { middle },
        normal: mean.normalize_or(Vec3::Z),
        edge: Some((first, planes.len() as u32)),
    }
}

/// The meshes of `pieces`, a mesh for each surface in the order they're met.
fn join(pieces: &[Piece], step: f32, rigged: bool) -> Vec<Mesh> {
    let places: Places<IVec3, usize> = (pieces.iter().enumerate())
        .map(|(index, piece)| (piece.at, index))
        .collect();
    let mut made = Made {
        meshes: Vec::new(),
        smooth: pieces
            .iter()
            .map(|piece| vec![None; piece.vertices.len()])
            .collect(),
        edges: Places::default(),
        step,
        rigged,
    };
    let side = SIDE as i32;
    for piece in pieces {
        for &(cell, axis, leaves) in &piece.faces {
            let cell = i32::from(cell);
            let corner = IVec3::new(cell % side, cell / side % side, cell / (side * side));
            let [u, v] = across(usize::from(axis));
            // The four cells round the edge, counterclockwise seen from its far end.
            let around = [-u - v, -v, IVec3::ZERO, -u].map(|to| {
                let at = corner + to;
                let block = piece.at + at.div_euclid(IVec3::splat(side));
                let at = at.rem_euclid(IVec3::splat(side));
                let &index = places.get(&block)?;
                let at = self::cell(at.x as usize, at.y as usize, at.z as usize);
                let vertex = pieces[index].cells[at];
                (vertex != NONE).then_some((index, usize::from(vertex)))
            });
            let [Some(a), Some(b), Some(c), Some(d)] = around else {
                continue;
            };
            let corners = if leaves { [a, b, c, d] } else { [d, c, b, a] };
            let at = corners.map(|(piece, vertex)| pieces[piece].vertices[vertex].at);
            let front = |i: usize, j: usize, k: usize| {
                (at[j] - at[i]).cross(at[k] - at[i]).normalize_or_zero()
            };
            // Cut the way that bends less, so that a crease runs along triangles' sides.
            let one = front(0, 1, 2).dot(front(0, 2, 3));
            let other = front(1, 2, 3).dot(front(1, 3, 0));
            let cut = if one >= other {
                [[0, 1, 2], [0, 2, 3]]
            } else {
                [[1, 2, 3], [1, 3, 0]]
            };
            for triangle in cut {
                made.triangle(pieces, triangle.map(|corner| corners[corner]));
            }
        }
    }
    made.meshes
}

/// Meshes as they're joined.
struct Made {
    meshes: Vec<Mesh>,
    /// Each smooth vertex's finish and place in a mesh, by piece.
    smooth: Vec<Vec<Option<Held>>>,
    /// Each vertex on an edge as its sides show it.
    edges: Places<(usize, usize), Vec<(Vec3, Held)>>,
    step: f32,
    rigged: bool,
}

/// A vertex's finish, and its index in each mesh that has it.
#[derive(Clone, Copy)]
struct Held {
    finish: Finish,
    normal: Vec3,
    at: Vec3,
    index: Option<(usize, u32)>,
}

impl Made {
    fn triangle(&mut self, pieces: &[Piece], corners: [(usize, usize); 3]) {
        let at = corners.map(|(piece, vertex)| pieces[piece].vertices[vertex].at);
        let front = (at[1] - at[0]).cross(at[2] - at[0]);
        if front.length_squared() <= 0.0 {
            return;
        }
        let front = front.normalize_or_zero();
        let middle = (at[0] + at[1] + at[2]) / 3.0;
        let held = corners.map(|corner| self.corner(pieces, corner, front, middle));
        // Most of its corners' surface, else the first's.
        let surfaces = held.map(|held| held.finish.surface);
        let surface = if surfaces[1] == surfaces[2] {
            surfaces[1]
        } else {
            surfaces[0]
        };
        let mesh = match self.meshes.iter().position(|mesh| mesh.surface == surface) {
            Some(mesh) => mesh,
            None => {
                self.meshes.push(Mesh {
                    surface,
                    ..Mesh::default()
                });
                self.meshes.len() - 1
            }
        };
        for (corner, held) in corners.into_iter().zip(held) {
            let index = match held.index {
                Some((of, index)) if of == mesh => index,
                _ => {
                    let made = &mut self.meshes[mesh];
                    let index = made.push(held.at, held.normal, &held.finish, self.rigged);
                    self.keep(corner, held.normal, (mesh, index));
                    index
                }
            };
            self.meshes[mesh].indices.push(index);
        }
    }

    /// The vertex at `corner` of a triangle whose front is `front` and middle `middle`.
    fn corner(
        &mut self,
        pieces: &[Piece],
        corner: (usize, usize),
        front: Vec3,
        middle: Vec3,
    ) -> Held {
        let piece = &pieces[corner.0];
        let vertex = &piece.vertices[corner.1];
        let Some((first, last)) = vertex.edge else {
            if let Some(held) = self.smooth[corner.0][corner.1] {
                return held;
            }
            let (at, normal) = (vertex.at, vertex.normal);
            let held = Held {
                finish: piece.shape.finish(at, &Spot::new(at, normal)),
                normal,
                at,
                index: None,
            };
            self.smooth[corner.0][corner.1] = Some(held);
            return held;
        };
        // The planes that face as the triangle does.
        let planes = &piece.planes[first as usize..last as usize];
        let normal = (planes.iter()).fold(Vec3::ZERO, |sum, plane| {
            let near = plane.dot(front).max(0.0);
            sum + *plane * (near * near * near * near * near * near)
        });
        let normal = normal.normalize_or(front);
        let sides = self.edges.entry(corner).or_default();
        if let Some((_, held)) = (sides.iter()).find(|(side, _)| side.dot(normal) > 0.985) {
            return *held;
        }
        // Told a little way into the triangle, since on the edge itself both sides are as near.
        let inward = (middle - vertex.at).normalize_or_zero() * (self.step * 0.35);
        let at = vertex.at + inward;
        let held = Held {
            finish: piece.shape.finish(at, &Spot::new(at, normal)),
            normal,
            at: vertex.at,
            index: None,
        };
        sides.push((normal, held));
        held
    }

    fn keep(&mut self, corner: (usize, usize), normal: Vec3, index: (usize, u32)) {
        if let Some(sides) = self.edges.get_mut(&corner) {
            if let Some((_, held)) = sides.iter_mut().find(|(side, _)| *side == normal) {
                held.index = Some(index);
            }
            return;
        }
        if let Some(held) = &mut self.smooth[corner.0][corner.1] {
            held.index = Some(index);
        }
    }
}
