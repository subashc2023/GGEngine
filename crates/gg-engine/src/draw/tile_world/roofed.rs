//! Roofs over rooms, as drawing keeps them: a tile world's rooms, the tiles their roof covers, and
//! the rooms viewers lift it from.

use std::collections::{HashMap, HashSet};

use crate::colony::{GridRooms, RoomAt, RoomId, RoomSync, RoomsAsked};
use crate::tile_gen::mix;
use crate::tile_world::{AREA, ChunkKey, SIDE, chunk_corner, chunk_of};
use crate::{Entity, RoomRoof, World};

/// A tile under the roof: a room's, its walls', or its eaves'.
pub(super) const COVERED: u8 = 1;
/// A tile whose standing things the roof hides: a room's, or a blocked tile of its walls.
pub(super) const HIDES: u8 = 2;

/// The most tiles eaves reach, as [`RoomRoof::eaves`] bounds them.
const MOST_EAVES: u32 = 4;

/// The most chunks of regions it keeps for a world's rooms, past those a frame uses.
const MOST_REGIONS: usize = 256;

/// The most chunks' roofs it keeps. Past it, it forgets them all, to make again those drawn.
const MOST_MASKS: usize = 1024;

/// What a tile is, as a chunk's roof is made from: outdoors, blocked, a door, or a room's.
const OUTDOORS: u8 = 0;
const BLOCKED: u8 = 1;
const DOOR: u8 = 2;
const ROOM: u8 = 3;

/// What drawing keeps of a tile world's rooms and their roof between frames.
///
/// - **Made as drawn.** Each chunk's tiles' bits ([`COVERED`], [`HIDES`]) are made as a frame
///   first draws it or a chunk beside it, from the rooms kept apart from the simulation's
///   ([`GridRooms`]). A tile edit invalidates only the chunks whose rooms were affected and their
///   neighbors.
/// - **Lifted.** The tiles of the rooms viewers lift are found again only when those rooms, or
///   their chunks, change.
pub(super) struct Roofs {
    entity: Entity,
    rooms: GridRooms,
    /// Each chunk's bits' slot in `masks`. Looked up, never iterated.
    index: HashMap<ChunkKey, u32>,
    masks: Vec<[u8; AREA]>,
    /// Per-slot content digest of `masks` (`0` if all bytes are `0`, else mixed hash `| 1`).
    digests: Vec<u64>,
    free: Vec<u32>,
    /// The eaves the bits were made with.
    eaves: u32,
    /// The rooms viewers lift this frame, each with a tile of it, in order.
    lifting: Vec<(RoomId, [i64; 2])>,
    /// The rooms `lifted` was found for.
    lifted_for: Vec<(RoomId, [i64; 2])>,
    /// The tiles of the lifted rooms' roofs.
    lifted: HashSet<[i64; 2]>,
    /// `lifted`'s tiles, sorted by `(row, column)`.
    lifted_sorted: Vec<[i64; 2]>,
    /// Chunks overlapped by `lifted`, sorted by `(y, x)` and deduplicated.
    lifted_chunks: Vec<ChunkKey>,
    /// Scratch: chunks being invalidated during a room-scoped sync.
    invalidate: Vec<ChunkKey>,
    /// Scratch: a window's tiles' kinds and its roof's core, a room's tiles, and their walls.
    kinds: Vec<u8>,
    core: Vec<bool>,
    tiles: Vec<[i64; 2]>,
    room: Vec<[i64; 2]>,
    walls: Vec<[i64; 2]>,
}

/// Content digest of a chunk's roof mask: `0` when completely empty, else an odd 64-bit hash.
fn mask_digest(mask: &[u8; AREA]) -> u64 {
    let mut empty = true;
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for chunk in mask.as_chunks::<8>().0 {
        let word = u64::from_le_bytes(*chunk);
        if word != 0 {
            empty = false;
        }
        state = mix(state ^ word);
    }
    if empty { 0 } else { state | 1 }
}

