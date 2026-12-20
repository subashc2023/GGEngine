//! The navmesh a bake makes.
//!
//! It holds polygons (rectangles of a heightfield's walkable cells), the portals where they meet,
//! and each column's cells. Points are found on the navmesh by the cells.

use gg_core::math::{Vec2, Vec3};

/// A navmesh: the walkable cells of a heightfield, joined into rectangles, its polygons.
///
/// - Each cell is a square `cell_size` across. Its floor is at a multiple of `cell_height` above
///   the heightfield's lowest corner.
/// - Polygons are convex, so an agent crosses one in a straight line. Their edges shared with
///   neighbors' are portals.
/// - A column holds a cell for each floor an agent stands on there, such as under a platform and
///   on it.
///
/// A bake makes the navmesh whole and it never changes, so copies of the world share it.
#[derive(Debug, PartialEq)]
pub(super) struct NavMesh {
    /// The heightfield's lowest corner, in the world's space.
    pub(super) min: Vec3,
    pub(super) cell_size: f32,
    pub(super) cell_height: f32,
    /// Columns along X and along Z.
    pub(super) width: u32,
    pub(super) depth: u32,
    /// The agent's headroom and step height. A point within them stands on a floor
    /// ([`nearest`](Self::nearest)).
    pub(super) height: f32,
    pub(super) step_height: f32,
    pub(super) polygons: Vec<Polygon>,
    /// Each polygon's portals, in the polygon's range of them.
    pub(super) portals: Vec<Portal>,
    /// Where each column's cells start in `cells`, columns by Z then X, plus where the last ends.
    pub(super) columns: Vec<u32>,
    /// Each column's cells, the lowest first.
    pub(super) cells: Vec<Cell>,
    /// Connected component ID (`0, 1, ...`) of each polygon, for O(1) unreachable early-out.
    pub(super) islands: Vec<u32>,
}

/// A polygon of a [`NavMesh`]: a rectangle of columns, and the range of its portals.
///
/// The rectangle is `width` along X from `x` and `depth` along Z from `z`. Each of its columns
/// holds one of its cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Polygon {
    pub(super) x: u32,
    pub(super) z: u32,
    pub(super) width: u32,
    pub(super) depth: u32,
    pub(super) portals: [u32; 2],
}

/// Where a polygon meets another, `to`: a run of its edge between grid corners `a` and `b`.
///
/// Each corner is in cells from the lowest corner, along X and Z.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Portal {
    pub(super) to: u32,
    pub(super) a: [u32; 2],
    pub(super) b: [u32; 2],
}

/// A walkable cell: its floor, in cell heights, and its polygon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) floor: u16,
    pub(super) polygon: u32,
}

/// Fixed 64-bit sizes for [`NavMesh::measured_bytes`], so every platform and peer counts alike.
const NAVMESH_BASE_BYTES: u64 = 192;
const POLYGON_BYTES: u64 = 24;
const PORTAL_BYTES: u64 = 20;
const COLUMN_BYTES: u64 = 4;
const CELL_BYTES: u64 = 8;
const ISLAND_BYTES: u64 = 4;

const _: () = {
    assert!(std::mem::size_of::<NavMesh>() + 16 <= NAVMESH_BASE_BYTES as usize);
    assert!(std::mem::size_of::<Polygon>() <= POLYGON_BYTES as usize);
    assert!(std::mem::size_of::<Portal>() <= PORTAL_BYTES as usize);
    assert!(std::mem::size_of::<u32>() <= COLUMN_BYTES as usize);
    assert!(std::mem::size_of::<Cell>() <= CELL_BYTES as usize);
    assert!(std::mem::size_of::<u32>() <= ISLAND_BYTES as usize);
};

/// Cursor carried across segments while statelessly rehydrating a corridor on a baked [`NavMesh`].
#[derive(Clone, Copy)]
pub(super) struct CorridorWalk {
    pub(super) cell: [u32; 2],
    pub(super) poly: u32,
    pub(super) floor: f32,
}

/// Appends `poly` to `buf[..*len]` if it differs from the previous entry, returning `false` on
/// overflow.
fn push_poly(buf: &mut [u32], len: &mut usize, poly: u32) -> bool {
    if *len > 0 && buf[*len - 1] == poly {
        return true;
    }
    if *len >= buf.len() {
        return false;
    }
    buf[*len] = poly;
    *len += 1;
    true
}

/// Clamps `value` to `[lo, hi]` using explicit comparisons so zero signs stay platform-independent.
fn clamp_f32(value: f32, lo: f32, hi: f32) -> f32 {
    if value <= lo {
        lo
    } else if value >= hi {
        hi
    } else {
        value
    }
}

