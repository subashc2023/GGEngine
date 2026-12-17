//! Path searches in two tiers: over regions for a corridor, then over the corridor's tiles for the
//! path, written as runs of steps one way.
//!
//! Costs are whole numbers: 10 a step along an edge and 14 a diagonal step. Every tie breaks by a
//! number that follows from the grid and the request alone, so a search finds the same path on
//! every peer, thread and platform, however many chunks were kept made.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use super::grid::{BLOCKED, Source};
use super::regions::{NONE, RegionKey, Regions};
use crate::tile_world::{AREA, ChunkKey, SIDE, chunk_of};

/// A step's cost along an edge, and diagonally.
pub(crate) const STRAIGHT: u32 = 10;
pub(crate) const DIAGONAL: u32 = 14;

/// The most regions a corridor's search closes: past it, the goal is out of reach.
const REGIONS_MOST: usize = 16_384;

/// The most tiles a path's search closes.
const TILES_MOST: u32 = 262_144;

/// The tiles a path's search closes before it settles for the path to the closed tile nearest the
/// goal, if that isn't the start. The walker walks it and searches on from its end, as it does
/// past [`RUNS_MOST`] runs. So a trip across a colony costs a tick a part of its search, not all.
const TILES_A_SEARCH: u32 = 4_096;

/// The most runs a walker keeps of a path: it searches again from where they end.
pub(crate) const RUNS_MOST: usize = 64;

/// Each direction's step, as a column and row: east, south-east, south, south-west, west,
/// north-west, north and north-east. Rows go down, so south is +1.
pub(crate) const STEPS: [[i64; 2]; 8] = [
    [1, 0],
    [1, 1],
    [0, 1],
    [-1, 1],
    [-1, 0],
    [-1, -1],
    [0, -1],
    [1, -1],
];

/// The weights on the searches' estimates, in quarters: 6 is 1.5 times the octile distance.
///
/// A weighted estimate finds a path at most that many times the best, and closes far fewer nodes
/// between rooms, where doors make the octile distance fall short. Regions' anchors stand in for
/// their tiles, so their corridor is rough anyway; tiles' paths stay within a quarter of the best
/// over their corridor.
const REGION_WEIGHT: u64 = 6;
const TILE_WEIGHT: u64 = 5;

/// `distance` times `weight` quarters.
fn weighted(distance: u32, weight: u64) -> u32 {
    (u64::from(distance) * weight / 4).min(u64::from(u32::MAX / 2)) as u32
}

/// A run of steps: `count` steps toward direction `dir`, in one word.
pub(crate) fn run(dir: u8, count: u32) -> u32 {
    count << 3 | u32::from(dir)
}

/// A run's direction and count.
pub(crate) fn unrun(run: u32) -> (u8, u32) {
    ((run & 7) as u8, run >> 3)
}

/// The octile distance between two tiles, in step costs.
pub(crate) fn octile(a: [i64; 2], b: [i64; 2]) -> u32 {
    let [dx, dy] = [a[0].abs_diff(b[0]), a[1].abs_diff(b[1])];
    let (long, short) = (dx.max(dy), dx.min(dy));
    let cost = (long - short)
        .saturating_mul(u64::from(STRAIGHT))
        .saturating_add(short.saturating_mul(u64::from(DIAGONAL)));
    cost.min(u64::from(u32::MAX / 2)) as u32
}

/// Whether a walker on `tile` is at `goal`: on it, or with `touch`, beside it along an edge.
pub(crate) fn at_goal(tile: [i64; 2], goal: [i64; 2], touch: bool) -> bool {
    let dx = tile[0].abs_diff(goal[0]);
    let dy = tile[1].abs_diff(goal[1]);
    let off = dx.saturating_add(dy);
    off == 0 || (touch && off == 1)
}

/// Whether the step from `from` toward `dir` lands on a walkable tile without cutting a corner:
/// a diagonal step needs both tiles beside it walkable.
pub(crate) fn steps(from: [i64; 2], dir: u8, class: impl Fn([i64; 2]) -> u8) -> bool {
    let [dx, dy] = STEPS[usize::from(dir)];
    let [tx, ty] = [from[0].saturating_add(dx), from[1].saturating_add(dy)];
    if class([tx, ty]) == BLOCKED {
        return false;
    }
    dx == 0 || dy == 0 || { class([tx, from[1]]) != BLOCKED && class([from[0], ty]) != BLOCKED }
}

