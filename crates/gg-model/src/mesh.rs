//! A shape's surface as triangles.
//!
//! Dual contouring (Ju and others, 2002): each cell the surface crosses has one vertex, placed where
//! the surface's planes there meet. So a box keeps its edges at any step, where marching cubes
//! would cut them off.
//!
//! A wall thinner than a cell stands between two of the grid's points without either in it. It's looked
//! for where a grid's edge runs through it, and each of its sides has vertices of its own, as Manifold
//! Dual Contouring (Schaefer and others, 2007) gives them. So a wall is whole at any step. What's thin
//! two ways, such as a rope, may still pass between all of the grid's edges: [`Lost`] counts it.
//!
//! What's flat all over, in a game or by its maker's word, takes no grid ([`flat`](crate::flat)).
//!
//! Space is a tree of blocks of 8 cells a side. A block that the shape's bounds say the surface
//! misses is skipped whole, and each one left asks only the solids near it.

use std::collections::{BTreeMap, BTreeSet};

use gg_core::math::{IVec3, Mat3, Vec3};

use crate::Places;
use crate::field::{Band, Points, Spare, TAPS};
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

/// The bit of a crossing's number for an edge that a wall's two sides cross, whose other side's is the
/// next, and of a cell's vertex for the number of a [`Split`] cell.
const TWICE: u16 = 1 << 15;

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
    /// The cells that a thin wall passes through.
    split: Vec<Split>,
    vertices: Vec<Vertex>,
    /// The planes of each vertex on an edge, a run of them each.
    planes: Vec<Vec3>,
    /// Each place that the surface crosses a grid edge: its cell, its axis, whether it goes from in to
    /// out, and whether it's a wall's other side.
    faces: Vec<(u16, u8, bool, bool)>,
}

/// The vertex of a cell for each place that the surface crosses its edges, by the edge's number, and
/// 12 more for a wall's other side.
type Split = [u16; 24];

impl Piece {
    /// The vertex of cell `at` that the surface has at its `edge`.
    fn vertex(&self, at: usize, edge: usize) -> Option<usize> {
        let vertex = match self.cells[at] {
            NONE => NONE,
            split if split & TWICE != 0 => self.split[usize::from(split & !TWICE)][edge],
            vertex => vertex,
        };
        (vertex != NONE).then_some(usize::from(vertex))
    }
}

/// What a mesh doesn't show of its shape.
#[derive(Debug, Default)]
pub(crate) struct Lost {
    /// By line, about how many squares of a step a side of it are missing.
    pub(crate) lines: BTreeMap<u32, u32>,
    /// By line, how many of its places hang by one of the grid's edges, which gives them no width. A
    /// wall's end may, and a rope that does is in pieces.
    pub(crate) hung: BTreeMap<u32, u32>,
    /// By line, how many of its cells are open at a side, where its box cuts it off.
    pub(crate) open: BTreeMap<u32, u32>,
    /// The finest step it was meshed at, or 0 for none.
    pub(crate) step: f32,
}

#[derive(Clone, Copy)]
struct Vertex {
    at: Vec3,
    normal: Vec3,
    /// Its planes, if it's on an edge.
    edge: Option<(u32, u32)>,
}

/// The share that a mesh misses of a line's surface that's told, and of what misses few squares, as an
/// edge may well end short.
const SHARE: [f32; 2] = [0.08, 0.25];
const FEW: u32 = 6;

/// What a mesh misses of what a line made.
pub(crate) struct Broken {
    pub(crate) line: u32,
    /// About what share of its surface.
    pub(crate) share: f32,
    /// Whether that's worth telling, and isn't only lumpy.
    pub(crate) told: bool,
}