impl Roofs {
    /// The roofs of `entity`'s tile world, none made yet.
    pub(super) fn new(entity: Entity) -> Self {
        Self {
            entity,
            rooms: GridRooms::new(entity),
            index: HashMap::new(),
            masks: Vec::new(),
            digests: Vec::new(),
            free: Vec::new(),
            eaves: 0,
            lifting: Vec::new(),
            lifted_for: Vec::new(),
            lifted: HashSet::new(),
            lifted_sorted: Vec::new(),
            lifted_chunks: Vec::new(),
            invalidate: Vec::new(),
            kinds: Vec::new(),
            core: Vec::new(),
            tiles: Vec::new(),
            room: Vec::new(),
            walls: Vec::new(),
        }
    }

    /// The entity whose tile world it roofs.
    pub(super) fn entity(&self) -> Entity {
        self.entity
    }

    /// Content digest of chunk `key`'s roof mask: `0` if unmade or empty, else odd 64-bit hash.
    pub(super) fn mask_digest(&self, key: ChunkKey) -> u64 {
        self.index
            .get(&key)
            .map_or(0, |&slot| self.digests[slot as usize])
    }

    /// The tiles of the lifted rooms' roofs, sorted by `(row, column)`.
    pub(super) fn lifted_sorted(&self) -> &[[i64; 2]] {
        &self.lifted_sorted
    }

    /// Brings it up to date for a frame of `world` that draws `roof` over the chunks of `keys`,
    /// with viewers on the tiles of `viewers`: the bits of those chunks and the chunks beside them,
    /// and the tiles of the rooms the viewers lift.
    pub(super) fn frame(
        &mut self,
        world: &World,
        roof: &RoomRoof,
        keys: &[ChunkKey],
        viewers: impl Iterator<Item = [i64; 2]>,
    ) {
        let eaves = roof.eaves.min(MOST_EAVES);
        let full_reset = eaves != self.eaves || self.index.len() > MOST_MASKS;
        let Self {
            rooms,
            index,
            masks,
            digests,
            free,
            eaves: kept_eaves,
            lifting,
            lifted_for,
            lifted,
            lifted_sorted,
            lifted_chunks,
            invalidate,
            kinds,
            core,
            tiles,
            room,
            walls,
            ..
        } = self;
        let reset_all = |index: &mut HashMap<ChunkKey, u32>,
                         masks: &[[u8; AREA]],
                         digests: &mut [u64],
                         free: &mut Vec<u32>,
                         kept_eaves: &mut u32,
                         lifted_for: &mut Vec<(RoomId, [i64; 2])>,
                         lifted: &mut HashSet<[i64; 2]>,
                         lifted_sorted: &mut Vec<[i64; 2]>,
                         lifted_chunks: &mut Vec<ChunkKey>| {
            index.clear();
            digests.fill(0);
            free.clear();
            free.extend(0..masks.len() as u32);
            *kept_eaves = eaves;
            lifted_for.clear();
            lifted.clear();
            lifted_sorted.clear();
            lifted_chunks.clear();
        };
        match rooms.sync(world) {
            RoomSync::All => {
                reset_all(
                    index,
                    masks,
                    digests,
                    free,
                    kept_eaves,
                    lifted_for,
                    lifted,
                    lifted_sorted,
                    lifted_chunks,
                );
            }
            RoomSync::None => {
                if full_reset {
                    reset_all(
                        index,
                        masks,
                        digests,
                        free,
                        kept_eaves,
                        lifted_for,
                        lifted,
                        lifted_sorted,
                        lifted_chunks,
                    );
                }
            }
            RoomSync::Chunks(affected) => {
                if full_reset {
                    reset_all(
                        index,
                        masks,
                        digests,
                        free,
                        kept_eaves,
                        lifted_for,
                        lifted,
                        lifted_sorted,
                        lifted_chunks,
                    );
                } else {
                    invalidate.clear();
                    for &[cx, cy] in affected {
                        for [dx, dy] in AROUND.into_iter().chain([[0, 0]]) {
                            if let (Some(x), Some(y)) = (cx.checked_add(dx), cy.checked_add(dy)) {
                                invalidate.push([x, y]);
                            }
                        }
                    }
                    invalidate.sort_unstable_by_key(|&[x, y]| (y, x));
                    invalidate.dedup();
                    let mut lifted_dirty = false;
                    for &key in invalidate.iter() {
                        if let Some(slot) = index.remove(&key) {
                            digests[slot as usize] = 0;
                            free.push(slot);
                        }
                        if !lifted_dirty
                            && !lifted_chunks.is_empty()
                            && lifted_chunks
                                .binary_search_by_key(&(key[1], key[0]), |&[x, y]| (y, x))
                                .is_ok()
                        {
                            lifted_dirty = true;
                        }
                    }
                    if lifted_dirty {
                        lifted_for.clear();
                        lifted.clear();
                        lifted_sorted.clear();
                        lifted_chunks.clear();
                    }
                }
            }
        }
        let Some(mut asked) = rooms.asking(world, tiles) else {
            return;
        };
        for &[x, y] in keys {
            for [dx, dy] in AROUND.into_iter().chain([[0, 0]]) {
                let (Some(x), Some(y)) = (x.checked_add(dx), y.checked_add(dy)) else {
                    continue;
                };
                if index.contains_key(&[x, y]) {
                    continue;
                }
                let slot = free.pop().unwrap_or_else(|| {
                    masks.push([0; AREA]);
                    digests.push(0);
                    masks.len() as u32 - 1
                });
                index.insert([x, y], slot);
                let mask = &mut masks[slot as usize];
                make(&mut asked, [x, y], eaves, (kinds, core), mask);
                digests[slot as usize] = mask_digest(mask);
            }
        }
        lifting.clear();
        for tile in viewers {
            let beside = match asked.room_at(tile) {
                RoomAt::Room { id, .. } => {
                    lifting.push((id, tile));
                    continue;
                }
                RoomAt::Door => AROUND[..4].iter(),
                RoomAt::Outdoors | RoomAt::Wall => continue,
            };
            for &[dx, dy] in beside {
                let near = [tile[0] + i64::from(dx), tile[1] + i64::from(dy)];
                if let RoomAt::Room { id, .. } = asked.room_at(near) {
                    lifting.push((id, near));
                }
            }
        }
        lifting.sort_unstable_by_key(|&(id, _)| id);
        lifting.dedup_by_key(|&mut (id, _)| id);
        let same = lifting.len() == lifted_for.len()
            && (lifting.iter().zip(lifted_for.iter())).all(|(a, b)| a.0 == b.0);
        if !same {
            lifted.clear();
            for &(_, tile) in lifting.iter() {
                lift(&mut asked, tile, eaves, [room, walls], lifted);
            }
            lifted_for.clone_from(lifting);
            lifted_sorted.clear();
            lifted_sorted.extend(lifted.iter().copied());
            lifted_sorted.sort_unstable_by_key(|&[column, row]| (row, column));
            lifted_chunks.clear();
            for &tile in lifted_sorted.iter() {
                if let Some((key, _)) = chunk_of(tile) {
                    lifted_chunks.push(key);
                }
            }
            lifted_chunks.sort_unstable_by_key(|&[x, y]| (y, x));
            lifted_chunks.dedup();
        }
        rooms.trim(MOST_REGIONS);
    }

