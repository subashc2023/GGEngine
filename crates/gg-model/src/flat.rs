//! Solids with flat faces alone, meshed as those faces.
//!
//! Joined, cut and met without a blend, such solids keep flat faces, and their paint is linear across
//! each piece of one. So each face is split where another face or an edge of paint crosses it, the pieces
//! the shape's distances call its surface stay, and those that go on without a seam merge again. That
//! takes the fewest triangles, at any step, and no grid.

use gg_core::math::{IVec3, Mat3, Vec2, Vec3};

use crate::Places;
use crate::facets::{self, Face};
use crate::finish::{Finish, Layer, Spot};
use crate::mesh::Mesh;
use crate::shape::{Kind, Shape};

/// The most faces it takes, as each asks every other.
const MOST_FACES: usize = 3000;

/// The widest soft edge of a spot that's taken for a hard one, in metres.
const HARD: f32 = 0.011;

/// How many flat pieces a fade's easing is drawn as.
const EASED: u32 = 6;

/// A shape's faces and what else splits them.
#[derive(Default)]
struct Parts {
    faces: Vec<Face>,
    /// Faces of spots, whose paint ends at them.
    spots: Vec<Face>,
    /// Planes where a gradient's slope changes, each its normal and how far along it.
    breaks: Vec<(Vec3, f32)>,
    /// The widest soft edge among the spots.
    soft: f32,
}

/// Where a shape within others stands in the model's space, and what's known of its paint.
#[derive(Clone, Copy)]
struct Stand {
    there: Mat3,
    back: Mat3,
    offset: Vec3,
    /// Whether paint over it hides its own.
    painted: bool,
    /// Whether bones over it move it whatever its own are.
    pulled: bool,
}

impl Parts {
    /// Adds what `shape` is made of. Whether all of it is flat.
    fn add(&mut self, shape: &Shape, stand: Stand) -> bool {
        match &shape.0.kind {
            Kind::Solid(solid, _) => {
                let Some(faces) = facets::faces(solid) else {
                    return false;
                };
                self.faces.extend(faces.into_iter().map(|mut face| {
                    let turn = stand.back.transpose();
                    face.out = (turn * face.out).normalize_or(Vec3::Z);
                    for at in &mut face.points {
                        *at = stand.there * *at + stand.offset;
                    }
                    for normal in &mut face.normals {
                        *normal = (turn * *normal).normalize_or(face.out);
                    }
                    if face.out.dot(normal(face.points.iter().copied())) < 0.0 {
                        face.points.reverse();
                        face.normals.reverse();
                    }
                    face
                }));
                self.faces.len() <= MOST_FACES
            }
            Kind::Any(shapes) => shapes.iter().all(|shape| self.add(shape, stand)),
            Kind::Cut(a, b, reach) | Kind::Meet(a, b, reach) => {
                *reach <= 0.0 && self.add(a, stand) && self.add(b, stand)
            }
            Kind::Place(a, place) => {
                let there = place.back.inverse();
                let offset = stand.there * place.offset + stand.offset;
                let stand = Stand {
                    there: stand.there * there,
                    back: place.back * stand.back,
                    offset,
                    ..stand
                };
                self.add(a, stand)
            }
            Kind::Layer(a, layer) => {
                let painted =
                    stand.painted || matches!(**layer, Layer::Paint(_) | Layer::Ramp { .. });
                let pulled = stand.pulled || matches!(**layer, Layer::Pull { .. });
                let under = Stand {
                    painted,
                    pulled,
                    ..stand
                };
                self.paint(layer, stand) && self.add(a, under)
            }
            Kind::Join(..)
            | Kind::Grow(..)
            | Kind::Shell(..)
            | Kind::Twist(..)
            | Kind::Bumpy(..)
            | Kind::Warp(..)
            | Kind::Carved(..) => false,
        }
    }

