//! Regions: each chunk's walkable tiles cut into the areas whose tiles touch, the tier that path
//! searches, rooms and reach work over before tiles.

use std::collections::HashMap;

use super::grid::{BLOCKED, DOOR, Source};
use crate::tile_world::{AREA, ChunkKey, SIDE, chunk_corner, chunk_of};

/// No region: a blocked tile.
pub(crate) const NONE: u16 = u16::MAX;

/// A region: its chunk and its number there.
///
/// Numbers go in the order of each region's first tile, row by row. So a region's key depends on
/// its chunk's tiles alone, and keys order as rows of chunks, then columns, then numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RegionKey {
    pub(crate) chunk: ChunkKey,
    pub(crate) local: u16,
}

impl Ord for RegionKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let key = |at: &Self| (at.chunk[1], at.chunk[0], at.local);
        key(self).cmp(&key(other))
    }
}

impl PartialOrd for RegionKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// What a chunk keeps of each of its regions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Region {
    /// Its tiles.
    pub(crate) tiles: u16,
    /// The place of its tile nearest its tiles' mean, ties to the first: where searches measure it
    /// from.
    pub(crate) anchor: u16,
    pub(crate) door: bool,
    /// Which edges of the chunk it touches: left, right, top and bottom, a bit each.
    pub(crate) sides: u8,
}

/// A chunk's regions.
pub(crate) struct Chunk {
    pub(crate) key: ChunkKey,
    held: bool,
    /// The pass that last used it.
    seen: u64,
    /// Each tile's region, by place, or [`NONE`].
    pub(crate) cells: Box<[u16; AREA]>,
    pub(crate) regions: Vec<Region>,
    /// Pairs of regions within it whose tiles touch, both ways round, in order.
    links: Vec<[u16; 2]>,
}

impl Chunk {
    /// The column and row of place `place`'s tile.
    pub(crate) fn tile(&self, place: u16) -> [i64; 2] {
        let [left, top] = chunk_corner(self.key);
        let side = SIDE as u16;
        [
            left + i64::from(place % side),
            top + i64::from(place / side),
        ]
    }
}

/// The place of the tile at `index` along edge `side` of a chunk: left, right, top, bottom.
fn edge(side: usize, index: usize) -> usize {
    let last = SIDE as usize - 1;
    match side {
        0 => index * SIDE as usize,
        1 => index * SIDE as usize + last,
        2 => index,
        _ => last * SIDE as usize + index,
    }
}

/// The chunk beyond edge `side` of chunk `key`, if `i32` holds it.
fn beyond([x, y]: ChunkKey, side: usize) -> Option<ChunkKey> {
    match side {
        0 => Some([x.checked_sub(1)?, y]),
        1 => Some([x.checked_add(1)?, y]),
        2 => Some([x, y.checked_sub(1)?]),
        _ => Some([x, y.checked_add(1)?]),
    }
}

/// The edges of a chunk across from each.
const ACROSS: [usize; 4] = [1, 0, 3, 2];

/// A grid's regions, made a chunk at a time where something asks, and kept until there are too
/// many.
///
/// Regions are a function of the tiles alone: a chunk made again from the same tiles has the same
/// regions under the same keys. So what's kept changes how fast a search goes, never what it finds.
pub(crate) struct Regions {
    /// Each chunk's slot. Looked up, never iterated.
    index: HashMap<ChunkKey, u32>,
    chunks: Vec<Chunk>,
    free: Vec<u32>,
    /// The number of the tick's pass, which stamps what's used.
    pass: u64,
    /// Scratch: a chunk's classes, the flood's stack, and each region's nearest tile so far.
    classes: Box<[u8; AREA]>,
    stack: Vec<u16>,
    sums: Vec<[i64; 3]>,
    nearest: Vec<(i64, u16)>,
    /// Scratch: slots by age, to drop.
    aged: Vec<(u64, u32)>,
    /// Chunks made since it was made, for probes.
    pub(crate) made: u64,
}

impl Default for Regions {
    fn default() -> Self {
        Self {
            index: HashMap::new(),
            chunks: Vec::new(),
            free: Vec::new(),
            pass: 0,
            classes: Box::new([BLOCKED; AREA]),
            stack: Vec::new(),
            sums: Vec::new(),
            nearest: Vec::new(),
            aged: Vec::new(),
            made: 0,
        }
    }
}

impl Regions {
    /// Forgets every chunk, keeping their memory.
    pub(crate) fn clear(&mut self) {
        self.index.clear();
        self.free.clear();
        for (slot, chunk) in (0..).zip(&mut self.chunks) {
            chunk.held = false;
            self.free.push(slot);
        }
    }

    /// Starts a tick's pass.
    pub(crate) fn next_pass(&mut self) {
        self.pass += 1;
    }