/// Regions a corridor's search reaches before its memory grows.
const HIGH_ROOM: usize = 2048;

impl Default for High {
    fn default() -> Self {
        Self {
            nodes: Vec::with_capacity(HIGH_ROOM),
            at: HashMap::with_capacity(HIGH_ROOM),
            open: BinaryHeap::with_capacity(HIGH_ROOM),
            near: Vec::with_capacity(64),
            starts: Vec::with_capacity(8),
            goals: Vec::with_capacity(8),
            closed: 0,
        }
    }
}

/// What a corridor's search keeps between searches, for its memory.
pub(crate) struct High {
    nodes: Vec<HighNode>,
    /// Each region's node. Looked up, never iterated.
    at: HashMap<RegionKey, u32>,
    open: BinaryHeap<Reverse<(u32, u32, u32)>>,
    near: Vec<RegionKey>,
    starts: Vec<RegionKey>,
    goals: Vec<RegionKey>,
    /// Regions closed by the searches since it was made, for probes.
    pub(crate) closed: u64,
}

struct HighNode {
    key: RegionKey,
    /// Where it's measured from: its anchor, or the walker's tile for a start.
    at: [i64; 2],
    cost: u32,
    from: u32,
    closed: bool,
}

/// The regions of `tile` and the walkable tiles beside it along an edge, each once, onto `out`:
/// the tile's own if walkable, and the others' if `beside` is.
fn regions_round(
    regions: &mut Regions,
    source: &Source<'_>,
    tile: [i64; 2],
    beside: bool,
    out: &mut Vec<RegionKey>,
) {
    out.clear();
    out.extend(regions.region_of(tile, source));
    if !beside {
        return;
    }
    for [dx, dy] in [STEPS[0], STEPS[2], STEPS[4], STEPS[6]] {
        let (Some(x), Some(y)) = (tile[0].checked_add(dx), tile[1].checked_add(dy)) else {
            continue;
        };
        let next = [x, y];
        if let Some(found) = regions.region_of(next, source)
            && !out.contains(&found)
        {
            out.push(found);
        }
    }
}

impl High {
    /// Finds the regions a path from `from` to `to` crosses, start first, onto `corridor`, and
    /// returns whether it found one. With `touch`, a region beside `to` along an edge ends it too.
    ///
    /// It's A* over regions: a step between two regions whose tiles touch costs the octile distance
    /// between their anchors, and the estimate is 1.5 times the octile distance to `to`. A walker standing on
    /// a blocked tile, as a wall built under it, starts from the regions beside it. It makes the
    /// chunks it reaches from `source`. Ties go to the region found first.
    pub(crate) fn corridor(
        &mut self,
        regions: &mut Regions,
        source: &Source<'_>,
        [from, to]: [[i64; 2]; 2],
        touch: bool,
        corridor: &mut Vec<RegionKey>,
    ) -> bool {
        corridor.clear();
        let own = regions.region_of(from, source).is_some();
        regions_round(regions, source, from, !own, &mut self.starts);
        regions_round(regions, source, to, touch, &mut self.goals);
        if self.starts.is_empty() || self.goals.is_empty() {
            return false;
        }
        self.nodes.clear();
        self.at.clear();
        self.open.clear();
        for &key in &self.starts {
            let index = self.nodes.len() as u32;
            let estimate = weighted(octile(from, to), REGION_WEIGHT);
            self.nodes.push(HighNode {
                key,
                at: from,
                cost: 0,
                from: u32::MAX,
                closed: false,
            });
            self.at.insert(key, index);
            self.open.push(Reverse((estimate, estimate, index)));
        }
        let mut closed = 0usize;
        while let Some(Reverse((_, _, index))) = self.open.pop() {
            let node = &mut self.nodes[index as usize];
            if node.closed {
                continue;
            }
            node.closed = true;
            let (key, at, cost) = (node.key, node.at, node.cost);
            if self.goals.contains(&key) {
                let mut index = index;
                while index != u32::MAX {
                    let node = &self.nodes[index as usize];
                    corridor.push(node.key);
                    index = node.from;
                }
                corridor.reverse();
                return true;
            }
            closed += 1;
            self.closed += 1;
            if closed > REGIONS_MOST {
                return false;
            }
            regions.neighbors(key, source, &mut self.near);
            for &next in &self.near {
                let anchor = regions.anchor(next);
                let reached = cost.saturating_add(octile(at, anchor));
                let estimate = weighted(octile(anchor, to), REGION_WEIGHT);
                let found = match self.at.get(&next) {
                    Some(&found) => {
                        let node = &mut self.nodes[found as usize];
                        if node.closed || node.cost <= reached {
                            continue;
                        }
                        (node.cost, node.from) = (reached, index);
                        found
                    }
                    None => {
                        let found = self.nodes.len() as u32;
                        self.nodes.push(HighNode {
                            key: next,
                            at: anchor,
                            cost: reached,
                            from: index,
                            closed: false,
                        });
                        self.at.insert(next, found);
                        found
                    }
                };
                let total = reached.saturating_add(estimate);
                self.open.push(Reverse((total, estimate, found)));
            }
        }
        false
    }