    /// Adds where `layer` changes. Whether it's linear between.
    fn paint(&mut self, layer: &Layer, stand: Stand) -> bool {
        let mut cross = |axis: Vec3, at: f32| {
            let normal = stand.back.transpose() * axis;
            let long = normal.length();
            let far = at + normal.dot(stand.offset);
            self.breaks.push((normal / long, far / long));
        };
        match layer {
            Layer::Paint(_)
            | Layer::Facing { .. }
            | Layer::Hazed { .. }
            | Layer::Surface(_)
            | Layer::Strewn
            | Layer::Apart
            | Layer::Bones { .. } => true,
            // What bends needs places to bend at.
            Layer::Pull { bones, .. } => stand.pulled || bones.len() == 1,
            Layer::Mottled { .. }
            | Layer::Patched { .. }
            | Layer::Lined { .. }
            | Layer::Colored { .. }
            | Layer::Varied { .. } => stand.painted,
            Layer::Settled { .. } => false,
            _ if stand.painted => true,
            Layer::Ramp {
                axis, start, end, ..
            } => {
                cross(axis.unit(), *start);
                cross(axis.unit(), *end);
                true
            }
            Layer::Fade {
                axis, start, end, ..
            } => {
                for step in 0..=EASED {
                    let share = step as f32 / EASED as f32;
                    cross(axis.unit(), start + (end - start) * share);
                }
                true
            }
            Layer::Spot { shape, soft, .. } => {
                let mut own = Self::default();
                let flat = *soft <= HARD
                    && own.add(
                        shape,
                        Stand {
                            painted: true,
                            pulled: true,
                            ..stand
                        },
                    );
                self.spots.append(&mut own.faces);
                self.soft = self.soft.max(*soft);
                flat && self.spots.len() <= MOST_FACES
            }
        }
    }
}

/// A piece of a face: its corners' places, then their numbers once they're welded.
struct Cell {
    face: usize,
    points: Vec<Vec3>,
    ids: Vec<u32>,
    middle: Vec3,
    out: Vec3,
    /// Which of the planes it lies on.
    plane: usize,
}

/// `shape`'s faces as a mesh for each of its surfaces, or `None` if any of it isn't flat.
pub(crate) fn mesh(shape: &Shape, rigged: bool) -> Option<Vec<Mesh>> {
    let mut parts = Parts::default();
    let stand = Stand {
        there: Mat3::IDENTITY,
        back: Mat3::IDENTITY,
        offset: Vec3::ZERO,
        painted: false,
        pulled: false,
    };
    if !parts.add(shape, stand) {
        return None;
    }
    let (low, high) = shape.bounds();
    let extent = (high - low).max_element();
    let work = Work {
        shape,
        extent,
        // What's nearer than this is one place.
        near: (extent * 3e-5).max(1e-6),
        soft: parts.soft,
    };
    let mut cells = work.cells(&parts);
    let places = work.weld(&mut cells);
    Some(work.join(&parts.faces, &cells, &places, rigged))
}

struct Work<'a> {
    shape: &'a Shape,
    extent: f32,
    near: f32,
    soft: f32,
}

fn boxed(points: &[Vec3], slack: f32) -> (Vec3, Vec3) {
    let low = points.iter().fold(Vec3::INFINITY, |low, &at| low.min(at));
    let high = (points.iter()).fold(Vec3::NEG_INFINITY, |high, &at| high.max(at));
    (low - slack, high + slack)
}

/// The middle of a convex outline's area.
fn middle(points: &[Vec3]) -> Vec3 {
    let first = points[0];
    let (mut sum, mut whole) = (Vec3::ZERO, 0.0);
    for pair in points[1..].windows(2) {
        let area = (pair[0] - first).cross(pair[1] - first).length();
        sum += (first + pair[0] + pair[1]) / 3.0 * area;
        whole += area;
    }
    if whole > 0.0 {
        sum / whole
    } else {
        points.iter().copied().sum::<Vec3>() / points.len() as f32
    }
}

/// Splits a convex outline by a plane, or gives `None` if it lies on one side, within `near`.
fn split(points: &[Vec3], normal: Vec3, far: f32, near: f32) -> Option<[Vec<Vec3>; 2]> {
    let away: Vec<f32> = points.iter().map(|at| at.dot(normal) - far).collect();
    if away.iter().all(|&d| d <= near) || away.iter().all(|&d| d >= -near) {
        return None;
    }
    let mut sides = [Vec::new(), Vec::new()];
    for (at, &d) in away.iter().enumerate() {
        let next = (at + 1) % points.len();
        if d <= near {
            sides[0].push(points[at]);
        }
        if d >= -near {
            sides[1].push(points[at]);
        }
        if d.abs() > near && away[next].abs() > near && (d < 0.0) != (away[next] < 0.0) {
            let cross = points[at] + (points[next] - points[at]) * (d / (d - away[next]));
            sides.iter_mut().for_each(|side| side.push(cross));
        }
    }
    sides.iter().all(|side| side.len() > 2).then_some(sides)
}