impl Lost {
    /// What of `shape` its meshes, `made`, miss more of than a tip. What's slender for the step and lacks
    /// any of it is lumpy at best.
    pub(crate) fn broken(&self, shape: &Shape, made: &[Mesh]) -> Vec<Broken> {
        const LUMPY: f32 = 0.002;
        /// The least share told of what's slender.
        const PIECES: f32 = 0.01;
        /// How slender a thing is, in steps, that no point of the grid may be in.
        const SLENDER: f32 = std::f32::consts::SQRT_2;
        if self.lines.is_empty() && self.hung.is_empty() {
            return Vec::new();
        }
        let mut slender = BTreeSet::new();
        shape.solids(&mut |stood| {
            if !stood.cuts && stood.slender() < self.step * SLENDER {
                slender.insert(stood.line);
            }
        });
        let lines: BTreeSet<u32> = self.lines.keys().chain(&slender).copied().collect();
        let each = lines.into_iter().filter_map(|line| {
            let slender = slender.contains(&line);
            let count = |of: &BTreeMap<u32, u32>| of.get(&line).copied().unwrap_or(0);
            let lost = count(&self.lines) + if slender { count(&self.hung) } else { 0 };
            if lost < 2 {
                return None;
            }
            let lines = made.iter().flat_map(|mesh| &mesh.lines);
            let kept = lines.filter(|&&of| of == line).count();
            // A square of a side has about a vertex.
            let share = lost as f32 / (lost as usize + kept) as f32;
            let torn = share >= SHARE[usize::from(lost < FEW)];
            let found = Broken {
                line,
                share,
                told: torn || slender && lost >= FEW && share >= PIECES,
            };
            (torn || slender && share >= LUMPY).then_some(found)
        });
        each.collect()
    }

    pub(crate) fn add(&mut self, other: Self) {
        self.step = match self.step {
            0.0 => other.step,
            step => step.min(other.step),
        };
        let each = [
            (&mut self.lines, other.lines),
            (&mut self.hung, other.hung),
            (&mut self.open, other.open),
        ];
        for (all, own) in each {
            for (line, count) in own {
                *all.entry(line).or_default() += count;
            }
        }
    }
}

/// The step of `shape` where its model's is `step` and what's thin in it would have `fit`: as near that as
/// a mesh costs little, as one small thing on a large part may ask for it.
pub(crate) fn affordable(shape: &Shape, step: f32, fit: f32) -> f32 {
    /// The most blocks taken for it, about as many as ten whole figures have in a game.
    const MOST: usize = 4000;
    let mut fit = fit;
    while fit < step && !fits(shape, fit, MOST) {
        fit = (fit * 1.15).min(step);
    }
    fit
}

/// `shape`'s surface as [`mesh`] makes it, at finer steps where one of `step` misses some of what's thin:
/// down to `fit` at any cost, and to `finest` where that costs little.
pub(crate) fn whole_mesh(
    shape: &Shape,
    step: f32,
    [fit, finest]: [f32; 2],
    bones: &[Bone],
) -> Result<(Vec<Mesh>, Lost), String> {
    /// The most blocks a mesh finer than `fit` takes, about as many as a whole figure has in a game.
    const MOST: usize = 400;
    let mut step = step;
    let mut made = mesh(shape, step, bones)?;
    while !made.1.broken(shape, &made.0).is_empty() {
        let next = if step > fit * 1.01 {
            (step / 2.0).max(fit)
        } else {
            step / 2.0
        };
        if next < fit && (next < finest || !fits(shape, next, MOST)) {
            break;
        }
        // One too fine for its size leaves the last.
        let Ok(finer) = mesh(shape, next, bones) else {
            break;
        };
        (step, made) = (next, finer);
    }
    Ok(made)
}

