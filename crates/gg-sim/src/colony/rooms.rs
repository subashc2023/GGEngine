//! Rooms: open regions flooded up to the doors and walls round them, kept until a change reaches
//! them, and reach between two tiles, flooded over regions.

use std::collections::{HashMap, HashSet};

use super::grid::Source;
use super::regions::{NONE, RegionKey, Regions};
use crate::tile_world::ChunkKey;

/// A room's name: its least region, by row of chunks, then column, then number.
///
/// It follows from the tiles alone, so every peer and replay names a room alike. A change to the
/// room's walls may rename it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RoomId {
    /// The least region's chunk's row of chunks, then column: rows first, so ids order by row.
    pub chunk: [i32; 2],
    /// The least region's number in its chunk.
    pub region: u16,
}

/// What a tile of a [`PathGrid`](crate::PathGrid) is in, as
/// [`World::room_at`](crate::WorldColony::room_at) says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomAt {
    /// A blocked tile, in no room.
    Wall,
    /// A door, between rooms.
    Door,
    /// Open tiles that touch more than the grid's `room_most`: no room.
    Outdoors,
    /// A room: open tiles that touch, bounded by blocked tiles and doors.
    Room {
        id: RoomId,
        /// How many tiles it holds.
        tiles: u32,
    },
}

/// A room flooded.
struct Group {
    live: bool,
    /// Counts the times its slot was let go, so a chunk's list knows a stale entry.
    generation: u32,
    at: RoomAt,
    regions: Vec<RegionKey>,
}

/// A grid's rooms, flooded where something asks, kept until a change reaches them.
#[derive(Default)]
pub(crate) struct Rooms {
    /// Each region's room. Looked up, never iterated.
    of: HashMap<RegionKey, u32>,
    groups: Vec<Group>,
    free: Vec<u32>,
    /// The rooms each chunk's regions are in, with their generations. Looked up, never iterated.
    by_chunk: HashMap<ChunkKey, Vec<(u32, u32)>>,
    /// The most tiles its rooms were flooded to.
    most: u32,
    /// Scratch for floods.
    queue: Vec<RegionKey>,
    near: Vec<RegionKey>,
    seen: HashSet<RegionKey>,
}

impl Rooms {
    /// The most tiles its rooms were last flooded to, or `0` before the first flood.
    pub(crate) fn most(&self) -> u32 {
        self.most
    }

    /// Forgets every room.
    pub(crate) fn clear(&mut self) {
        self.of.clear();
        self.by_chunk.clear();
        self.free.clear();
        for (slot, group) in (0..).zip(&mut self.groups) {
            if group.live {
                group.live = false;
                group.generation = group.generation.wrapping_add(1);
            }
            self.free.push(slot);
        }
    }

    /// Forgets the rooms with a region in chunk `key` or a chunk beside it along an edge: those a
    /// change of `key`'s tiles may have joined, split or bounded otherwise. Appends `key` and
    /// every chunk of every dropped group onto `affected`.
    pub(crate) fn changed(&mut self, [x, y]: ChunkKey, affected: &mut Vec<ChunkKey>) {
        affected.push([x, y]);
        let near = [[0, 0], [-1, 0], [1, 0], [0, -1], [0, 1]];
        for [dx, dy] in near {
            let (Some(x), Some(y)) = (x.checked_add(dx), y.checked_add(dy)) else {
                continue;
            };
            let Some(mut listed) = self.by_chunk.remove(&[x, y]) else {
                continue;
            };
            for &(slot, generation) in &listed {
                self.drop_group(slot, generation, affected);
            }
            listed.clear();
            self.by_chunk.insert([x, y], listed);
        }
    }

    fn drop_group(&mut self, slot: u32, generation: u32, affected: &mut Vec<ChunkKey>) {
        let group = &mut self.groups[slot as usize];
        if !group.live || group.generation != generation {
            return;
        }
        group.live = false;
        group.generation = group.generation.wrapping_add(1);
        for region in &group.regions {
            self.of.remove(region);
            affected.push(region.chunk);
        }
        self.free.push(slot);
    }