/// Whether more of the line from `a` to `b` than `near` lies in a convex outline that faces `out`.
fn crosses(points: &[Vec3], out: Vec3, [a, b]: [Vec3; 2], near: f32) -> bool {
    let (mut from, mut to) = (0.0_f32, 1.0_f32);
    let long = (b - a).length();
    for (at, &p) in points.iter().enumerate() {
        let side = points[(at + 1) % points.len()] - p;
        let inward = out.cross(side).normalize_or_zero();
        let (d, e) = ((a - p).dot(inward), (b - p).dot(inward));
        if d <= near && e <= near {
            return false;
        }
        if d < 0.0 {
            from = from.max(d / (d - e));
        } else if e < 0.0 {
            to = to.min(d / (d - e));
        }
    }
    (to - from) * long > near
}

/// Whether a convex outline that faces `out` holds `at`, a point on its plane.
fn holds(points: &[Vec3], out: Vec3, at: Vec3) -> bool {
    (0..points.len()).all(|i| {
        let side = points[(i + 1) % points.len()] - points[i];
        out.cross(side).dot(at - points[i]) >= 0.0
    })
}

impl Work<'_> {
    /// The pieces of `parts`' faces that are the shape's surface.
    fn cells(&self, parts: &Parts) -> Vec<Cell> {
        let near = self.near;
        let boxes = |faces: &[Face]| -> Vec<(Vec3, Vec3)> {
            faces.iter().map(|face| boxed(&face.points, near)).collect()
        };
        let (faces_boxes, spots_boxes) = (boxes(&parts.faces), boxes(&parts.spots));
        let flat = |a: &Face, b: &Face| {
            a.out.dot(b.out).abs() > 1.0 - 1e-6
                && (b.points.iter()).all(|at| (*at - a.points[0]).dot(a.out).abs() < near)
        };
        let mut cells: Vec<Cell> = Vec::new();
        for (index, face) in parts.faces.iter().enumerate() {
            let (low, high) = faces_boxes[index];
            let far = face.out.dot(face.points[0]);
            let mut pieces = vec![face.points.clone()];
            let cut = |pieces: &mut Vec<Vec<Vec3>>, normal: Vec3, far: f32, line| {
                for at in 0..pieces.len() {
                    let piece = &pieces[at];
                    if let Some(line) = line
                        && !crosses(piece, face.out, line, near)
                    {
                        continue;
                    }
                    if let Some([one, other]) = split(piece, normal, far, near) {
                        pieces[at] = one;
                        pieces.push(other);
                    }
                }
            };
            let others = (parts.faces.iter().zip(&faces_boxes))
                .chain(parts.spots.iter().zip(&spots_boxes))
                .enumerate();
            // Earlier faces on this one's plane, which show where both lie.
            let mut shared = Vec::new();
            for (at, (other, (its_low, its_high))) in others {
                if at == index || !(its_low.cmple(high).all() && its_high.cmpge(low).all()) {
                    continue;
                }
                let corners = &other.points;
                if flat(face, other) {
                    if at < index {
                        shared.push(other);
                    }
                    for (i, &a) in corners.iter().enumerate() {
                        let b = corners[(i + 1) % corners.len()];
                        let side = (b - a).cross(face.out).normalize_or_zero();
                        cut(&mut pieces, side, side.dot(a), Some([a, b]));
                    }
                    continue;
                }
                // Where the other crosses this one's plane, or lies along it.
                let mut ends: Vec<Vec3> = Vec::new();
                for (i, &a) in corners.iter().enumerate() {
                    let b = corners[(i + 1) % corners.len()];
                    let (d, e) = (a.dot(face.out) - far, b.dot(face.out) - far);
                    if d.abs() <= near {
                        ends.push(a);
                    } else if e.abs() > near && (d < 0.0) != (e < 0.0) {
                        ends.push(a + (b - a) * (d / (d - e)));
                    }
                }
                let Some(&a) = ends.first() else { continue };
                let away = |at: &Vec3| (*at - a).length_squared();
                let b = *(ends.iter())
                    .max_by(|p, q| away(p).total_cmp(&away(q)))
                    .expect("one or more");
                if (b - a).length() > near {
                    cut(&mut pieces, other.out, other.out.dot(a), Some([a, b]));
                }
            }
            for &(normal, far) in &parts.breaks {
                cut(&mut pieces, normal, far, None);
            }
            let center = (low + high) / 2.0;
            let reach = (high - low).length() / 2.0 + near * 4.0;
            let (shape, ..) = self.shape.near(center, reach);
            for points in pieces {
                let middle = middle(&points);
                let within = |way: f32| shape.at(middle + face.out * (near * 2.0 * way)) < 0.0;
                let (above, below) = (within(1.0), within(-1.0));
                if above == below || (shared.iter()).any(|f| holds(&f.points, f.out, middle)) {
                    continue;
                }
                let out = if above { -face.out } else { face.out };
                let far = out.dot(middle);
                let plane = cells.iter().find(|cell| {
                    cell.out.dot(out) > 1.0 - 1e-6
                        && (cell.out.dot(cell.middle) - far).abs() < near * 2.0
                });
                let plane = plane.map_or(cells.len(), |cell| cell.plane);
                cells.push(Cell {
                    face: index,
                    points,
                    ids: Vec::new(),
                    middle,
                    out,
                    plane,
                });
            }
        }
        cells
    }

    /// Numbers `cells`' corners, one number a place, and gives their sides every corner that lies on
    /// them, so that no two cells leave a crack.
    fn weld(&self, cells: &mut [Cell]) -> Vec<Vec3> {
        let near = self.near * 2.0;
        let mut places: Vec<Vec3> = Vec::new();
        let mut held: Places<IVec3, Vec<u32>> = Places::default();
        let side = near * 4.0;
        for cell in cells.iter_mut() {
            for &at in &cell.points {
                let [low, high] = [at - near, at + near].map(|at| (at / side).floor().as_ivec3());
                let around = (low.z..=high.z).flat_map(move |z| {
                    (low.y..=high.y)
                        .flat_map(move |y| (low.x..=high.x).map(move |x| IVec3::new(x, y, z)))
                });
                let found = around
                    .filter_map(|block| held.get(&block))
                    .flatten()
                    .find(|&&id| (places[id as usize] - at).length() < near);
                let id = found.copied().unwrap_or_else(|| {
                    let id = places.len() as u32;
                    places.push(at);
                    let block = (at / side).floor().as_ivec3();
                    held.entry(block).or_default().push(id);
                    id
                });
                if cell.ids.last() != Some(&id) {
                    cell.ids.push(id);
                }
            }
            while cell.ids.len() > 1 && cell.ids.first() == cell.ids.last() {
                cell.ids.pop();
            }
            if cell
                .out
                .dot(normal(cell.ids.iter().map(|&id| places[id as usize])))
                < 0.0
            {
                cell.ids.reverse();
            }
        }
        let mut order: Vec<u32> = (0..places.len() as u32).collect();
        order.sort_by(|&a, &b| {
            let [a, b] = [a, b].map(|id| places[id as usize].x);
            a.total_cmp(&b)
        });
        for cell in cells {
            let ids = std::mem::take(&mut cell.ids);
            for (i, &from) in ids.iter().enumerate() {
                cell.ids.push(from);
                let to = ids[(i + 1) % ids.len()];
                let [a, b] = [from, to].map(|id| places[id as usize]);
                let long = (b - a).length();
                let along = (b - a) / long.max(1e-12);
                let (low, high) = boxed(&[a, b], near);
                let first = order.partition_point(|&id| places[id as usize].x < low.x);
                let mut on: Vec<(f32, u32)> = (order[first..].iter())
                    .take_while(|&&id| places[id as usize].x <= high.x)
                    .filter_map(|&id| {
                        let away = places[id as usize] - a;
                        let far = away.dot(along);
                        let off = (away - along * far).length_squared();
                        let is = id != from && id != to && off < near * near;
                        (is && far > 0.0 && far < long).then_some((far, id))
                    })
                    .collect();
                on.sort_by(|a, b| a.0.total_cmp(&b.0));
                cell.ids.extend(on.into_iter().map(|(_, id)| id));
            }
        }
        places
    }

    /// What shows at `at`, a point of a piece that goes on toward `inward` for `room` metres. Its color is
    /// what the piece's comes to there, whatever lies past its edge.
    fn shown(&self, shape: &Shape, at: Vec3, inward: Vec3, room: f32, out: Vec3) -> (Finish, Vec3) {
        let by = (self.extent * 1e-3).max(self.soft * 1.5).min(room * 0.4);
        let of = |far: f32| {
            let at = at + inward * far;
            shape.finish(at, &Spot::new(at, out))
        };
        let (one, two) = (of(by), of(by * 2.0));
        let slope = (one.color - two.color) / by.max(1e-9);
        let color = one.color + slope * by;
        (Finish { color, ..one }, slope)
    }

    /// Whether paint goes on without a seam from `a` to `b` over the side from `from` to `to`.
    fn goes_on(&self, a: &Cell, b: &Cell, [from, to]: [Vec3; 2]) -> bool {
        let at = (from + to) / 2.0;
        let (shape, ..) = self.shape.near(at, self.extent * 0.02);
        let across = a.out.cross(to - from).normalize_or_zero();
        let side = |cell: &Cell, way: Vec3| {
            let room = (cell.middle - at).dot(way).max(self.near);
            self.shown(&shape, at, way, room, a.out)
        };
        let ((one, up), (other, down)) = (side(a, across), side(b, -across));
        one.surface == other.surface
            && one.pull == other.pull
            && (one.color - other.color).abs().max_element() < 0.004
            && (up + down).abs().max_element() * self.extent < 0.02
    }

    /// The mesh of `cells`, those that go on into each other as one.
    fn join(&self, faces: &[Face], cells: &[Cell], places: &[Vec3], rigged: bool) -> Vec<Mesh> {
        let place = |id: u32| places[id as usize];
        let sides = |cell: &Cell| -> Vec<(u32, u32)> {
            let next = cell.ids.iter().cycle().skip(1);
            cell.ids.iter().copied().zip(next.copied()).collect()
        };
        // Cells that merge have one root.
        let mut roots: Vec<usize> = (0..cells.len()).collect();
        fn root(roots: &mut [usize], mut at: usize) -> usize {
            while roots[at] != at {
                roots[at] = roots[roots[at]];
                at = roots[at];
            }
            at
        }
        let mut over: Places<(usize, u32, u32), usize> = Places::default();
        for (index, cell) in cells.iter().enumerate() {
            for (a, b) in sides(cell) {
                over.insert((cell.plane, a, b), index);
            }
        }
        let mut gone: Places<(u32, u32, usize), ()> = Places::default();
        for (index, cell) in cells.iter().enumerate() {
            for (a, b) in sides(cell) {
                if let Some(&other) = over.get(&(cell.plane, b, a))
                    && other > index
                    && self.goes_on(cell, &cells[other], [place(a), place(b)])
                {
                    let (one, two) = (root(&mut roots, index), root(&mut roots, other));
                    roots[one.max(two)] = one.min(two);
                    gone.insert((a, b, index), ());
                    gone.insert((b, a, other), ());
                }
            }
        }
        // Each region's sides that are left, chained into loops, and a cell at each corner.
        let mut regions: Vec<(usize, Vec<Vec<u32>>)> = Vec::new();
        let mut left: Vec<Vec<(u32, u32)>> = vec![Vec::new(); cells.len()];
        let mut owners: Places<(usize, u32), usize> = Places::default();
        for (index, cell) in cells.iter().enumerate() {
            let own = root(&mut roots, index);
            for (a, b) in sides(cell) {
                owners.entry((own, a)).or_insert(index);
                if !gone.contains_key(&(a, b, index)) {
                    left[own].push((a, b));
                }
            }
        }
        let mut corners = vec![false; places.len()];
        for (own, mut left) in left.into_iter().enumerate() {
            let mut loops = Vec::new();
            while let Some((start, mut at)) = left.pop() {
                let mut ids = vec![start];
                let mut from = start;
                while at != start {
                    ids.push(at);
                    // Where loops touch, the one that turns the least past the inside goes on.
                    let back = place(from) - place(at);
                    let turn = |to: u32| {
                        let way = place(to) - place(at);
                        let (x, y) = (back.dot(way), way.cross(back).dot(cells[own].out));
                        facets::turn(x, y)
                    };
                    let next = (left.iter().enumerate())
                        .filter(|(_, side)| side.0 == at)
                        .min_by(|a, b| turn(a.1.1).total_cmp(&turn(b.1.1)))
                        .map(|(next, _)| next);
                    let Some(next) = next else { break };
                    from = at;
                    at = left.swap_remove(next).1;
                }
                if ids.len() > 2 {
                    let count = ids.len();
                    for i in 0..count {
                        let [a, b, c] = [i + count - 1, i, i + 1].map(|i| place(ids[i % count]));
                        let one = (b - a).normalize_or_zero();
                        let bends = one.cross((c - b).normalize_or_zero()).length() > 2e-3;
                        corners[ids[i] as usize] |= bends || one.dot(c - b) < 0.0;
                    }
                    loops.push(ids);
                }
            }
            if !loops.is_empty() {
                regions.push((own, loops));
            }
        }
        let mut meshes: Vec<Mesh> = Vec::new();
        let mut made: Places<(usize, IVec3, IVec3, IVec3), u32> = Places::default();
        for (own, mut loops) in regions {
            loops
                .iter_mut()
                .for_each(|ids| ids.retain(|&id| corners[id as usize]));
            loops.retain(|ids| ids.len() > 2);
            let out = cells[own].out;
            let [right, up] = facets::across(out);
            let flat = |id: u32| Vec2::new(place(id).dot(right), place(id).dot(up));
            let loops = loops.into_iter().map(|ids| {
                let points = ids.into_iter().map(|id| (id, flat(id)));
                points.collect::<Vec<_>>()
            });
            let triangles = facets::triangles(loops.collect());
            let mut held: Places<u32, (usize, u32)> = Places::default();
            let mut into = None;
            for corner in triangles.into_iter().flatten() {
                let index = *held.entry(corner).or_insert_with(|| {
                    let cell = &cells[owners[&(own, corner)]];
                    let at = place(corner);
                    let inward = cell.middle - at;
                    let room = inward.length();
                    let (shape, ..) = self.shape.near(at, self.extent * 0.02);
                    let face = &faces[cell.face];
                    let normal = face.normal(at) * face.out.dot(cell.out).signum();
                    let way = inward / room.max(1e-9);
                    let (finish, _) = self.shown(&shape, at, way, room, normal);
                    let mesh = *into.get_or_insert_with(|| {
                        let found = meshes.iter().position(|m| m.surface == finish.surface);
                        found.unwrap_or_else(|| {
                            meshes.push(Mesh {
                                surface: finish.surface,
                                exact: true,
                                ..Mesh::default()
                            });
                            meshes.len() - 1
                        })
                    });
                    let whole = |v: Vec3, by: f32| (v * by).round().as_ivec3();
                    let line = i32::from_ne_bytes(finish.line.to_ne_bytes());
                    let key = (
                        mesh,
                        IVec3::new(corner as i32, finish.pull.0[0].0.into(), line),
                        whole(normal, 500.0),
                        whole(finish.color, 1000.0),
                    );
                    let index = *made
                        .entry(key)
                        .or_insert_with(|| meshes[mesh].push(at, normal, &finish, rigged));
                    (mesh, index)
                });
                meshes[index.0].indices.push(index.1);
            }
        }
        meshes
    }
}

/// The way an outline faces, seen counterclockwise.
fn normal(points: impl Iterator<Item = Vec3>) -> Vec3 {
    let points: Vec<Vec3> = points.collect();
    let sides = (0..points.len()).map(|i| {
        let [a, b] = [points[i], points[(i + 1) % points.len()]].map(|at| at - points[0]);
        a.cross(b)
    });
    sides.sum()
}