/// `shape`'s surface at a spacing of `step`, a mesh for each of its surfaces, or none if it has no
/// surface or is thinner than a step, with what it doesn't show.
///
/// Its cells lie the same way from the origin whatever the shape, so pieces made apart meet.
pub(crate) fn mesh(shape: &Shape, step: f32, bones: &[Bone]) -> Result<(Vec<Mesh>, Lost), String> {
    let mut blocks = Vec::new();
    if !find(shape, step, MOST_BLOCKS, &mut blocks) {
        return Err(format!(
            "its step of {step:.4} m is too fine for its size: the mesh would pass 3 million vertices"
        ));
    }
    let mut work = Work::default();
    // A crossed edge's ends are within a step of the surface.
    work.spare.band = Band::round(step * 1.8);
    let pieces: Vec<Piece> = (blocks.into_iter())
        .filter_map(|block| work.piece(block, step))
        .collect();
    let mut lost = Lost {
        step,
        ..Lost::default()
    };
    let places: Places<IVec3, usize> = (pieces.iter().enumerate())
        .map(|(index, piece)| (piece.at, index))
        .collect();
    for (at, shape) in &work.missed {
        if !is_near(*at, &pieces, &places, step) {
            let line = shape.shown(*at, &Spot::new(*at, Vec3::Z)).line;
            *lost.lines.entry(line).or_default() += 1;
        }
    }
    for (at, shape, goes_on) in &work.ends {
        let line = shape.shown(*at, &Spot::new(*at, Vec3::Z)).line;
        let of = match goes_on {
            true => &mut lost.lines,
            false => &mut lost.hung,
        };
        *of.entry(line).or_default() += 1;
    }
    let meshes = join(&pieces, &places, step, !bones.is_empty(), &mut lost);
    Ok((meshes, lost))
}

/// Whether a mesh of `shape` at `step` takes no more than `most` blocks.
pub(crate) fn fits(shape: &Shape, step: f32, most: usize) -> bool {
    let (low, high) = shape.bounds();
    let across = (high - low) / (step * SIDE as f32) + 2.0;
    if across.x * across.y * across.z <= most as f32 {
        return true;
    }
    find(shape, step, most, &mut Vec::new())
}

/// Whether `pieces` have a vertex as near `at`, a place in their shape, as a cell's own is.
fn is_near(at: Vec3, pieces: &[Piece], places: &Places<IVec3, usize>, step: f32) -> bool {
    /// In steps.
    const NEAR: f32 = 0.85;
    let side = SIDE as i32;
    let own = (at / step - ASIDE).floor().as_ivec3();
    (0..27).any(|to| {
        let cell = own + IVec3::new(to % 3 - 1, to / 3 % 3 - 1, to / 9 - 1);
        let Some(&index) = places.get(&cell.div_euclid(IVec3::splat(side))) else {
            return false;
        };
        let piece = &pieces[index];
        let cell = cell.rem_euclid(IVec3::splat(side));
        let cell = self::cell(cell.x as usize, cell.y as usize, cell.z as usize);
        (0..24).any(|edge| {
            let vertex = piece.vertex(cell, edge);
            vertex.is_some_and(|vertex| (piece.vertices[vertex].at - at).length() < step * NEAR)
        })
    })
}