    /// What `tile` is in: flooded from `source` over the open regions that touch its region, up to
    /// doors and walls, unless kept. A flood that passes `most` tiles stops: outdoors. So does one
    /// that meets an outdoors flood's region, as both are one open area: its regions join that
    /// flood's group.
    pub(crate) fn room_at(
        &mut self,
        regions: &mut Regions,
        source: &Source<'_>,
        tile: [i64; 2],
        most: u32,
    ) -> RoomAt {
        if most != self.most {
            self.clear();
            self.most = most;
        }
        let Some(start) = regions.region_of(tile, source) else {
            return RoomAt::Wall;
        };
        if regions.region(start).door {
            return RoomAt::Door;
        }
        if let Some(&slot) = self.of.get(&start) {
            return self.groups[slot as usize].at;
        }
        let slot = self.free.pop().unwrap_or_else(|| {
            self.groups.push(Group {
                live: false,
                generation: 0,
                at: RoomAt::Outdoors,
                regions: Vec::new(),
            });
            self.groups.len() as u32 - 1
        });
        let mut members = std::mem::take(&mut self.groups[slot as usize].regions);
        members.clear();
        members.push(start);
        self.of.insert(start, slot);
        let mut tiles = u32::from(regions.region(start).tiles);
        let mut least = start;
        let mut next = 0;
        // The outdoors group whose region this flood met.
        let mut met = None;
        while next < members.len() && tiles <= most && met.is_none() {
            let key = members[next];
            next += 1;
            regions.neighbors(key, source, &mut self.near);
            for &found in &self.near {
                if regions.region(found).door {
                    continue;
                }
                if let Some(&held) = self.of.get(&found) {
                    // Another flood's region is in this one's open area. A room holds every
                    // region beside it, so only an outdoors flood stops short of the area's edge.
                    if held != slot && met.is_none() {
                        let other = self.groups[held as usize].at;
                        debug_assert_eq!(
                            other,
                            RoomAt::Outdoors,
                            "a room beside a region it lacks"
                        );
                        met = (other == RoomAt::Outdoors).then_some(held);
                    }
                    continue;
                }
                self.of.insert(found, slot);
                members.push(found);
                tiles = tiles.saturating_add(u32::from(regions.region(found).tiles));
                least = least.min(found);
            }
        }
        if let Some(into) = met {
            // One open area, kept as one group: a change that forgets either part forgets both.
            for &region in &members {
                self.of.insert(region, into);
            }
            self.list(into, &members);
            self.groups[into as usize].regions.append(&mut members);
            self.groups[slot as usize].regions = members;
            self.free.push(slot);
            return RoomAt::Outdoors;
        }
        let at = match tiles <= most {
            true => RoomAt::Room {
                id: RoomId {
                    chunk: [least.chunk[1], least.chunk[0]],
                    region: least.local,
                },
                tiles,
            },
            false => RoomAt::Outdoors,
        };
        let group = &mut self.groups[slot as usize];
        (group.live, group.at) = (true, at);
        self.list(slot, &members);
        self.groups[slot as usize].regions = members;
        at
    }

    /// Puts into `out` the tiles of the room `tile` is in, flooded as [`room_at`](Self::room_at)
    /// floods it: chunk by chunk, rows of chunks first, and row by row in each. `out` is left empty
    /// for a wall, a door or outdoors. Returns what `tile` is in.
    pub(crate) fn tiles(
        &mut self,
        regions: &mut Regions,
        source: &Source<'_>,
        (tile, most): ([i64; 2], u32),
        out: &mut Vec<[i64; 2]>,
    ) -> RoomAt {
        out.clear();
        let at = self.room_at(regions, source, tile, most);
        if !matches!(at, RoomAt::Room { .. }) {
            return at;
        }
        let start = regions
            .region_of(tile, source)
            .expect("a room's tile is open");
        let slot = self.of[&start];
        self.queue.clear();
        (self.queue).extend_from_slice(&self.groups[slot as usize].regions);
        self.queue.sort_unstable();
        let mut next = 0;
        while next < self.queue.len() {
            let key = self.queue[next].chunk;
            let run = self.queue[next..].partition_point(|region| region.chunk == key);
            let locals = &self.queue[next..next + run];
            let slot = regions.made(key, source);
            let chunk = regions.chunk(slot);
            for (place, &local) in (0..).zip(chunk.cells.iter()) {
                if local != NONE && locals.iter().any(|region| region.local == local) {
                    out.push(chunk.tile(place));
                }
            }
            next += run;
        }
        at
    }

    /// Lists live group `slot` under the chunks of `members`, its regions.
    fn list(&mut self, slot: u32, members: &[RegionKey]) {
        let generation = self.groups[slot as usize].generation;
        for region in members {
            let listed = self.by_chunk.entry(region.chunk).or_default();
            if listed.last() != Some(&(slot, generation)) {
                listed.retain(|&(slot, generation)| {
                    let group = &self.groups[slot as usize];
                    group.live && group.generation == generation
                });
                listed.push((slot, generation));
            }
        }
    }

    /// Whether walkers on `a` and `b` reach each other, flooding regions from `a`'s, through doors:
    /// `None` if a tile is blocked, or the flood passes `most` regions without finding `b`'s.
    pub(crate) fn connected(
        &mut self,
        regions: &mut Regions,
        source: &Source<'_>,
        [a, b]: [[i64; 2]; 2],
        most: usize,
    ) -> Option<bool> {
        let from = regions.region_of(a, source)?;
        let to = regions.region_of(b, source)?;
        self.seen.clear();
        self.queue.clear();
        self.queue.push(from);
        self.seen.insert(from);
        let mut next = 0;
        while next < self.queue.len() {
            let key = self.queue[next];
            next += 1;
            if key == to {
                return Some(true);
            }
            if next > most {
                return None;
            }
            regions.neighbors(key, source, &mut self.near);
            for &found in &self.near {
                if self.seen.insert(found) {
                    self.queue.push(found);
                }
            }
        }
        Some(false)
    }
}