    /// The bits of the tile at `at`, as no viewer lifts its roof: 0 for a chunk not made.
    fn made_bits(&self, at: [i64; 2]) -> u8 {
        let Some((key, place)) = chunk_of(at) else {
            return 0;
        };
        let slot = self.index.get(&key);
        slot.map_or(0, |&slot| self.masks[slot as usize][usize::from(place)])
    }

    /// The bits of the tile at `at` this frame: none where a viewer lifts its roof.
    pub(super) fn bits(&self, at: [i64; 2]) -> u8 {
        let bits = self.made_bits(at);
        match bits != 0 && self.lifted.contains(&at) {
            true => 0,
            false => bits,
        }
    }

    /// Fills `out` with the bits this frame of the tiles of a chunk whose top left tile is
    /// `corner` and a tile round it, `ring` tiles across, row by row.
    pub(super) fn ring(&self, corner: [i64; 2], ring: usize, out: &mut [u8]) {
        let lifts = !self.lifted.is_empty();
        for (at, bits) in out.iter_mut().enumerate() {
            let tile = [
                corner[0] + (at % ring) as i64 - 1,
                corner[1] + (at / ring) as i64 - 1,
            ];
            *bits = self.made_bits(tile);
            if lifts && *bits != 0 && self.lifted.contains(&tile) {
                *bits = 0;
            }
        }
    }
}