    /// How many chunks it holds.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    /// The bytes it holds.
    pub(crate) fn bytes(&self) -> usize {
        let chunks = self.chunks.iter().map(|chunk| {
            size_of::<Chunk>()
                + AREA * 2
                + chunk.regions.capacity() * size_of::<Region>()
                + chunk.links.capacity() * 4
        });
        chunks.sum::<usize>() + self.index.capacity() * 16 + AREA
    }

    /// Chunk `key`'s slot, if it's made.
    pub(crate) fn slot(&self, key: ChunkKey) -> Option<u32> {
        self.index.get(&key).copied()
    }

    /// The chunk in slot `slot`.
    pub(crate) fn chunk(&self, slot: u32) -> &Chunk {
        &self.chunks[slot as usize]
    }

    /// Chunk `key`, if it's made.
    pub(crate) fn get(&self, key: ChunkKey) -> Option<&Chunk> {
        self.slot(key).map(|slot| self.chunk(slot))
    }

    /// Chunk `key`'s slot, made from `source` if it isn't made, and stamped as used.
    pub(crate) fn made(&mut self, key: ChunkKey, source: &Source<'_>) -> u32 {
        let slot = match self.index.get(&key) {
            Some(&slot) => slot,
            None => self.make(key, source),
        };
        self.chunks[slot as usize].seen = self.pass;
        slot
    }

    /// Makes chunk `key` again from `source`, if it's made.
    pub(crate) fn remake(&mut self, key: ChunkKey, source: &Source<'_>) {
        if let Some(&slot) = self.index.get(&key) {
            self.fill(slot, source);
        }
    }

    /// The region holding `tile`, made from `source` if need be: `None` for a blocked tile.
    pub(crate) fn region_of(&mut self, tile: [i64; 2], source: &Source<'_>) -> Option<RegionKey> {
        let (key, place) = chunk_of(tile)?;
        let slot = self.made(key, source);
        let local = self.chunks[slot as usize].cells[usize::from(place)];
        (local != NONE).then_some(RegionKey { chunk: key, local })
    }

    /// The class of the tile at `tile`: from its chunk's regions if it's made, else from `source`.
    pub(crate) fn class(&self, tile: [i64; 2], source: &Source<'_>) -> u8 {
        let Some((key, place)) = chunk_of(tile) else {
            return BLOCKED;
        };
        match self.get(key) {
            Some(chunk) => match chunk.cells[usize::from(place)] {
                NONE => BLOCKED,
                local => match chunk.regions[usize::from(local)].door {
                    true => DOOR,
                    false => super::grid::OPEN,
                },
            },
            None => source.class(tile),
        }
    }

    /// Region `key`'s facts. Its chunk is made.
    pub(crate) fn region(&self, key: RegionKey) -> Region {
        let chunk = self.get(key.chunk).expect("a region's chunk is made");
        chunk.regions[usize::from(key.local)]
    }

    /// Region `key`'s anchor tile. Its chunk is made.
    pub(crate) fn anchor(&self, key: RegionKey) -> [i64; 2] {
        let chunk = self.get(key.chunk).expect("a region's chunk is made");
        chunk.tile(chunk.regions[usize::from(key.local)].anchor)
    }

    /// Pushes onto `out` the regions whose tiles touch region `key`'s, its chunk's first and then
    /// those of the chunks beyond its left, right, top and bottom edges, each once. It makes those
    /// chunks from `source` if need be.
    pub(crate) fn neighbors(
        &mut self,
        key: RegionKey,
        source: &Source<'_>,
        out: &mut Vec<RegionKey>,
    ) {
        out.clear();
        let slot = self.made(key.chunk, source);
        let chunk = &self.chunks[slot as usize];
        let from = chunk.links.partition_point(|link| link[0] < key.local);
        for link in chunk.links[from..]
            .iter()
            .take_while(|link| link[0] == key.local)
        {
            out.push(RegionKey {
                chunk: key.chunk,
                local: link[1],
            });
        }
        let sides = chunk.regions[usize::from(key.local)].sides;
        for side in 0..4 {
            if sides & (1 << side) == 0 {
                continue;
            }
            let Some(next) = beyond(key.chunk, side).filter(|&next| !source.outside(next)) else {
                continue;
            };
            let there = self.made(next, source);
            let [here, there] = [slot, there].map(|slot| &self.chunks[slot as usize].cells);
            let start = out.len();
            for index in 0..SIDE as usize {
                if here[edge(side, index)] != key.local {
                    continue;
                }
                let local = there[edge(ACROSS[side], index)];
                let found = RegionKey { chunk: next, local };
                if local != NONE && !out[start..].contains(&found) {
                    out.push(found);
                }
            }
        }
    }