impl NavMesh {
    /// Deterministic heap bytes held by this baked navmesh, using fixed 64-bit element sizes.
    pub(super) fn measured_bytes(&self) -> u64 {
        NAVMESH_BASE_BYTES
            .saturating_add((self.polygons.len() as u64).saturating_mul(POLYGON_BYTES))
            .saturating_add((self.portals.len() as u64).saturating_mul(PORTAL_BYTES))
            .saturating_add((self.columns.len() as u64).saturating_mul(COLUMN_BYTES))
            .saturating_add((self.cells.len() as u64).saturating_mul(CELL_BYTES))
            .saturating_add((self.islands.len() as u64).saturating_mul(ISLAND_BYTES))
    }

    /// The portal index leaving polygon `from` into polygon `to`, if any.
    pub(super) fn portal_between(&self, from: u32, to: u32) -> Option<u32> {
        let [first, end] = self.polygons.get(from as usize)?.portals;
        (first..end).find(|&portal| self.portals[portal as usize].to == to)
    }

    /// Column index range covered by `[at - reach, at + reach]` along an axis starting at `min`.
    fn column_range(&self, at: f32, reach: f32, min: f32, cells: u32) -> Option<(u32, u32)> {
        if cells == 0 {
            return None;
        }
        let first = ((at - reach - min) / self.cell_size).floor();
        let last = ((at + reach - min) / self.cell_size).floor();
        let first = if first > 0.0 { first } else { 0.0 };
        let end = cells as f32 - 1.0;
        let last = if last < end { last } else { end };
        (first <= last).then_some((first as u32, last as u32))
    }

    /// Grid corner `corner`'s X and Z in the world.
    pub(super) fn corner(&self, [x, z]: [u32; 2]) -> Vec2 {
        let size = self.cell_size;
        Vec2::new(self.min.x + x as f32 * size, self.min.z + z as f32 * size)
    }

    /// The world height of floor `floor`.
    pub(super) fn height_of(&self, floor: u16) -> f32 {
        self.min.y + f32::from(floor) * self.cell_height
    }

    pub(super) fn column(&self, x: u32, z: u32) -> &[Cell] {
        let at = (z * self.width + x) as usize;
        let range = self.columns[at] as usize..self.columns[at + 1] as usize;
        &self.cells[range]
    }

    /// The column `across` falls in, if any.
    fn column_at(&self, across: Vec2) -> Option<[u32; 2]> {
        let x = ((across.x - self.min.x) / self.cell_size).floor();
        let z = ((across.y - self.min.z) / self.cell_size).floor();
        let inside = |at: f32, of: u32| at >= 0.0 && at < of as f32;
        (inside(x, self.width) && inside(z, self.depth)).then_some([x as u32, z as u32])
    }

    /// The middle of polygon `polygon`, across.
    pub(super) fn middle(&self, polygon: u32) -> Vec2 {
        let Polygon {
            x, z, width, depth, ..
        } = self.polygons[polygon as usize];
        let size = self.cell_size;
        let half = |from: u32, cells: u32| from as f32 * size + cells as f32 * size * 0.5;
        Vec2::new(self.min.x + half(x, width), self.min.z + half(z, depth))
    }

    /// The column inside `polygon`'s rectangle nearest `across`.
    pub(super) fn cell_in(&self, polygon: u32, across: Vec2) -> [u32; 2] {
        let rect = self.polygons[polygon as usize];
        let cell = |at: f32, min: f32, from: u32, cells: u32| {
            let at = ((at - min) / self.cell_size).floor();
            // Compared, so a point outside the polygon, or not a number, takes its nearest edge.
            let first = from as f32;
            let last = (from + cells - 1) as f32;
            let at = if at > first { at } else { first };
            (if at < last { at } else { last }) as u32
        };
        [
            cell(across.x, self.min.x, rect.x, rect.width),
            cell(across.y, self.min.z, rect.z, rect.depth),
        ]
    }

    /// How high polygon `polygon`'s floor is at `across`, by its nearest cell.
    ///
    /// For a point inside the polygon, the nearest cell is the cell there.
    pub(super) fn floor_in(&self, polygon: u32, across: Vec2) -> f32 {
        let [x, z] = self.cell_in(polygon, across);
        let cells = self.column(x, z).iter();
        let floor = cells
            .filter(|cell| cell.polygon == polygon)
            .map(|cell| cell.floor);
        self.height_of(
            floor
                .min()
                .expect("a polygon holds a cell in each of its columns"),
        )
    }

    /// How far `point` is from standing on a floor at `floor`.
    ///
    /// It's 0 from the floor up to the agent's height above it, else the way to that span.
    fn off_floor(&self, point: Vec3, floor: f32) -> f32 {
        if point.y < floor {
            floor - point.y
        } else if point.y > floor + self.height {
            point.y - floor - self.height
        } else {
            0.0
        }
    }

    /// The point of the mesh nearest `point`, within `reach`, and its polygon.
    ///
    /// The point is on the nearest cell, at its floor, nearest across its square. A point counts
    /// as on a floor from the floor up to the agent's height above it, like an agent's middle. So
    /// a point over a cell within that height is on the mesh where it is. Gives nothing for a
    /// point or reach that isn't a number, or with no cell within reach. Ties go to the first
    /// cell, by Z, then X, then floor.
    pub(super) fn nearest(&self, point: Vec3, reach: f32) -> Option<(u32, Vec3)> {
        self.nearest_counted(point, reach, &mut 0)
    }