/// Finds the blocks that `shape`'s surface may cross. False if they're over `most`.
fn find(shape: &Shape, step: f32, most_blocks: usize, blocks: &mut Vec<Block>) -> bool {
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
            if blocks.len() == most_blocks {
                return false;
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
    true
}

fn sample(x: usize, y: usize, z: usize) -> usize {
    x + ENDS * (y + ENDS * z)
}

fn cell(x: usize, y: usize, z: usize) -> usize {
    x + SIDE * (y + SIDE * z)
}

/// The strides from a sample to the next along each axis.
const STRIDES: [usize; 3] = [1, ENDS, ENDS * ENDS];

/// From a cell's first corner to the sample that each of its edges starts at, by axis: four along each,
/// at the corner, past it along the next axis, along the one after, and along both.
const EDGES: [usize; 12] = {
    let mut edges = [0; 12];
    let mut edge = 0;
    while edge < 12 {
        let axis = edge / 4;
        let next = STRIDES[(axis + 1) % 3] * (edge & 1);
        let after = STRIDES[(axis + 2) % 3] * (edge >> 1 & 1);
        edges[edge] = axis * SAMPLES + next + after;
        edge += 1;
    }
    edges
};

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

/// An edge of the grid through a wall: its first sample and its axis, how far along it is in the wall, and
/// the distance there.
#[derive(Clone, Copy)]
struct Wall {
    sample: u16,
    axis: u8,
    at: f32,
    deep: f32,
}

/// An edge where a wall may be, whose `at` is asked next.
struct Seek {
    wall: Wall,
    /// Places along it and the distances there, between which a wall may be.
    known: [(f32, f32); 2],
}

impl Seek {
    /// Takes the distance `d` where it asked. Whether a wall may still be between two places it knows.
    fn narrow(&mut self, d: f32, step: f32) -> bool {
        let at = self.wall.at;
        let [a, b] = self.known;
        // How steeply it falls to there from each end.
        let falls = [(a.1 - d) / (at - a.0), (b.1 - d) / (b.0 - at)];
        let (from, to, steep) = if falls[0] >= falls[1] {
            ((at, d), b, falls[0])
        } else {
            (a, (at, d), falls[1])
        };
        // Distances change by no more than a point moves, so far off none are below 0 between.
        if steep <= 0.0 || from.1 + to.1 > (to.0 - from.0) * step {
            return false;
        }
        self.known = [from, to];
        // Where two such falls meet, as a flat wall's do.
        let middle = (from.0 + to.0) / 2.0 + (from.1 - to.1) / steep / 2.0;
        let edge = (to.0 - from.0) * 0.02;
        self.wall.at = middle.clamp(from.0 + edge, to.0 - edge);
        true
    }
}

/// Whether a cell's `edge`, by its number, lies on its side across an axis, the `far` one or the near.
fn lies(edge: u8, (axis, far): (usize, bool)) -> bool {
    // The number says where it is across its own axis, the next axis's bit first.
    let (own, side) = (usize::from(edge % 12 / 4), edge % 4);
    match (axis + 3 - own) % 3 {
        0 => false,
        1 => (side & 1 != 0) == far,
        _ => (side & 2 != 0) == far,
    }
}

/// Which sheet of the surface each of `found`'s places on a cell's `edges` is on: the number of one of
/// them that's on it too.
///
/// On each side of the cell, places are joined two by two where the surface goes on from one to the
/// other, those that face alike first. The cell across that side joins them the same way.
fn sheets(found: &[(Vec3, Vec3)], edges: &[u8]) -> [u8; 24] {
    let mut sheets: [u8; 24] = std::array::from_fn(|at| at as u8);
    let mut both = |a: usize, b: usize| {
        let (of, to) = (sheets[a], sheets[b]);
        for sheet in &mut sheets {
            if *sheet == of.max(to) {
                *sheet = of.min(to);
            }
        }
    };
    for axis in 0..3 {
        for far in [false, true] {
            let mut on: Vec<usize> = (0..edges.len())
                .filter(|&at| lies(edges[at], (axis, far)))
                .collect();
            while on.len() > 1 {
                let mut most = (f32::NEG_INFINITY, 0, 1);
                for a in 0..on.len() {
                    for b in a + 1..on.len() {
                        let alike = found[on[a]].1.dot(found[on[b]].1);
                        if alike > most.0 {
                            most = (alike, a, b);
                        }
                    }
                }
                let b = on.remove(most.2);
                let a = on.remove(most.1);
                both(a, b);
            }
        }
    }
    sheets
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
    /// Places in the shape by points of the grid that no edge crosses, which its mesh may miss.
    missed: Vec<(Vec3, Shape)>,
    /// Places in what's thin where its mesh ends, and whether it goes on there or its mesh has no width.
    ends: Vec<(Vec3, Shape, bool)>,
}

impl Work {
    fn piece(&mut self, block: Block, step: f32) -> Option<Piece> {
        let Block { at, shape } = block;
        // By its number from the origin, so that blocks that share a point have it at the same bits.
        let first = at * SIDE as i32;
        let place = |x: usize, y: usize, z: usize| {
            let at = first + IVec3::new(x as i32, y as i32, z as i32);
            (at.as_vec3() + ASIDE) * step
        };
        let along: [Vec3; ENDS] = std::array::from_fn(|at| place(at, at, at));
        self.points.resize(SAMPLES);
        for index in 0..SAMPLES {
            self.points.x[index] = along[index % ENDS].x;
            self.points.y[index] = along[index / ENDS % ENDS].y;
            self.points.z[index] = along[index / (ENDS * ENDS)].z;
        }
        self.field.resize(SAMPLES, 0.0);
        shape.fill(&self.points, &mut self.field, &mut self.spare);
        let inside = |d: f32| d < 0.0;
        let walls = self.walls(&shape, place, step);
        self.miss(&shape, &walls, place, step);
        let first = inside(self.field[0]);
        if walls.is_empty() && self.field.iter().all(|&d| inside(d) == first) {
            return None;
        }

        // Where the surface crosses the grid's edges.
        self.on.clear();
        self.on.resize(SAMPLES * 3, NONE);
        let mut ends = Vec::new();
        let mut faces = Vec::new();
        for z in 0..ENDS {
            for y in 0..ENDS {
                for x in 0..ENDS {
                    let index = sample(x, y, z);
                    let here = self.field[index];
                    for axis in 0..3 {
                        if [x, y, z][axis] == SIDE {
                            continue;
                        }
                        let there = self.field[index + STRIDES[axis]];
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
                            faces.push((cell(x, y, z) as u16, axis as u8, inside(here), false));
                        }
                    }
                }
            }
        }
        for wall in &walls {
            let index = usize::from(wall.sample);
            let axis = usize::from(wall.axis);
            let [x, y, z] = [index % ENDS, index / ENDS % ENDS, index / (ENDS * ENDS)];
            let along = [Vec3::X, Vec3::Y, Vec3::Z][axis] * step;
            self.on[axis * SAMPLES + index] = ends.len() as u16 | TWICE;
            let within = (wall.at, wall.deep);
            let sides = [
                ((0.0, self.field[index]), within),
                (within, (1.0, self.field[index + STRIDES[axis]])),
            ];
            for (other, (near, far)) in sides.into_iter().enumerate() {
                ends.push(Crossing {
                    from: place(x, y, z),
                    along,
                    near,
                    far,
                });
                if x < SIDE && y < SIDE && z < SIDE {
                    faces.push((cell(x, y, z) as u16, axis as u8, other == 1, other == 1));
                }
            }
        }
        let crossed = self.crossed(&shape, &mut ends, step);
        let slopes = self.slopes(&shape, &crossed, step * 0.04);
        self.crossings.clear();
        self.crossings.extend(crossed.into_iter().zip(slopes));

        // Each cell's vertex, where the planes on its edges meet.
        let mut cells = vec![NONE; SIDE * SIDE * SIDE];
        let mut split: Vec<Split> = Vec::new();
        let mut vertices: Vec<Vertex> = Vec::new();
        let mut planes = Vec::new();
        let mut found = [(Vec3::ZERO, Vec3::ZERO); 24];
        let mut edges = [0_u8; 24];
        for z in 0..SIDE {
            for y in 0..SIDE {
                for x in 0..SIDE {
                    let corner = sample(x, y, z);
                    let mut count = 0;
                    let mut twice = false;
                    for (edge, to) in EDGES.into_iter().enumerate() {
                        let on = self.on[corner + to];
                        if on == NONE {
                            continue;
                        }
                        let first = usize::from(on & !TWICE);
                        found[count] = self.crossings[first];
                        edges[count] = edge as u8;
                        count += 1;
                        if on & TWICE != 0 {
                            twice = true;
                            found[count] = self.crossings[first + 1];
                            edges[count] = edge as u8 + 12;
                            count += 1;
                        }
                    }
                    if count == 0 {
                        continue;
                    }
                    let from = place(x, y, z);
                    if !twice {
                        cells[cell(x, y, z)] = vertices.len() as u16;
                        vertices.push(vertex(&found[..count], from, step, &mut planes));
                        continue;
                    }
                    // A wall's sides have a vertex each, but where it ends, which has one.
                    let sheets = sheets(&found[..count], &edges[..count]);
                    let mut of = [NONE; 24];
                    for sheet in 0..count as u8 {
                        let mut own = [(Vec3::ZERO, Vec3::ZERO); 24];
                        let mut on = [0; 24];
                        let mut held = 0;
                        for at in (0..count).filter(|&at| sheets[at] == sheet) {
                            own[held] = found[at];
                            on[held] = edges[at];
                            held += 1;
                            of[usize::from(edges[at])] = vertices.len() as u16;
                        }
                        if held > 0 {
                            let mut vertex = vertex(&own[..held], from, step, &mut planes);
                            if let Some((end, side)) = self.follow(&shape, &own[..held], from, step)
                            {
                                vertex.at = end;
                                let on = &on[..held];
                                let crosses = |side| on.iter().any(|&edge| lies(edge, side));
                                let goes_on = side.is_some_and(|side| !crosses(side));
                                if goes_on || on.iter().all(|&edge| edge % 12 == on[0] % 12) {
                                    self.ends.push((end, shape.clone(), goes_on));
                                }
                            }
                            vertices.push(vertex);
                        }
                    }
                    cells[cell(x, y, z)] = split.len() as u16 | TWICE;
                    split.push(of);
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
        self.ask(&shape);
        for (&at, &d) in smooth.iter().zip(&self.taps) {
            let vertex = &mut vertices[at];
            vertex.at -= vertex.normal * d.clamp(-step * 0.5, step * 0.5);
        }
        Some(Piece {
            at,
            shape,
            cells,
            split,
            vertices,
            planes,
            faces,
        })
    }

    /// The distances of `points` from `shape`, into `taps`.
    fn ask(&mut self, shape: &Shape) {
        self.taps.resize(self.points.len(), 0.0);
        if !self.taps.is_empty() {
            shape.fill(&self.points, &mut self.taps, &mut self.spare);
        }
    }

    /// The grid's edges that run through a wall of `shape` from outside to outside.
    ///
    /// Distances fall toward a wall from both its sides. So an edge through one is where they rise
    /// both ways from its ends, and its ends are together nearer than the edge is long.
    fn walls(
        &mut self,
        shape: &Shape,
        place: impl Fn(usize, usize, usize) -> Vec3,
        step: f32,
    ) -> Vec<Wall> {
        /// How deep in a wall a point is that shows it's there, in steps.
        const DEEP: f32 = 1e-3;
        const ROUNDS: u32 = 4;
        let rises = |past: f32, end: f32, both: f32| past - end > both * 0.5;
        let mut left: Vec<Seek> = Vec::new();
        // Those at the block's sides, whose next point is past them. It's asked for, as what's a wall
        // mustn't turn on where blocks lie.
        let mut beside: Vec<(Seek, f32)> = Vec::new();
        self.points.clear();
        for (index, &here) in self.field.iter().enumerate() {
            if !(here > 0.0 && here < step) {
                continue;
            }
            let at = [index % ENDS, index / ENDS % ENDS, index / (ENDS * ENDS)];
            for axis in 0..3 {
                if at[axis] == SIDE {
                    continue;
                }
                let stride = STRIDES[axis];
                let there = self.field[index + stride];
                let both = here + there;
                if there <= 0.0 || both >= step {
                    continue;
                }
                let (first, last) = (at[axis] == 0, at[axis] + 1 == SIDE);
                if !(first || rises(self.field[index - stride], here, both))
                    || !(last || rises(self.field[index + stride * 2], there, both))
                {
                    continue;
                }
                let seek = Seek {
                    wall: Wall {
                        sample: index as u16,
                        axis: axis as u8,
                        at: 0.5,
                        deep: 0.0,
                    },
                    known: [(0.0, here), (1.0, there)],
                };
                if !(first || last) {
                    left.push(seek);
                    continue;
                }
                let along = [Vec3::X, Vec3::Y, Vec3::Z][axis] * step;
                let past = if first { -along } else { along * 2.0 };
                self.points.push(place(at[0], at[1], at[2]) + past);
                beside.push((seek, if first { here } else { there }));
            }
        }
        self.ask(shape);
        for ((seek, end), &past) in beside.into_iter().zip(&self.taps) {
            if rises(past, end, seek.known[0].1 + seek.known[1].1) {
                left.push(seek);
            }
        }
        let mut walls = Vec::new();
        for _ in 0..ROUNDS {
            if left.is_empty() {
                break;
            }
            self.points.clear();
            for Seek { wall, .. } in &left {
                let index = usize::from(wall.sample);
                let from = place(index % ENDS, index / ENDS % ENDS, index / (ENDS * ENDS));
                let along = [Vec3::X, Vec3::Y, Vec3::Z][usize::from(wall.axis)];
                self.points.push(from + along * (wall.at * step));
            }
            self.ask(shape);
            let mut taps = self.taps.iter();
            left.retain_mut(|seek| {
                let d = *taps.next().expect("one each");
                if d < -step * DEEP {
                    seek.wall.deep = d;
                    walls.push(seek.wall);
                    return false;
                }
                seek.narrow(d, step)
            });
        }
        // In the grid's order, whatever round found each.
        walls.sort_unstable_by_key(|wall| (wall.sample, wall.axis));
        walls
    }

    /// Keeps the places in `shape` that are near a point of the grid none of whose edges is crossed.
    fn miss(
        &mut self,
        shape: &Shape,
        walls: &[Wall],
        place: impl Fn(usize, usize, usize) -> Vec3,
        step: f32,
    ) {
        /// How far under the surface it's looked for, in steps.
        const UNDER: [f32; 3] = [0.01, 0.05, 0.15];
        let crossed = |index: usize, axis: usize| {
            let key = (index as u16, axis as u8);
            let found = walls.binary_search_by_key(&key, |wall| (wall.sample, wall.axis));
            found.is_ok()
        };
        self.points.clear();
        for z in 0..SIDE {
            for y in 0..SIDE {
                for x in 0..SIDE {
                    let index = sample(x, y, z);
                    let here = self.field[index];
                    // An edge from a point nearer than this to a flat surface crosses it.
                    if !(here > 0.0 && here < step * 0.57) {
                        continue;
                    }
                    // The way out, by the farther of the two points each way, as what's thin has its
                    // other side past it.
                    let mut out = Vec3::ZERO;
                    let mut near = false;
                    for axis in 0..3 {
                        let next = self.field[index + STRIDES[axis]];
                        let before = match [x, y, z][axis] {
                            0 => next,
                            _ => self.field[index - STRIDES[axis]],
                        };
                        near |= next < 0.0 || before < 0.0 || crossed(index, axis);
                        near |= [x, y, z][axis] > 0 && crossed(index - STRIDES[axis], axis);
                        out[axis] = if next > before {
                            next - here
                        } else {
                            here - before
                        };
                    }
                    let steep = out.length();
                    if near || steep <= 0.0 {
                        continue;
                    }
                    let away = (here / steep).min(1.0);
                    for under in UNDER {
                        let to = out / steep * ((away + under) * step);
                        self.points.push(place(x, y, z) - to);
                    }
                }
            }
        }
        self.ask(shape);
        for (at, under) in self.taps.as_chunks::<3>().0.iter().enumerate() {
            if let Some(within) = under.iter().position(|&d| d < 0.0) {
                self.missed
                    .push((self.points.get(at * 3 + within), shape.clone()));
            }
        }
    }

    /// Where what's thin ends in the cell at `from`, or the side of the cell it goes on through, its axis
    /// and whether it's the farther. The places where it crosses the cell's edges, `found`, say where
    /// it is and not how far it goes. `None` for what isn't thin there.
    ///
    /// It's followed from their middle, a short way at a time, each time where the shape is deepest.
    fn follow(
        &mut self,
        shape: &Shape,
        found: &[(Vec3, Vec3)],
        from: Vec3,
        step: f32,
    ) -> Option<(Vec3, Option<(usize, bool)>)> {
        /// How far it's followed at a time, in steps, and how often at most.
        const FAR: f32 = 0.3;
        const TIMES: u32 = 8;
        // Its two sides face apart.
        let thin = (found.iter()).any(|(_, a)| (found.iter()).any(|(_, b)| a.dot(*b) < -0.5));
        if !thin {
            return None;
        }
        let share = 1.0 / found.len() as f32;
        let mut at = found.iter().fold(Vec3::ZERO, |sum, (at, _)| sum + *at) * share;
        let mut way = (from + step * 0.5 - at).normalize_or_zero();
        let mut wide = 0.0;
        for _ in 0..TIMES {
            self.points.clear();
            self.points.push(at);
            let ways = (0..27).filter(|&to| to != 13).map(|to| {
                let to = IVec3::new(to % 3 - 1, to / 3 % 3 - 1, to / 9 - 1);
                to.as_vec3().normalize_or_zero()
            });
            let ways = ways.filter(|to| to.dot(way) > wide);
            let ways: Vec<Vec3> = ways.collect();
            for to in &ways {
                self.points.push(at + *to * (FAR * step));
            }
            self.ask(shape);
            if self.taps[0] >= 0.0 {
                return None;
            }
            // The deepest, and of those as deep, the most straight on.
            let best = (ways.iter().zip(&self.taps[1..]))
                .filter(|(_, d)| **d < 0.0)
                .map(|(to, d)| (d / step - to.dot(way) * 0.3, *to))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, to)) = best else {
                break;
            };
            let next = at + to * (FAR * step);
            // A side it goes toward, as it may start on another.
            let past = (next - from) / step;
            let out = |&axis: &usize| {
                to[axis] > 0.0 && past[axis] > 1.0 || to[axis] < 0.0 && past[axis] < 0.0
            };
            if let Some(axis) = (0..3).find(out) {
                let far = to[axis] > 0.0;
                let side = from[axis] + if far { step } else { 0.0 };
                let share = ((side - at[axis]) / (next[axis] - at[axis])).clamp(0.0, 1.0);
                return Some((at + (next - at) * share, Some((axis, far))));
            }
            (at, way, wide) = (next, to, 0.6);
        }
        // The last of it, straight on.
        const PLACES: usize = 6;
        self.points.clear();
        for place in 0..=PLACES {
            self.points
                .push(at + way * (FAR * step * place as f32 / PLACES as f32));
        }
        self.ask(shape);
        let within = self.taps.iter().take_while(|&&d| d < 0.0).count();
        let mut end = within.saturating_sub(1) as f32;
        if (1..=PLACES).contains(&within) {
            let (a, b) = (self.taps[within - 1], self.taps[within]);
            end += a / (a - b);
        }
        let end = at + way * (FAR * step * end / PLACES as f32);
        Some((end.clamp(from, from + step), None))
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
            self.ask(shape);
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
fn join(
    pieces: &[Piece],
    places: &Places<IVec3, usize>,
    step: f32,
    rigged: bool,
    lost: &mut Lost,
) -> Vec<Mesh> {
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
        for &(cell, axis, leaves, other) in &piece.faces {
            let cell = i32::from(cell);
            let corner = IVec3::new(cell % side, cell / side % side, cell / (side * side));
            let [u, v] = across(usize::from(axis));
            // The four cells round the edge, counterclockwise seen from its far end, and which of each
            // one's edges it is.
            let around = [(-u - v, 3), (-v, 2), (IVec3::ZERO, 0), (-u, 1)].map(|(to, beside)| {
                let edge = usize::from(axis) * 4 + beside + if other { 12 } else { 0 };
                let at = corner + to;
                let block = piece.at + at.div_euclid(IVec3::splat(side));
                let at = at.rem_euclid(IVec3::splat(side));
                let &index = places.get(&block)?;
                let at = self::cell(at.x as usize, at.y as usize, at.z as usize);
                Some((index, pieces[index].vertex(at, edge)?))
            });
            let [Some(a), Some(b), Some(c), Some(d)] = around else {
                if let Some(&(of, vertex)) = around.iter().flatten().next() {
                    let at = pieces[of].vertices[vertex].at;
                    let line = piece.shape.shown(at, &Spot::new(at, Vec3::Z)).line;
                    *lost.open.entry(line).or_default() += 1;
                }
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