    /// Drops the chunks least lately used, past `most`, that this pass hasn't used.
    pub(crate) fn trim(&mut self, most: usize) {
        if self.index.len() <= most {
            return;
        }
        self.aged.clear();
        let pass = self.pass;
        let aged = (0..).zip(&self.chunks);
        let aged = aged.filter(|(_, chunk)| chunk.held && chunk.seen < pass);
        self.aged
            .extend(aged.map(|(slot, chunk)| (chunk.seen, slot)));
        self.aged.sort_unstable();
        let over = self.index.len() - most;
        for &(_, slot) in self.aged.iter().take(over) {
            let chunk = &mut self.chunks[slot as usize];
            chunk.held = false;
            self.index.remove(&chunk.key);
            self.free.push(slot);
        }
    }

    /// Makes chunk `key` in a free slot or a new one.
    fn make(&mut self, key: ChunkKey, source: &Source<'_>) -> u32 {
        let slot = self.free.pop().unwrap_or_else(|| {
            self.chunks.push(Chunk {
                key,
                held: false,
                seen: 0,
                cells: Box::new([NONE; AREA]),
                regions: Vec::new(),
                links: Vec::new(),
            });
            self.chunks.len() as u32 - 1
        });
        let chunk = &mut self.chunks[slot as usize];
        chunk.key = key;
        chunk.held = true;
        self.index.insert(key, slot);
        self.fill(slot, source);
        slot
    }

    /// Fills slot `slot`'s chunk with its regions, from `source`'s tiles.
    ///
    /// A region is a flood of tiles of one class, open or door, each touching the last along an
    /// edge. Walking allows diagonal steps only where both tiles beside one are walkable, so a
    /// region's tiles reach each other, and reach no other region's tiles but through an edge.
    fn fill(&mut self, slot: u32, source: &Source<'_>) {
        self.made += 1;
        let side = SIDE as usize;
        let chunk = &mut self.chunks[slot as usize];
        source.fill(chunk.key, &mut self.classes);
        let classes = &self.classes;
        chunk.cells.fill(NONE);
        chunk.regions.clear();
        chunk.links.clear();
        self.sums.clear();
        for start in 0..AREA {
            if classes[start] == BLOCKED || chunk.cells[start] != NONE {
                continue;
            }
            let local = chunk.regions.len() as u16;
            let class = classes[start];
            let mut region = Region {
                tiles: 0,
                anchor: start as u16,
                door: class == DOOR,
                sides: 0,
            };
            let mut sum = [0i64; 3];
            chunk.cells[start] = local;
            self.stack.clear();
            self.stack.push(start as u16);
            while let Some(place) = self.stack.pop() {
                let place = usize::from(place);
                let [x, y] = [place % side, place / side];
                region.tiles += 1;
                sum[0] += x as i64;
                sum[1] += y as i64;
                let edges = [x == 0, x == side - 1, y == 0, y == side - 1];
                for (bit, &on) in edges.iter().enumerate() {
                    region.sides |= u8::from(on) << bit;
                }
                let steps = [
                    (x > 0).then(|| place - 1),
                    (x + 1 < side).then(|| place + 1),
                    (y > 0).then(|| place - side),
                    (y + 1 < side).then(|| place + side),
                ];
                for next in steps.into_iter().flatten() {
                    if classes[next] == class && chunk.cells[next] == NONE {
                        chunk.cells[next] = local;
                        self.stack.push(next as u16);
                    }
                }
            }
            sum[2] = i64::from(region.tiles);
            self.sums.push(sum);
            chunk.regions.push(region);
        }
        // Each region's anchor: its tile nearest its mean, ties to the first, in whole numbers.
        self.nearest.clear();
        self.nearest.resize(chunk.regions.len(), (i64::MAX, 0));
        for place in 0..AREA {
            let local = chunk.cells[place];
            if local == NONE {
                continue;
            }
            let [sx, sy, n] = self.sums[usize::from(local)];
            let [x, y] = [(place % side) as i64, (place / side) as i64];
            let off = (x * n - sx).pow(2) + (y * n - sy).pow(2);
            let nearest = &mut self.nearest[usize::from(local)];
            if off < nearest.0 {
                *nearest = (off, place as u16);
            }
            let right = (x + 1 < side as i64).then(|| place + 1);
            let down = (y + 1 < side as i64).then(|| place + side);
            for next in [right, down].into_iter().flatten() {
                let other = chunk.cells[next];
                if other != NONE && other != local {
                    chunk.links.push([local, other]);
                    chunk.links.push([other, local]);
                }
            }
        }
        for (region, &(_, anchor)) in chunk.regions.iter_mut().zip(&self.nearest) {
            region.anchor = anchor;
        }
        chunk.links.sort_unstable();
        chunk.links.dedup();
    }
}