    /// [`nearest`](Self::nearest), adding to `looked` each column and cell it looks at: a path's
    /// search counts them among its steps.
    pub(super) fn nearest_counted(
        &self,
        point: Vec3,
        reach: f32,
        looked: &mut u64,
    ) -> Option<(u32, Vec3)> {
        if !point.is_finite() || !(reach >= 0.0 && reach.is_finite()) {
            return None;
        }
        let size = self.cell_size;
        let range = |at: f32, min: f32, cells: u32| {
            let first = ((at - reach - min) / size).floor();
            let last = ((at + reach - min) / size).floor();
            let first = if first > 0.0 { first } else { 0.0 };
            let end = cells as f32 - 1.0;
            let last = if last < end { last } else { end };
            (first <= last).then_some((first as u32, last as u32))
        };
        let (x0, x1) = range(point.x, self.min.x, self.width)?;
        let (z0, z1) = range(point.z, self.min.z, self.depth)?;
        let mut best: Option<(f32, u32, Vec3)> = None;
        for z in z0..=z1 {
            for x in x0..=x1 {
                let low = self.corner([x, z]);
                let near_x = point.x.clamp(low.x, low.x + size);
                let near_z = point.z.clamp(low.y, low.y + size);
                let (dx, dz) = (point.x - near_x, point.z - near_z);
                let column = self.column(x, z);
                *looked = looked.saturating_add(1 + column.len() as u64);
                for cell in column {
                    let floor = self.height_of(cell.floor);
                    let dy = self.off_floor(point, floor);
                    let distance = dx * dx + dy * dy + dz * dz;
                    if distance <= reach * reach && best.is_none_or(|(least, ..)| distance < least)
                    {
                        let at = Vec3::new(near_x, floor, near_z);
                        best = Some((distance, cell.polygon, at));
                    }
                }
            }
        }
        best.map(|(_, polygon, at)| (polygon, at))
    }

    /// Like `self.nearest(point, self.height)`, with an O(1) fast path when `point` stands
    /// directly on a walkable cell (`distance == 0.0`).
    pub(super) fn snap(&self, point: Vec3) -> Option<(u32, Vec3)> {
        if !point.is_finite() || !(self.height >= 0.0 && self.height.is_finite()) {
            return None;
        }
        let size = self.cell_size;
        let half = size * 0.5;
        let eps = if half < self.height {
            half
        } else {
            self.height
        };
        if let (Some((x0, x1)), Some((z0, z1))) = (
            self.column_range(point.x, eps, self.min.x, self.width),
            self.column_range(point.z, eps, self.min.z, self.depth),
        ) {
            for z in z0..=z1 {
                for x in x0..=x1 {
                    let low = self.corner([x, z]);
                    let near_x = clamp_f32(point.x, low.x, low.x + size);
                    let near_z = clamp_f32(point.z, low.y, low.y + size);
                    if near_x != point.x || near_z != point.z {
                        continue;
                    }
                    for cell in self.column(x, z) {
                        let floor = self.height_of(cell.floor);
                        if self.off_floor(point, floor) == 0.0 {
                            return Some((cell.polygon, Vec3::new(near_x, floor, near_z)));
                        }
                    }
                }
            }
        }
        self.nearest(point, self.height)
    }

