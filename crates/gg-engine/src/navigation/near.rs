//! A grid of the agents' places, so each finds its nearest neighbors among the cells round it.
//!
//! The grid is filled each tick, in time linear in the crowd. An agent looks over the cells in
//! rings round its own, until every agent left is farther than its nearest found, or than any
//! neighbor can reach. So a crowd of thousands costs each agent its neighborhood, not the crowd.

use gg_core::math::Vec2;
use std::cmp::Ordering;

/// At most how many cells the grid has for each agent: cells grow wider past it, so a spread
/// crowd costs no more than a packed one.
const CELLS_PER_AGENT: f32 = 4.0;

/// The agents' places, bucketed in square cells.
///
/// It's kept between ticks, so filling it allocates nothing once it has room.
#[derive(Default)]
pub(super) struct Grid {
    /// The lowest corner of the cells, across.
    min: Vec2,
    /// The cells' width, in units.
    pub(super) size: f32,
    /// Cells along X and along Z.
    width: u32,
    depth: u32,
    /// Where each cell's agents start in `agents`, plus where the last ends.
    starts: Vec<u32>,
    /// Where the next of each cell's agents goes, as it fills.
    ends: Vec<u32>,
    /// Places among the agents, cell by cell, each cell's in order.
    agents: Vec<u32>,
    /// Each agent's cell, or `u32::MAX` for one not at a finite place.
    cells: Vec<u32>,
}

impl Grid {
    /// Fills the grid with `count` agents, agent `i` at `at(i)`, in cells at least `size` wide.
    ///
    /// Cells grow wider than `size` so there are at most [`CELLS_PER_AGENT`] for each agent. An
    /// agent not at a finite place is in no cell.
    pub(super) fn fill(&mut self, count: usize, at: impl Fn(usize) -> Vec2, size: f32) {
        let mut low = Vec2::splat(f32::INFINITY);
        let mut high = Vec2::splat(f32::NEG_INFINITY);
        for i in 0..count {
            let at = at(i);
            if at.is_finite() {
                // Compared, because `min` and `max`'s zeros' signs are the platform's.
                low = Vec2::new(least(low.x, at.x), least(low.y, at.y));
                high = Vec2::new(most(high.x, at.x), most(high.y, at.y));
            }
        }
        self.cells.clear();
        self.agents.clear();
        self.starts.clear();
        self.ends.clear();
        if low.x.partial_cmp(&high.x).is_none_or(Ordering::is_gt) {
            (self.width, self.depth, self.size) = (0, 0, 1.0);
            self.starts.push(0);
            self.cells.resize(count, u32::MAX);
            return;
        }
        let spread = high - low;
        let most = CELLS_PER_AGENT * count as f32 + 16.0;
        let mut size = if size > 0.0 && size.is_finite() {
            size
        } else {
            1.0
        };
        let cells = |size: f32| (spread.x / size + 1.0) * (spread.y / size + 1.0);
        // Each doubling quarters the cells, so even a spread of 10^38 fits in some 128.
        while cells(size).partial_cmp(&most).is_none_or(Ordering::is_gt) {
            size *= 2.0;
        }
        self.min = low;
        self.size = size;
        self.width = (spread.x / size) as u32 + 1;
        self.depth = (spread.y / size) as u32 + 1;
        let total = (self.width * self.depth) as usize;
        // Room for the most cells there can be, so a crowd moving about allocates nothing.
        self.starts.reserve(most as usize + 2);
        self.ends.reserve(most as usize + 2);
        self.starts.resize(total + 1, 0);
        for i in 0..count {
            let cell = self.cell_of(at(i)).unwrap_or(u32::MAX);
            self.cells.push(cell);
            if cell != u32::MAX {
                self.starts[cell as usize + 1] += 1;
            }
        }
        for cell in 0..total {
            self.starts[cell + 1] += self.starts[cell];
        }
        self.ends.extend_from_slice(&self.starts[..total]);
        self.agents.resize(self.starts[total] as usize, 0);
        for (i, &cell) in self.cells.iter().enumerate() {
            if cell != u32::MAX {
                let end = &mut self.ends[cell as usize];
                self.agents[*end as usize] = i as u32;
                *end += 1;
            }
        }
    }

    /// The cell `at` is in, by its index, if it's finite and in the grid.
    fn cell_of(&self, at: Vec2) -> Option<u32> {
        let x = ((at.x - self.min.x) / self.size).floor();
        let z = ((at.y - self.min.y) / self.size).floor();
        let inside = |at: f32, cells: u32| at >= 0.0 && at < cells as f32;
        (inside(x, self.width) && inside(z, self.depth)).then(|| z as u32 * self.width + x as u32)
    }

    /// Gives `each` the agents in the cells `ring` cells round agent `i`'s (its own, for 0), and
    /// gives whether any such cell is in the grid. An agent in no cell has no ring.
    ///
    /// Every agent in a cell past ring `ring` is at least `ring` cells' width from agent `i`.
    pub(super) fn ring(&self, i: usize, ring: u32, mut each: impl FnMut(usize)) -> bool {
        let Some(&cell) = self.cells.get(i).filter(|&&cell| cell != u32::MAX) else {
            return false;
        };
        let (x, z) = (i64::from(cell % self.width), i64::from(cell / self.width));
        let ring = i64::from(ring);
        let (width, depth) = (i64::from(self.width), i64::from(self.depth));
        let mut any = false;
        for dz in -ring..=ring {
            let z = z + dz;
            if z < 0 || z >= depth {
                continue;
            }
            // Inside the ring, only its left and right cells.
            let step = if dz.abs() == ring {
                1
            } else {
                (2 * ring).max(1)
            };
            let mut dx = -ring;
            while dx <= ring {
                let x = x + dx;
                if x >= 0 && x < width {
                    any = true;
                    let cell = (z * width + x) as usize;
                    let range = self.starts[cell] as usize..self.starts[cell + 1] as usize;
                    for &agent in &self.agents[range] {
                        each(agent as usize);
                    }
                }
                dx += step;
            }
        }
        any
    }
}

/// The lesser of `a` and `b`, compared, because `f32::min`'s zeros' signs are the platform's.
fn least(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// The greater of `a` and `b`, compared, like [`least`].
fn most(a: f32, b: f32) -> f32 {
    if b > a { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every agent comes once, in the ring of its cell's distance from the asker's.
    #[test]
    fn rings_cover_every_agent_once() {
        let places: Vec<Vec2> = (0..200)
            .map(|i| {
                let i = i as f32;
                Vec2::new((i * 7.3) % 23.0 - 4.0, (i * 3.1) % 17.0 + 2.0)
            })
            .chain([Vec2::NAN, Vec2::new(f32::INFINITY, 0.0)])
            .collect();
        let mut grid = Grid::default();
        grid.fill(places.len(), |i| places[i], 1.5);
        assert!(grid.width * grid.depth <= (CELLS_PER_AGENT * places.len() as f32) as u32 + 16);
        for asker in [0, 57, 199] {
            let mut seen = vec![0; places.len()];
            let mut ring = 0;
            while grid.ring(asker, ring, |agent| {
                seen[agent] += 1;
                let apart = places[agent].distance(places[asker]);
                assert!(apart >= ring.saturating_sub(1) as f32 * grid.size);
            }) {
                ring += 1;
            }
            assert!(seen[..200].iter().all(|&times| times == 1), "{asker}");
            assert_eq!(seen[200..], [0, 0], "not at a finite place");
        }
        assert!(!grid.ring(200, 0, |_| {}), "in no cell");
    }
}