    /// The bytes it holds.
    pub(crate) fn bytes(&self) -> usize {
        self.nodes.capacity() * size_of::<HighNode>()
            + self.at.capacity() * (size_of::<(RegionKey, u32)>() + 1)
            + self.open.capacity() * 12
    }
}

/// A chunk of a tile search's memory: each tile's cost, step in and search stamp.
struct Block {
    key: ChunkKey,
    /// The chunk's slot in the regions.
    slot: u32,
    /// The corridor's regions in it.
    allowed: Vec<u16>,
    /// The blocks of the chunks round it and its own, row by row from the north-west, or
    /// [`NO_BLOCK`].
    around: [u32; 9],
    cost: Box<[u32; AREA]>,
    /// The step that reached each tile, its top bit set once closed.
    step: Box<[u8; AREA]>,
    stamp: Box<[u32; AREA]>,
}

impl Block {
    fn new() -> Self {
        Self {
            key: [0; 2],
            slot: 0,
            allowed: Vec::with_capacity(16),
            around: [NO_BLOCK; 9],
            cost: Box::new([0; AREA]),
            step: Box::new([0; AREA]),
            stamp: Box::new([0; AREA]),
        }
    }
}

/// Blocks a tile search starts with, 9 KB each: enough for a corridor across 8 chunks before
/// its memory grows.
const BLOCKS_ROOM: usize = 8;

/// What a tile search keeps between searches, for its memory: one per thread.
pub(crate) struct Low {
    /// Which search this is: a tile's memory counts only under its stamp.
    stamp: u32,
    blocks: Vec<Block>,
    used: usize,
    /// The blocks' chunks and blocks, sorted.
    keys: Vec<(ChunkKey, u32)>,
    open: BinaryHeap<Reverse<(u32, u32, u32)>>,
    /// Tiles closed by the searches since it was made, for probes.
    pub(crate) closed: u64,
}

/// A step's closed mark, in [`Block::step`].
const CLOSED: u8 = 0x80;

/// No block: the search doesn't reach the chunk.
const NO_BLOCK: u32 = u32::MAX;

impl Default for Low {
    fn default() -> Self {
        Self {
            stamp: 0,
            blocks: (0..BLOCKS_ROOM).map(|_| Block::new()).collect(),
            used: 0,
            keys: Vec::with_capacity(4 * BLOCKS_ROOM),
            open: BinaryHeap::with_capacity(4096),
            closed: 0,
        }
    }
}

impl Low {
    /// The block of chunk `key`, if this search has one.
    fn block(&self, key: ChunkKey) -> Option<u32> {
        let found = self.blocks[..self.used].iter().position(|b| b.key == key);
        found.map(|at| at as u32)
    }

    /// A block for chunk `key`, in slot `slot` of the regions, for this search.
    fn take(&mut self, key: ChunkKey, slot: u32) -> u32 {
        let last = self.used.checked_sub(1);
        if let Some(last) = last.filter(|&last| self.blocks[last].key == key) {
            return last as u32;
        }
        if let Some(found) = self.block(key) {
            return found;
        }
        if self.used == self.blocks.len() {
            self.blocks.push(Block::new());
        }
        let block = &mut self.blocks[self.used];
        (block.key, block.slot) = (key, slot);
        block.allowed.clear();
        self.used += 1;
        self.used as u32 - 1
    }