/// The chunks beside a chunk: along its edges first, then at its corners.
const AROUND: [[i32; 2]; 8] = [
    [0, -1],
    [1, 0],
    [0, 1],
    [-1, 0],
    [1, -1],
    [1, 1],
    [-1, 1],
    [-1, -1],
];

/// What `asked` says the tile at `at` is, as a chunk's roof is made from.
fn kind(asked: &mut RoomsAsked<'_, '_>, at: [i64; 2]) -> u8 {
    match asked.room_at(at) {
        RoomAt::Room { .. } => ROOM,
        RoomAt::Door => DOOR,
        RoomAt::Wall => BLOCKED,
        RoomAt::Outdoors => OUTDOORS,
    }
}

/// Fills `mask` with the bits of chunk `key`'s tiles under a roof with `eaves`, from `asked`'s
/// rooms. `kinds` and `core` are scratch.
///
/// A tile is the roof's core if it's a room's, or blocked or a door with a room's tile beside it
/// or at a corner. It's covered if a core tile is within `eaves` of it, either way.
fn make(
    asked: &mut RoomsAsked<'_, '_>,
    key: ChunkKey,
    eaves: u32,
    (kinds, core): (&mut Vec<u8>, &mut Vec<bool>),
    mask: &mut [u8; AREA],
) {
    let side = SIDE as i64;
    let eaves = i64::from(eaves);
    // The window of kinds reaches a tile past the core's, which reaches `eaves` past the chunk.
    let reach = eaves + 1;
    let wide = side + 2 * reach;
    let [left, top] = chunk_corner(key);
    kinds.clear();
    for y in 0..wide {
        for x in 0..wide {
            kinds.push(kind(asked, [left - reach + x, top - reach + y]));
        }
    }
    let kind_at = |x: i64, y: i64| kinds[(y * wide + x) as usize];
    let cored = side + 2 * eaves;
    core.clear();
    for y in 1..=cored {
        for x in 1..=cored {
            let here = kind_at(x, y);
            let walled = here != OUTDOORS
                && (AROUND.iter())
                    .any(|&[dx, dy]| kind_at(x + i64::from(dx), y + i64::from(dy)) == ROOM);
            core.push(here == ROOM || walled);
        }
    }
    let core_at = |x: i64, y: i64| core[(y * cored + x) as usize];
    for (place, bits) in mask.iter_mut().enumerate() {
        let [x, y] = [place as i64 % side, place as i64 / side];
        // In the core's window, and in the kinds'.
        let [cx, cy] = [x + eaves, y + eaves];
        let here = kind_at(x + reach, y + reach);
        let mut found = 0;
        if core_at(cx, cy) && here != DOOR {
            found |= HIDES;
        }
        let near = (-eaves..=eaves).any(|dy| (-eaves..=eaves).any(|dx| core_at(cx + dx, cy + dy)));
        if near {
            found |= COVERED;
        }
        *bits = found;
    }
}

/// Puts into `lifted` the tiles of the roof over the room `tile` is in, with `eaves`: its tiles,
/// its walls, and the tiles in no room within `eaves` of either. `room` and `walls` are scratch.
fn lift(
    asked: &mut RoomsAsked<'_, '_>,
    tile: [i64; 2],
    eaves: u32,
    [room, walls]: [&mut Vec<[i64; 2]>; 2],
    lifted: &mut HashSet<[i64; 2]>,
) {
    let (_, tiles) = asked.room_tiles(tile);
    room.clear();
    room.extend_from_slice(tiles);
    walls.clear();
    for &[x, y] in room.iter() {
        lifted.insert([x, y]);
        for [dx, dy] in AROUND {
            let near = [x + i64::from(dx), y + i64::from(dy)];
            if matches!(asked.room_at(near), RoomAt::Wall | RoomAt::Door) && lifted.insert(near) {
                walls.push(near);
            }
        }
    }
    let eaves = i64::from(eaves);
    for &[x, y] in room.iter().chain(walls.iter()) {
        for dy in -eaves..=eaves {
            for dx in -eaves..=eaves {
                let near = [x + dx, y + dy];
                if !lifted.contains(&near) && !matches!(asked.room_at(near), RoomAt::Room { .. }) {
                    lifted.insert(near);
                }
            }
        }
    }
}