    /// The nearest point on the mesh whose floor is within `self.step_height` of `floor`, without
    /// a horizontal distance cap.
    ///
    /// Checks a local bounded window around `hint_reach` first, then falls back to an unbounded
    /// polygon scan with horizontal AABB pruning.
    pub(super) fn nearest_on_floor(
        &self,
        point: Vec3,
        floor: f32,
        hint_reach: f32,
    ) -> Option<(u32, Vec3)> {
        if !point.is_finite() || !floor.is_finite() || self.polygons.is_empty() {
            return None;
        }
        let size = self.cell_size;
        let cap = size * 4.0;
        let fast_reach = if hint_reach.is_finite() && hint_reach >= 0.0 {
            let padded = hint_reach + size;
            if padded < cap { padded } else { cap }
        } else {
            size
        };
        let mut best: Option<(f32, f32, u32, Vec3)> = None;
        if let (Some((x0, x1)), Some((z0, z1))) = (
            self.column_range(point.x, fast_reach, self.min.x, self.width),
            self.column_range(point.z, fast_reach, self.min.z, self.depth),
        ) {
            for z in z0..=z1 {
                for x in x0..=x1 {
                    let low = self.corner([x, z]);
                    let near_x = clamp_f32(point.x, low.x, low.x + size);
                    let near_z = clamp_f32(point.z, low.y, low.y + size);
                    let (dx, dz) = (point.x - near_x, point.z - near_z);
                    let h_sq = dx * dx + dz * dz;
                    for cell in self.column(x, z) {
                        let cell_floor = self.height_of(cell.floor);
                        let dy = (cell_floor - floor).abs();
                        if dy > self.step_height {
                            continue;
                        }
                        let better = best.is_none_or(|(best_h, best_dy, ..)| {
                            h_sq < best_h || (h_sq == best_h && dy < best_dy)
                        });
                        if better {
                            best = Some((
                                h_sq,
                                dy,
                                cell.polygon,
                                Vec3::new(near_x, cell_floor, near_z),
                            ));
                        }
                    }
                }
            }
            if let Some((best_h, _, polygon, at)) = best
                && best_h < fast_reach * fast_reach
            {
                return Some((polygon, at));
            }
        }
        for (poly_idx, poly) in self.polygons.iter().enumerate() {
            let min_x = self.min.x + poly.x as f32 * size;
            let max_x = self.min.x + (poly.x + poly.width) as f32 * size;
            let min_z = self.min.z + poly.z as f32 * size;
            let max_z = self.min.z + (poly.z + poly.depth) as f32 * size;
            let px = clamp_f32(point.x, min_x, max_x);
            let pz = clamp_f32(point.z, min_z, max_z);
            let (pdx, pdz) = (point.x - px, point.z - pz);
            let poly_h_sq = pdx * pdx + pdz * pdz;
            if best.is_some_and(|(best_h, ..)| poly_h_sq > best_h) {
                continue;
            }
            let poly_id = poly_idx as u32;
            for z in poly.z..poly.z + poly.depth {
                for x in poly.x..poly.x + poly.width {
                    let low = self.corner([x, z]);
                    let near_x = clamp_f32(point.x, low.x, low.x + size);
                    let near_z = clamp_f32(point.z, low.y, low.y + size);
                    let (dx, dz) = (point.x - near_x, point.z - near_z);
                    let h_sq = dx * dx + dz * dz;
                    if best.is_some_and(|(best_h, ..)| h_sq > best_h) {
                        continue;
                    }
                    for cell in self.column(x, z) {
                        if cell.polygon != poly_id {
                            continue;
                        }
                        let cell_floor = self.height_of(cell.floor);
                        let dy = (cell_floor - floor).abs();
                        if dy > self.step_height {
                            continue;
                        }
                        let better = best.is_none_or(|(best_h, best_dy, ..)| {
                            h_sq < best_h || (h_sq == best_h && dy < best_dy)
                        });
                        if better {
                            best = Some((h_sq, dy, poly_id, Vec3::new(near_x, cell_floor, near_z)));
                        }
                    }
                }
            }
        }
        best.map(|(_, _, polygon, at)| (polygon, at))
    }

    /// The point on the mesh nearest `point` across all polygons without a distance cap.
    ///
    /// Checks a local bounded window within `self.cell_size` first, then falls back to an
    /// unbounded polygon scan with horizontal AABB pruning using `h_sq + off_floor^2`.
    pub(super) fn nearest_unbounded(&self, point: Vec3) -> Option<(u32, Vec3)> {
        if !point.is_finite() || self.polygons.is_empty() {
            return None;
        }
        let size = self.cell_size;
        let mut best: Option<(f32, u32, Vec3)> = None;
        if let (Some((x0, x1)), Some((z0, z1))) = (
            self.column_range(point.x, size, self.min.x, self.width),
            self.column_range(point.z, size, self.min.z, self.depth),
        ) {
            for z in z0..=z1 {
                for x in x0..=x1 {
                    let low = self.corner([x, z]);
                    let near_x = clamp_f32(point.x, low.x, low.x + size);
                    let near_z = clamp_f32(point.z, low.y, low.y + size);
                    let (dx, dz) = (point.x - near_x, point.z - near_z);
                    let h_sq = dx * dx + dz * dz;
                    for cell in self.column(x, z) {
                        let cell_floor = self.height_of(cell.floor);
                        let dy = self.off_floor(point, cell_floor);
                        let dist_sq = h_sq + dy * dy;
                        if best.is_none_or(|(least, ..)| dist_sq < least) {
                            best = Some((
                                dist_sq,
                                cell.polygon,
                                Vec3::new(near_x, cell_floor, near_z),
                            ));
                        }
                    }
                }
            }
            if let Some((least, polygon, at)) = best
                && least < size * size
            {
                return Some((polygon, at));
            }
        }
        for (poly_idx, poly) in self.polygons.iter().enumerate() {
            let min_x = self.min.x + poly.x as f32 * size;
            let max_x = self.min.x + (poly.x + poly.width) as f32 * size;
            let min_z = self.min.z + poly.z as f32 * size;
            let max_z = self.min.z + (poly.z + poly.depth) as f32 * size;
            let px = clamp_f32(point.x, min_x, max_x);
            let pz = clamp_f32(point.z, min_z, max_z);
            let (pdx, pdz) = (point.x - px, point.z - pz);
            let poly_h_sq = pdx * pdx + pdz * pdz;
            if best.is_some_and(|(least, ..)| poly_h_sq > least) {
                continue;
            }
            let poly_id = poly_idx as u32;
            for z in poly.z..poly.z + poly.depth {
                for x in poly.x..poly.x + poly.width {
                    let low = self.corner([x, z]);
                    let near_x = clamp_f32(point.x, low.x, low.x + size);
                    let near_z = clamp_f32(point.z, low.y, low.y + size);
                    let (dx, dz) = (point.x - near_x, point.z - near_z);
                    let h_sq = dx * dx + dz * dz;
                    if best.is_some_and(|(least, ..)| h_sq > least) {
                        continue;
                    }
                    for cell in self.column(x, z) {
                        if cell.polygon != poly_id {
                            continue;
                        }
                        let cell_floor = self.height_of(cell.floor);
                        let dy = self.off_floor(point, cell_floor);
                        let dist_sq = h_sq + dy * dy;
                        if best.is_none_or(|(least, ..)| dist_sq < least) {
                            best = Some((dist_sq, poly_id, Vec3::new(near_x, cell_floor, near_z)));
                        }
                    }
                }
            }
        }
        best.map(|(_, polygon, at)| (polygon, at))
    }