    /// Fills each block's [`around`](Block::around).
    fn link(&mut self) {
        self.keys.clear();
        let blocks = self.blocks[..self.used].iter().map(|block| block.key);
        self.keys.extend(blocks.zip(0..));
        self.keys.sort_unstable();
        for block in &mut self.blocks[..self.used] {
            let [x, y] = block.key;
            for (near, found) in (0..).zip(&mut block.around) {
                let [dx, dy] = [near % 3 - 1, near / 3 - 1];
                *found = match (x.checked_add(dx), y.checked_add(dy)) {
                    (Some(x), Some(y)) => match self.keys.binary_search_by_key(&[x, y], |k| k.0) {
                        Ok(at) => self.keys[at].1,
                        Err(_) => NO_BLOCK,
                    },
                    _ => NO_BLOCK,
                };
            }
        }
    }

    /// Finds a path from `from` to `to` over the tiles of `corridor`'s regions, and writes it onto
    /// `runs` as runs of steps, the last first, at most [`RUNS_MOST`] of the path's first. Returns
    /// whether it found one.
    ///
    /// It's A* over tiles, 8 ways, with no corner cut: the estimate is 1.25 times the octile
    /// distance, and ties go to the lower estimate, then to the tile whose chunk the corridor
    /// reaches first, then to the tile first in its chunk, row by row. With `touch`, a tile beside
    /// `to` along an edge ends it too. The corridor's chunks are made.
    pub(crate) fn path(
        &mut self,
        regions: &Regions,
        source: &Source<'_>,
        [from, to]: [[i64; 2]; 2],
        touch: bool,
        corridor: &[RegionKey],
        runs: &mut Vec<u32>,
    ) -> bool {
        runs.clear();
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            for block in &mut self.blocks {
                block.stamp.fill(0);
            }
            self.stamp = 1;
        }
        self.used = 0;
        self.open.clear();
        for region in corridor {
            let Some(slot) = regions.slot(region.chunk) else {
                return false;
            };
            let block = self.take(region.chunk, slot) as usize;
            self.blocks[block].allowed.push(region.local);
        }
        let Some((key, place)) = chunk_of(from) else {
            return false;
        };
        let start_place = place;
        let start = match (self.block(key), regions.slot(key)) {
            (Some(block), _) => block,
            (None, Some(slot)) => self.take(key, slot),
            (None, None) => return false,
        };
        let side = SIDE as usize;
        let node = |block: u32, place: u16| block * AREA as u32 + u32::from(place);
        let stamp = self.stamp;
        {
            let block = &mut self.blocks[start as usize];
            let place = usize::from(place);
            block.cost[place] = 0;
            block.step[place] = 0;
            block.stamp[place] = stamp;
        }
        let estimate = weighted(octile(from, to), TILE_WEIGHT);
        self.open
            .push(Reverse((estimate, estimate, node(start, place))));
        self.link();
        let class = |tile: [i64; 2]| regions.class(tile, source);
        let s = i64::from(SIDE);
        let mut closed = 0u32;
        // The closed tile nearest the goal by octile distance, then by row and column, with its
        // block and place.
        let mut nearest: Option<((u32, i64, i64), usize, usize)> = None;
        while let Some(Reverse((_, _, at))) = self.open.pop() {
            let (block, place) = ((at / AREA as u32) as usize, (at % AREA as u32) as usize);
            let here = &mut self.blocks[block];
            if here.step[place] & CLOSED != 0 {
                continue;
            }
            here.step[place] |= CLOSED;
            let (cost, around) = (here.cost[place], here.around);
            let corner = crate::tile_world::chunk_corner(here.key);
            let local = [(place % side) as i64, (place / side) as i64];
            let tile = [corner[0] + local[0], corner[1] + local[1]];
            if at_goal(tile, to, touch) {
                self.unwind(block, place, runs);
                return true;
            }
            closed += 1;
            self.closed += 1;
            if closed > TILES_MOST {
                return false;
            }
            let near = (octile(tile, to), tile[1], tile[0]);
            if nearest.is_none_or(|(best, ..)| near < best) {
                nearest = Some((near, block, place));
            }
            if closed >= TILES_A_SEARCH
                && let Some((_, block, place)) = nearest
                    .filter(|&(_, b, p)| (b, p) != (start as usize, usize::from(start_place)))
            {
                self.unwind(block, place, runs);
                return true;
            }
            // The block and place of the tile `dx` and `dy` from here, if the search has its chunk.
            let locate = |dx: i64, dy: i64| {
                let [x, y] = [local[0] + dx, local[1] + dy];
                let near = (y.div_euclid(s) + 1) * 3 + x.div_euclid(s) + 1;
                let place = y.rem_euclid(s) * s + x.rem_euclid(s);
                (around[near as usize], place as usize)
            };
            let walkable = |blocks: &[Block], dx: i64, dy: i64| match locate(dx, dy) {
                (NO_BLOCK, _) => class([tile[0] + dx, tile[1] + dy]) != BLOCKED,
                (block, place) => regions.chunk(blocks[block as usize].slot).cells[place] != NONE,
            };
            for dir in 0..8u8 {
                let [dx, dy] = STEPS[usize::from(dir)];
                let (next_block, place) = locate(dx, dy);
                if next_block == NO_BLOCK {
                    continue;
                }
                let there = &self.blocks[next_block as usize];
                let local = regions.chunk(there.slot).cells[place];
                if local == NONE || !there.allowed.contains(&local) {
                    continue;
                }
                let diagonal = dx != 0 && dy != 0;
                if diagonal && !(walkable(&self.blocks, dx, 0) && walkable(&self.blocks, 0, dy)) {
                    continue;
                }
                let reached = cost + if diagonal { DIAGONAL } else { STRAIGHT };
                let there = &mut self.blocks[next_block as usize];
                let seen = there.stamp[place] == stamp;
                if seen && (there.step[place] & CLOSED != 0 || there.cost[place] <= reached) {
                    continue;
                }
                there.stamp[place] = stamp;
                there.cost[place] = reached;
                there.step[place] = dir;
                let estimate = weighted(octile([tile[0] + dx, tile[1] + dy], to), TILE_WEIGHT);
                let total = reached.saturating_add(estimate);
                self.open
                    .push(Reverse((total, estimate, node(next_block, place as u16))));
            }
        }
        false
    }

    /// Writes the path that reached place `place` of block `block` onto `runs`, from the start
    /// tile's step on, as runs, the last first, keeping the path's first [`RUNS_MOST`].
    fn unwind(&self, mut block: usize, mut place: usize, runs: &mut Vec<u32>) {
        let side = SIDE as usize;
        loop {
            let here = &self.blocks[block];
            let step = here.step[place] & !CLOSED;
            if here.cost[place] == 0 {
                break;
            }
            match runs.last_mut() {
                Some(last) if unrun(*last).0 == step => *last += 1 << 3,
                _ => {
                    // Runs pushed first are the path's last: past twice the runs kept, the
                    // oldest go, so the buffer keeps its size.
                    if runs.len() == 2 * RUNS_MOST {
                        runs.drain(..RUNS_MOST);
                    }
                    runs.push(run(step, 1));
                }
            }
            let [dx, dy] = STEPS[usize::from(step)];
            let corner = crate::tile_world::chunk_corner(here.key);
            let tile = [
                corner[0] + (place % side) as i64 - dx,
                corner[1] + (place / side) as i64 - dy,
            ];
            let (key, back) = chunk_of(tile).expect("a step back lands where the search was");
            block = match key == here.key {
                true => block,
                false => self
                    .block(key)
                    .expect("a step back lands where the search was")
                    as usize,
            };
            place = usize::from(back);
        }
        if runs.len() > RUNS_MOST {
            runs.drain(..runs.len() - RUNS_MOST);
        }
    }

    /// The bytes it holds.
    pub(crate) fn bytes(&self) -> usize {
        self.blocks.len() * (size_of::<Block>() + AREA * 9) + self.open.capacity() * 12
    }
}