    /// The columns `across` counts as over, in turn.
    ///
    /// They are its own column, then each column whose edge it's within a thousandth of a cell
    /// of, then each whose corner it is. A path along the navmesh's edge runs along an edge
    /// between cells, and an agent walking it strays over by rounding. Cells can meet only at a
    /// corner, as beside a wall's corner, and an agent pushed into it stands there.
    fn columns_near(&self, across: Vec2) -> impl Iterator<Item = [u32; 2]> + '_ {
        let slack = self.cell_size * 1e-3;
        let nudges = [
            Vec2::ZERO,
            Vec2::new(slack, 0.0),
            Vec2::new(-slack, 0.0),
            Vec2::new(0.0, slack),
            Vec2::new(0.0, -slack),
            Vec2::new(slack, slack),
            Vec2::new(-slack, slack),
            Vec2::new(slack, -slack),
            Vec2::new(-slack, -slack),
        ];
        nudges
            .into_iter()
            .filter_map(move |nudge| self.column_at(across + nudge))
    }

    /// The floor `point` stands on, in [`nearest`](Self::nearest)'s sense of standing.
    ///
    /// It's the nearest such floor in the first of its [`columns_near`](Self::columns_near) that
    /// holds one.
    pub(super) fn floor_under(&self, point: Vec3) -> Option<f32> {
        self.columns_near(Vec2::new(point.x, point.z))
            .find_map(|[x, z]| {
                let floors = self
                    .column(x, z)
                    .iter()
                    .map(|cell| self.height_of(cell.floor));
                let standing =
                    floors.filter(|&floor| self.off_floor(point, floor) <= self.step_height);
                standing.reduce(|a, b| {
                    if self.off_floor(point, b) < self.off_floor(point, a) {
                        b
                    } else {
                        a
                    }
                })
            })
    }

    /// The floor at `across` that an agent at height `from` steps onto.
    ///
    /// It's in the first of its [`columns_near`](Self::columns_near) that has one.
    pub(super) fn floor_near(&self, across: Vec2, from: f32) -> Option<f32> {
        self.columns_near(across)
            .find_map(|[x, z]| self.step_onto(x, z, from))
    }

    /// The nearest floor of column (`x`, `z`) within the agent's step height of height `from`.
    ///
    /// Gives none outside the heightfield.
    fn step_onto(&self, x: u32, z: u32, from: f32) -> Option<f32> {
        if x >= self.width || z >= self.depth {
            return None;
        }
        let floors = self
            .column(x, z)
            .iter()
            .map(|cell| self.height_of(cell.floor));
        floors
            .filter(|floor| (floor - from).abs() <= self.step_height)
            .reduce(|a, b| {
                if (b - from).abs() < (a - from).abs() {
                    b
                } else {
                    a
                }
            })
    }

    /// The cell of column (`x`, `z`) that an agent on floor `floor` steps onto, by its index in
    /// `cells`: the nearest within the agent's step height.
    ///
    /// Gives none outside the heightfield.
    pub(super) fn cell_onto(&self, x: u32, z: u32, floor: u16) -> Option<u32> {
        if x >= self.width || z >= self.depth {
            return None;
        }
        let first = self.columns[(z * self.width + x) as usize];
        let from = self.height_of(floor);
        let mut best: Option<(f32, u32)> = None;
        for (at, cell) in self.column(x, z).iter().enumerate() {
            let apart = (self.height_of(cell.floor) - from).abs();
            if apart <= self.step_height && best.is_none_or(|(least, _)| apart < least) {
                best = Some((apart, first + at as u32));
            }
        }
        best.map(|(_, cell)| cell)
    }

    /// The cell `point` stands on, by its index in `cells`, and its column.
    ///
    /// Standing is [`nearest`](Self::nearest)'s sense of it, within the step height. Of several
    /// floors, it's the nearest. The cell is in the first of the point's
    /// [`columns_near`](Self::columns_near) that holds one, so a point on a cell's edge, as
    /// [`nearest`](Self::nearest) snaps to, finds that cell.
    pub(super) fn cell_at(&self, point: Vec3) -> Option<(u32, [u32; 2])> {
        self.columns_near(Vec2::new(point.x, point.z))
            .find_map(|[x, z]| {
                let first = self.columns[(z * self.width + x) as usize];
                let mut best: Option<(f32, u32)> = None;
                for (at, cell) in self.column(x, z).iter().enumerate() {
                    let off = self.off_floor(point, self.height_of(cell.floor));
                    if off <= self.step_height && best.is_none_or(|(least, _)| off < least) {
                        best = Some((off, first + at as u32));
                    }
                }
                best.map(|(_, cell)| (cell, [x, z]))
            })
    }

    /// Whether `point` stands on a floor at height `floor`.
    ///
    /// Standing is [`nearest`](Self::nearest)'s sense of it, within the agent's step height. An
    /// agent stands on its corner's floor, not on another floor over or under it.
    pub(super) fn stands(&self, point: Vec3, floor: f32) -> bool {
        self.off_floor(point, floor) <= self.step_height
    }

    /// Whether the straight way across from `from` to `to` stays on the mesh and comes to `to`'s
    /// floor.
    ///
    /// - The way starts standing on the floor at height `floor`.
    /// - Each column it crosses, in Amanatides and Woo's grid traversal order ("A Fast Voxel
    ///   Traversal Algorithm for Ray Tracing", 1987), must hold a floor within the agent's step
    ///   height of the last.
    /// - Both columns beside a corner it passes through count, so it cuts no corner of what isn't
    ///   walkable.
    /// - It must end on a floor within the step height of `to`'s height, so a corner on a floor
    ///   over or under isn't in sight.
    /// - It stops a thousandth short of `to`, so a path's corner on a cell's edge counts as in the
    ///   cell the way comes from.
    ///
    /// Erosion keeps such a way the agent's radius from walls and edges.
    pub(super) fn in_sight(&self, from: Vec2, floor: f32, to: Vec3) -> bool {
        let goal = to.y;
        let to = Vec2::new(to.x, to.z);
        let to = to - (to - from) * 1e-3;
        let (Some([mut x, mut z]), Some(end)) = (self.column_at(from), self.column_at(to)) else {
            return false;
        };
        let way = to - from;
        let size = self.cell_size;
        // Per axis: the step to the next column, the share of the way to its first edge, and
        // the share between edges.
        let axis = |at: f32, min: f32, cell: u32, way: f32| {
            if way > 0.0 {
                let edge = min + (cell + 1) as f32 * size;
                (1i64, (edge - at) / way, size / way)
            } else if way < 0.0 {
                let edge = min + cell as f32 * size;
                (-1, (edge - at) / way, -size / way)
            } else {
                (0, f32::INFINITY, f32::INFINITY)
            }
        };
        let (step_x, mut next_x, delta_x) = axis(from.x, self.min.x, x, way.x);
        let (step_z, mut next_z, delta_z) = axis(from.y, self.min.z, z, way.y);
        let moved = |at: u32, step: i64| (i64::from(at) + step) as u32;
        let mut floor = floor;
        // Each step crosses an edge. The way crosses no more than the columns between its ends.
        let steps = i64::from(end[0].abs_diff(x)) + i64::from(end[1].abs_diff(z));
        for _ in 0..=steps * 2 {
            if [x, z] == end {
                return (floor - goal).abs() <= self.step_height;
            }
            if next_x == next_z {
                // Through a corner: check the columns on both sides of it, then go to the one
                // across.
                let sides = [(moved(x, step_x), z), (x, moved(z, step_z))];
                if sides
                    .iter()
                    .any(|&(x, z)| self.step_onto(x, z, floor).is_none())
                {
                    return false;
                }
                (x, z) = (moved(x, step_x), moved(z, step_z));
                next_x += delta_x;
                next_z += delta_z;
            } else if next_x < next_z {
                x = moved(x, step_x);
                next_x += delta_x;
            } else {
                z = moved(z, step_z);
                next_z += delta_z;
            }
            match self.step_onto(x, z, floor) {
                Some(onto) => floor = onto,
                None => return false,
            }
        }
        false
    }

    /// The nearest floor and polygon of column (`x`, `z`) within the agent's step height of `from`.
    ///
    /// Gives none outside the heightfield.
    fn step_cell(&self, x: u32, z: u32, from: f32) -> Option<(u32, f32)> {
        if x >= self.width || z >= self.depth {
            return None;
        }
        let mut best: Option<(f32, u32, f32)> = None;
        for cell in self.column(x, z) {
            let floor = self.height_of(cell.floor);
            let apart = (floor - from).abs();
            if apart <= self.step_height && best.is_none_or(|(least, ..)| apart < least) {
                best = Some((apart, cell.polygon, floor));
            }
        }
        best.map(|(_, polygon, floor)| (polygon, floor))
    }

    /// Advances `state` to grid cell `target`, verifying walkability, step height, and portal
    /// connectivity (bridging diagonal corner crossings via a walkable cardinal neighbor), and
    /// appends traversed polygons into `buf[..*len]`.
    pub(super) fn step_corridor_to(
        &self,
        target: [u32; 2],
        state: &mut CorridorWalk,
        buf: &mut [u32],
        len: &mut usize,
    ) -> bool {
        if target == state.cell {
            return true;
        }
        let Some((next_poly, next_floor)) = self.step_cell(target[0], target[1], state.floor)
        else {
            return false;
        };
        let dx = state.cell[0].abs_diff(target[0]);
        let dz = state.cell[1].abs_diff(target[1]);
        if dx + dz == 1 {
            if next_poly != state.poly {
                if self.portal_between(state.poly, next_poly).is_none() {
                    return false;
                }
                if !push_poly(buf, len, next_poly) {
                    return false;
                }
            }
            state.cell = target;
            state.poly = next_poly;
            state.floor = next_floor;
            return true;
        }
        if dx == 1 && dz == 1 {
            let candidates = [[target[0], state.cell[1]], [state.cell[0], target[1]]];
            for [bx, bz] in candidates {
                let Some((mid_poly, mid_floor)) = self.step_cell(bx, bz, state.floor) else {
                    continue;
                };
                if (next_floor - mid_floor).abs() > self.step_height {
                    continue;
                }
                let ok_first =
                    mid_poly == state.poly || self.portal_between(state.poly, mid_poly).is_some();
                let ok_second =
                    mid_poly == next_poly || self.portal_between(mid_poly, next_poly).is_some();
                if ok_first && ok_second {
                    let saved_len = *len;
                    if !push_poly(buf, len, mid_poly) || !push_poly(buf, len, next_poly) {
                        *len = saved_len;
                        return false;
                    }
                    state.cell = target;
                    state.poly = next_poly;
                    state.floor = next_floor;
                    return true;
                }
            }
        }
        false
    }

    /// Walks the straight segment from `from` to `to` by deterministic grid DDA, verifying every
    /// crossed cell and portal transition and collecting polygons into `buf[..*len]`.
    pub(super) fn walk_corridor_segment(
        &self,
        from: Vec3,
        to: Vec3,
        state: &mut CorridorWalk,
        buf: &mut [u32],
        len: &mut usize,
    ) -> bool {
        let size = self.cell_size;
        if !(size > 0.0 && size.is_finite() && from.is_finite() && to.is_finite()) {
            return false;
        }
        let u0 = (from.x - self.min.x) / size;
        let v0 = (from.z - self.min.z) / size;
        let u1 = (to.x - self.min.x) / size;
        let v1 = (to.z - self.min.z) / size;
        let du = u1 - u0;
        let dv = v1 - v0;
        let dist_sq = du * du + dv * dv;
        if dist_sq <= 1e-8 {
            return (state.floor - to.y).abs() <= self.step_height;
        }
        let near_int = |x: f32| {
            let rounded = (x + 0.5).floor();
            ((x - rounded).abs() <= 1e-4).then_some(rounded)
        };
        // Horizontal segment running along a grid line (common between funnel corners hugging a wall).
        if dv.abs() <= 1e-4
            && let (Some(iz0), Some(iz1)) = (near_int(v0), near_int(v1))
            && iz0 == iz1
            && iz0 >= 0.0
            && iz0 <= self.depth as f32
        {
            let iz = iz0 as u32;
            let lo_row = iz.checked_sub(1).filter(|&r| r < self.depth);
            let hi_row = (iz < self.depth).then_some(iz);
            let span = du.abs();
            let nudge = if 1e-3 < span * 0.25 {
                1e-3
            } else {
                span * 0.25
            };
            let (u_start, u_end) = if du > 0.0 {
                (u0 + nudge, u1 - nudge)
            } else {
                (u0 - nudge, u1 + nudge)
            };
            if !(u_start >= 0.0
                && u_start < self.width as f32
                && u_end >= 0.0
                && u_end < self.width as f32)
            {
                return false;
            }
            let x_start = u_start.floor() as u32;
            let x_end = u_end.floor() as u32;
            let step: i64 = if x_end >= x_start { 1 } else { -1 };
            let mut x = x_start;
            loop {
                let rows = if Some(state.cell[1]) == hi_row {
                    [hi_row, lo_row]
                } else {
                    [lo_row, hi_row]
                };
                let stepped = rows
                    .into_iter()
                    .flatten()
                    .any(|row| self.step_corridor_to([x, row], state, buf, len));
                if !stepped {
                    return false;
                }
                if x == x_end {
                    return (state.floor - to.y).abs() <= self.step_height;
                }
                x = (i64::from(x) + step) as u32;
            }
        }
        // Vertical segment running along a grid line.
        if du.abs() <= 1e-4
            && let (Some(ix0), Some(ix1)) = (near_int(u0), near_int(u1))
            && ix0 == ix1
            && ix0 >= 0.0
            && ix0 <= self.width as f32
        {
            let ix = ix0 as u32;
            let lo_col = ix.checked_sub(1).filter(|&c| c < self.width);
            let hi_col = (ix < self.width).then_some(ix);
            let span = dv.abs();
            let nudge = if 1e-3 < span * 0.25 {
                1e-3
            } else {
                span * 0.25
            };
            let (v_start, v_end) = if dv > 0.0 {
                (v0 + nudge, v1 - nudge)
            } else {
                (v0 - nudge, v1 + nudge)
            };
            if !(v_start >= 0.0
                && v_start < self.depth as f32
                && v_end >= 0.0
                && v_end < self.depth as f32)
            {
                return false;
            }
            let z_start = v_start.floor() as u32;
            let z_end = v_end.floor() as u32;
            let step: i64 = if z_end >= z_start { 1 } else { -1 };
            let mut z = z_start;
            loop {
                let cols = if Some(state.cell[0]) == hi_col {
                    [hi_col, lo_col]
                } else {
                    [lo_col, hi_col]
                };
                let stepped = cols
                    .into_iter()
                    .flatten()
                    .any(|col| self.step_corridor_to([col, z], state, buf, len));
                if !stepped {
                    return false;
                }
                if z == z_end {
                    return (state.floor - to.y).abs() <= self.step_height;
                }
                z = (i64::from(z) + step) as u32;
            }
        }
        // General segment: nudge endpoints slightly inward so funnel corners land inside walkable
        // interior cells, then traverse by Amanatides & Woo grid DDA.
        let dist = dist_sq.sqrt();
        let nudge = if 1e-3 < dist * 0.25 {
            1e-3
        } else {
            dist * 0.25
        };
        let sx = u0 + (du / dist) * nudge;
        let sz = v0 + (dv / dist) * nudge;
        let ex = u1 - (du / dist) * nudge;
        let ez = v1 - (dv / dist) * nudge;
        let inside = |at: f32, limit: u32| at >= 0.0 && at < limit as f32;
        if !(inside(sx, self.width)
            && inside(sz, self.depth)
            && inside(ex, self.width)
            && inside(ez, self.depth))
        {
            return false;
        }
        let mut x = sx.floor() as u32;
        let mut z = sz.floor() as u32;
        let end = [ex.floor() as u32, ez.floor() as u32];
        if !self.step_corridor_to([x, z], state, buf, len) {
            return false;
        }
        let way_x = ex - sx;
        let way_z = ez - sz;
        let axis = |at: f32, cell: u32, way: f32| {
            if way > 0.0 {
                (1i64, ((cell + 1) as f32 - at) / way, 1.0 / way)
            } else if way < 0.0 {
                (-1i64, (cell as f32 - at) / way, -1.0 / way)
            } else {
                (0i64, f32::INFINITY, f32::INFINITY)
            }
        };
        let (step_x, mut next_x, delta_x) = axis(sx, x, way_x);
        let (step_z, mut next_z, delta_z) = axis(sz, z, way_z);
        let moved = |at: u32, step: i64| -> Option<u32> {
            let next = i64::from(at) + step;
            (next >= 0).then_some(next as u32)
        };
        let max_steps = i64::from(end[0].abs_diff(x)) + i64::from(end[1].abs_diff(z));
        for _ in 0..=max_steps * 2 {
            if [x, z] == end {
                return (state.floor - to.y).abs() <= self.step_height;
            }
            let can_x = step_x != 0 && x != end[0];
            let can_z = step_z != 0 && z != end[1];
            let ax = next_x.abs();
            let az = next_z.abs();
            let mag = if ax > az { ax } else { az };
            let scale = if mag > 1.0 { mag } else { 1.0 };
            let is_tie = can_x
                && can_z
                && next_x.is_finite()
                && next_z.is_finite()
                && (next_x - next_z).abs() <= 1e-4 * scale;
            if is_tie {
                let (Some(nx), Some(nz)) = (moved(x, step_x), moved(z, step_z)) else {
                    return false;
                };
                x = nx;
                z = nz;
                next_x += delta_x;
                next_z += delta_z;
            } else if can_x && (!can_z || next_x < next_z) {
                let Some(nx) = moved(x, step_x) else {
                    return false;
                };
                x = nx;
                next_x += delta_x;
            } else if can_z {
                let Some(nz) = moved(z, step_z) else {
                    return false;
                };
                z = nz;
                next_z += delta_z;
            } else {
                break;
            }
            if !self.step_corridor_to([x, z], state, buf, len) {
                return false;
            }
        }
        false
    }
}
