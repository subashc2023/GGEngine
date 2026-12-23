//! Tile worlds drawn: the chunks the view sees, made where drawing keeps them.

mod roofed;

use std::collections::{HashMap, HashSet};

use gg_core::math::{DAffine3, DVec2, DVec3, Mat4, Vec2, Vec3, Vec4};
use gg_renderer::{Draws, Sprite, SpriteSlots, Texture};

use self::roofed::{COVERED, HIDES, Roofs};
use super::chunks::ROWS;
use super::tile_light::TileLights;
use super::tile_map::{
    Cells, CornerPieces, Spot, cell_in, cell_of, glowing, is_ground, join_piece, look_under,
    quarter_turns, rises, stands, tile_look,
};
use crate::jobs;
use crate::sheet::Described;
use crate::tile_gen::{Generator, Maker, levels, mix};
use crate::tile_map::{Lookup, one};
use crate::tile_world::{
    AREA, ChunkKey, Made, SIDE, TileWorld, around, chunk_corner, chunk_of, local_tile,
};
use crate::transform::from_origin;
use crate::{Entity, EntityId, PathGrid, RoomRoof, Slope, Tile, World, WorldColony};

/// The most chunks drawn each way from the chunk at the view's middle: 17 by 17 at most.
const MOST_REACH: i32 = 8;

/// The chunks around the frame's origin a view not seen straight down draws, each way.
const UNCULLED: f64 = 96.0;

/// Frames a chunk the view no longer sees stays made, so a view panning back makes nothing again.
const KEPT_FRAMES: u64 = 120;

/// The most chunks drawing keeps made for a world.
const MOST_KEPT: usize = 1024;

/// The most roofed tiles a viewer lifts the roof of.
const MOST_LIFTED: usize = 4096;

/// The most tiles up a room's roof draws.
const MOST_RAISED: f32 = 16.0;

/// The 8 chunk offsets around a chunk: edges first, then corners.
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

/// How many tiles up a room's roof of `height` draws: none for a height that isn't a number.
fn roof_height(height: f32) -> f32 {
    match height.is_nan() {
        true => 0.0,
        false => height.clamp(0.0, MOST_RAISED),
    }
}

/// One pooled slot in [`ChunkCache`].
struct CacheSlot {
    key: (EntityId, ChunkKey),
    fingerprint: u64,
    anim_digest: u64,
    has_animated: bool,
    built: bool,
    last_frame: u64,
    occupied: bool,
    drawn: ChunkDrawn,
}

/// Pooled sprite cache across tile worlds and frames, keyed by `(EntityId, ChunkKey)`.
#[derive(Default)]
struct ChunkCache {
    slots: Vec<CacheSlot>,
    index: HashMap<(EntityId, ChunkKey), u32>,
    free: Vec<u32>,
}

/// What drawing keeps of tile worlds between frames: each world's chunks lately seen, made.
///
/// Drawing makes its own chunks, apart from the world's [`TileChunks`](crate::TileChunks), because
/// the view isn't the simulation's: the world's chunks are the same on every peer, and a frame
/// draws with the world shared.
#[derive(Default)]
pub(crate) struct WorldsDrawn {
    /// Each world drawn lately, by ID, in ID order.
    worlds: Vec<(EntityId, Made, u64)>,
    frame: u64,
    keys: Vec<ChunkKey>,
    /// `keys` and the chunks round them, as [`ringed`] puts them.
    ringed: Vec<ChunkKey>,
    /// Cached chunk-local sprites, reused across frames while each chunk's fingerprint holds.
    cache: ChunkCache,
    /// Cache slot index for each key of `keys` this frame.
    active_slots: Vec<u32>,
    /// World-to-origin chunk transform for each key of `keys` this frame.
    chunk_ats: Vec<Mat4>,
    /// Chunks needing rebuild this frame: `(slot_idx_or_u32_max, index_in_keys, fingerprint)`.
    dirty: Vec<(u32, usize, u64)>,
    /// What stands on the world for others ([`Stands`](crate::Stands)), with the chunk and slot
    /// it draws in: the chunk's row, the slot, the chunk's place in the keys, and how far down
    /// its tile it stands.
    walkers: Vec<((i32, u32, u32, f64), Drawn)>,
    /// The chunks' `over` and `walkers` in the order drawn, after every chunk's lowest ground: slot
    /// by slot across all the chunks of a row of chunks.
    ordered: Vec<Drawn>,
    /// What stands on the world this frame, as it was given.
    stood: Vec<Standing>,
    /// The roofed tiles viewers stand under, which draw as themselves.
    lifted: HashSet<[i64; 2]>,
    /// `lifted`'s tiles sorted by `(row, column)` for per-chunk range digests.
    lifted_sorted: Vec<[i64; 2]>,
    /// The tiles a flood under a roof has yet to look round.
    flood: Vec<[i64; 2]>,
    /// Each world's rooms and their roof drawn lately, by ID, in ID order.
    roofs: Vec<(EntityId, Roofs, u64)>,
    /// The doors walkers pass this frame, which draw open, in order of rows, then columns.
    passing: Vec<[i64; 2]>,
    /// Count of chunk rebuilds, for unit tests.
    #[cfg(test)]
    rebuilds: u64,
}

/// What a chunk draws, as [`Looks::chunk`] builds it.
struct ChunkDrawn {
    /// The lowest level's ground pieces, drawn before every chunk's `over`: they reach half a
    /// tile into the chunks beside it.
    under: Vec<Drawn>,
    /// What's ordered among what stands: ground above the lowest level, cliffs, ramps and
    /// objects, by slot.
    over: Vec<Drawn>,
    /// A row of corners' pieces that draw after the row of tiles above them, until it's drawn.
    late: Vec<Drawn>,
    /// Where each slot's sprites begin in `over`.
    rows: Rows,
}

impl Default for ChunkDrawn {
    fn default() -> Self {
        Self {
            under: Vec::new(),
            over: Vec::new(),
            late: Vec::new(),
            rows: [0; SLOTS + 1],
        }
    }
}

/// Where a chunk's sprites begin in its [`ChunkDrawn`]'s `over`, by the slot they draw in, and
/// where they end. Tile row `y` has three slots, nearest last:
///
/// - `3 y`: the pieces of the corners below the row that draw before it, as each rises no higher
///   in front than behind;
/// - `3 y + 1`: the row's ramps and objects, then what stands on them for others;
/// - `3 y + 2`: the pieces of those corners whose front rises over the row: their ground or cliff
///   in front hides the row's feet.
type Rows = [u32; SLOTS + 1];

/// Slots a chunk's sprites draw in: three a row of tiles.
const SLOTS: usize = 3 * SIDE as usize;

/// An entity's sprite that stands on a tile world, as drawing finds it: where it's placed this
/// frame, in the world, its sprite, tinted, and its ID.
pub(super) struct Standing {
    pub(super) place: DAffine3,
    pub(super) sprite: Sprite,
    pub(super) id: u64,
    /// Whether it lifts the roof over where it stands ([`Peeks`](crate::Peeks)).
    pub(super) peeks: bool,
    /// What takes its unit square to its cell's place round its origin: a baked sheet's, else the
    /// identity.
    pub(super) cell: Mat4,
}

/// A tile's sprite as [`WorldsDrawn`] keeps it: where, its sprite, its world's ID, where it
/// stands, for light, and its corners' shade by their levels.
type Drawn = (Mat4, Sprite, u64, Spot, [f32; 4]);

impl WorldsDrawn {
    /// Starts a frame.
    pub(super) fn begin(&mut self) {
        self.frame += 1;
    }

    /// Ends a frame: drops worlds this frame didn't draw and recycles stale cache slots.
    pub(super) fn finish(&mut self) {
        let frame = self.frame;
        self.worlds.retain(|&(_, _, drawn)| drawn == frame);
        self.roofs.retain(|&(_, _, drawn)| drawn == frame);
        let cutoff = frame.saturating_sub(KEPT_FRAMES);
        let Self { worlds, cache, .. } = self;
        for (idx, slot) in cache.slots.iter_mut().enumerate() {
            if !slot.occupied {
                continue;
            }
            let alive = worlds
                .binary_search_by_key(&slot.key.0, |(it, ..)| *it)
                .is_ok();
            if !alive || slot.last_frame < cutoff {
                cache.index.remove(&slot.key);
                slot.occupied = false;
                slot.drawn.under.clear();
                slot.drawn.over.clear();
                slot.drawn.late.clear();
                slot.drawn.rows = [0; SLOTS + 1];
                cache.free.push(idx as u32);
            }
        }
    }

    /// How many chunks it keeps made, over every world.
    #[cfg(test)]
    pub(super) fn kept(&self) -> usize {
        self.worlds.iter().map(|(_, made, _)| made.len()).sum()
    }

    /// Draws `entity`'s tile world, tinted by `tint`, `seconds` into the run, into `draws`, lit by
    /// `lights` where they light it, with `standing` on it.
    ///
    /// It draws the chunks `view` overlaps, a rectangle from `origin`, seen straight down, at most
    /// 8 chunks each way from the chunk at its middle. Without a view, it draws those within 96
    /// tiles of `origin`. Matrices are from `origin`, each chunk's placed in `f64`, so a world
    /// billions of tiles across draws as precisely far out as at its own origin.
    ///
    /// The chunks seen reach as many rows further down as the highest level drawn and the tallest
    /// cell rise, and half a row further up: those rows' raised tiles, their cells and the corners
    /// above draw in the view. Where tiles join or levels draw, the chunks round those seen are
    /// made too.
    #[expect(clippy::too_many_arguments, reason = "what a world draws by")]
    pub(super) fn draw(
        &mut self,
        world: &World,
        entity: Entity,
        tint: Vec4,
        (origin, view): (DVec3, Option<[Vec2; 2]>),
        (seconds, lights): (f64, &TileLights),
        standing: impl Iterator<Item = Standing>,
        draws: &mut Draws,
    ) {
        let (Some(tiles), Some(id), Ok(placed)) = (
            world.get::<TileWorld>(entity),
            world.id(entity),
            world.global_transform(entity),
        ) else {
            return;
        };
        let generator = Generator::of(world, entity);
        let inverse = placed.matrix.inverse();
        let described = tiles.sheet.and_then(|sheet| world.assets().sheet(sheet));
        let looks = Looks::new(tiles, described, tint, seconds);
        // Rows further down whose tiles may draw in the view: raised, and rising as tall as the
        // tallest cell. A tile's cell reaches half a tile above its middle.
        let crown = looks
            .cells
            .standing
            .transform_point3(Vec3::new(0.0, 0.5, 0.0));
        let rising = crown.y - 0.5;
        let highest = match looks.levels {
            true => generator.map_or(0, levels),
            false => 0,
        };
        // A room's roof draws a row's tiles as many rows up as it's high.
        let grid = world.get::<PathGrid>(entity).is_some();
        let room_roof = tiles.room_roof.as_ref().filter(|_| grid);
        let raised = room_roof.map_or(0.0, |roof| roof_height(roof.height));
        let below =
            f64::from(highest) + f64::from(rising.max(0.0)).ceil() + f64::from(raised).ceil();
        self.keys.clear();
        match view {
            Some([least, most]) => {
                let corners = [
                    DVec2::new(f64::from(least.x), f64::from(least.y)),
                    DVec2::new(f64::from(most.x), f64::from(least.y)),
                    DVec2::new(f64::from(least.x), f64::from(most.y)),
                    DVec2::new(f64::from(most.x), f64::from(most.y)),
                ];
                let corners = corners.map(|at| local_tile(&inverse, origin.truncate() + at));
                seen(corners, [0.5, below], &mut self.keys);
            }
            None => around(
                local_tile(&inverse, origin.truncate()),
                UNCULLED,
                &mut self.keys,
            ),
        }
        let keys = std::mem::take(&mut self.keys);
        // A chunk's joins and levels read the tiles round it. Those no made chunk holds would be
        // made one at a time, every frame, so the chunks round those drawn are made too.
        let wanted = match looks.neighbors {
            true => {
                ringed(&keys, &mut self.ringed);
                &self.ringed
            }
            false => &keys,
        };
        let made = &*made_for(&mut self.worlds, self.frame, (id, generator), wanted);
        self.stood.clear();
        self.stood.extend(standing);
        let tile_of = |standing: &Standing| {
            TileWorld::tile_at(
                inverse
                    .transform_point3(standing.place.translation)
                    .truncate(),
            )
        };
        // Doors that walkers pass, or that what stands on the world stands on, draw open.
        self.passing.clear();
        if looks.opens_any {
            world.doors_passed(entity, &mut self.passing);
            self.passing.extend(self.stood.iter().filter_map(tile_of));
            (self.passing).sort_unstable_by_key(|&[column, row]| (row, column));
            self.passing.dedup();
        }
        let roofs = match room_roof {
            Some(roof) => {
                let at = self.roofs.binary_search_by_key(&id, |(it, ..)| *it);
                let at = at.unwrap_or_else(|at| {
                    let roofs = Roofs::new(entity);
                    (self.roofs).insert(at, (id, roofs, self.frame));
                    at
                });
                let (_, roofs, drawn) = &mut self.roofs[at];
                if roofs.entity() != entity {
                    *roofs = Roofs::new(entity);
                }
                *drawn = self.frame;
                let viewers = self.stood.iter().filter(|standing| standing.peeks);
                roofs.frame(world, roof, &keys, viewers.filter_map(tile_of));
                let tile = looks.lookup.tile(one(&roof.symbol).unwrap_or('\0'));
                tile.map(|tile| (&self.roofs[at].1, tile, raised))
            }
            None => None,
        };
        self.lifted.clear();
        if looks.roofed_any {
            for standing in self.stood.iter().filter(|standing| standing.peeks) {
                let local = inverse
                    .transform_point3(standing.place.translation)
                    .truncate();
                if let Some(tile) = TileWorld::tile_at(local) {
                    looks.lift(made, tile, &mut self.lifted, &mut self.flood);
                }
            }
        }
        self.lifted_sorted.clear();
        if !self.lifted.is_empty() {
            self.lifted_sorted.extend(self.lifted.iter().copied());
            self.lifted_sorted
                .sort_unstable_by_key(|&[column, row]| (row, column));
        }
        let looks = Looks {
            lifted: Some(&self.lifted),
            passing: &self.passing,
            room_roof: roofs,
            ..looks
        };
        let world_digest = world_look_digest(
            generator,
            tiles,
            looks.lookup.digest(),
            looks.color,
            room_roof,
            described,
        );
        let anim_digest = world_anim_digest(tiles, looks.lookup.has_animated(), seconds);
        self.active_slots.clear();
        self.chunk_ats.clear();
        self.dirty.clear();
        let mut has_misses = false;
        // Pass 1a: stamp all cache hits with this frame before any eviction runs.
        for (key_idx, &key) in keys.iter().enumerate() {
            let [column, row] = chunk_corner(key);
            let corner = DVec3::new(column as f64, -(row as f64), 0.0);
            let at = from_origin(placed.matrix * DAffine3::from_translation(corner), origin);
            self.chunk_ats.push(at);
            let fp = chunk_fingerprint(
                world_digest,
                tiles,
                &looks,
                &self.lifted_sorted,
                key,
                [column, row],
            );
            if let Some(&slot) = self.cache.index.get(&(id, key)) {
                let entry = &mut self.cache.slots[slot as usize];
                entry.last_frame = self.frame;
                self.active_slots.push(slot);
                let valid = entry.built
                    && entry.fingerprint == fp
                    && (!entry.has_animated || entry.anim_digest == anim_digest);
                if !valid {
                    self.dirty.push((slot, key_idx, fp));
                }
            } else {
                has_misses = true;
                self.active_slots.push(u32::MAX);
                self.dirty.push((u32::MAX, key_idx, fp));
            }
        }
        // Pass 1b: claim free, evicted, or new slots for cache misses.
        if has_misses {
            for entry in &mut self.dirty {
                if entry.0 != u32::MAX {
                    continue;
                }
                let key_idx = entry.1;
                let key = keys[key_idx];
                let cache_key = (id, key);
                let slot = if let Some(slot) = self.cache.free.pop() {
                    let s = &mut self.cache.slots[slot as usize];
                    s.key = cache_key;
                    s.built = false;
                    s.last_frame = self.frame;
                    s.occupied = true;
                    slot
                } else if self.cache.index.len() >= MOST_KEPT
                    && let Some(slot) = self
                        .cache
                        .slots
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| s.occupied && s.last_frame + 1 < self.frame)
                        .min_by_key(|(_, s)| s.last_frame)
                        .map(|(i, _)| i as u32)
                {
                    let s = &mut self.cache.slots[slot as usize];
                    self.cache.index.remove(&s.key);
                    s.drawn.under.clear();
                    s.drawn.over.clear();
                    s.drawn.late.clear();
                    s.drawn.rows = [0; SLOTS + 1];
                    s.key = cache_key;
                    s.built = false;
                    s.last_frame = self.frame;
                    s.occupied = true;
                    slot
                } else {
                    let slot = self.cache.slots.len() as u32;
                    self.cache.slots.push(CacheSlot {
                        key: cache_key,
                        fingerprint: 0,
                        anim_digest: 0,
                        has_animated: false,
                        built: false,
                        last_frame: self.frame,
                        occupied: true,
                        drawn: ChunkDrawn::default(),
                    });
                    // Keep `free` able to hold every slot so `finish()` never allocates.
                    if self.cache.free.capacity() < self.cache.slots.len() {
                        let need = self.cache.slots.len() - self.cache.free.len();
                        self.cache.free.reserve(need);
                    }
                    slot
                };
                self.cache.index.insert(cache_key, slot);
                self.active_slots[key_idx] = slot;
                entry.0 = slot;
            }
        }
        if !self.dirty.is_empty() {
            #[cfg(test)]
            {
                self.rebuilds += self.dirty.len() as u64;
            }
            self.dirty.sort_unstable_by_key(|&(slot, ..)| slot);
            let build = |key_idx: usize, fp: u64, slot: &mut CacheSlot| {
                let key = keys[key_idx];
                let chunk = &mut slot.drawn;
                chunk.under.clear();
                chunk.over.clear();
                let Some(layers) = made.get(key) else {
                    chunk.rows = [0; SLOTS + 1];
                    slot.built = false;
                    slot.has_animated = false;
                    return;
                };
                let corner = chunk_corner(key);
                let edits = [tiles.edits.chunk(key), tiles.floors.chunk(key)];
                let (rows, has_animated) = looks.chunk(
                    (made, layers, edits),
                    corner,
                    id,
                    [&mut chunk.under, &mut chunk.over, &mut chunk.late],
                );
                chunk.rows = rows;
                slot.fingerprint = fp;
                slot.anim_digest = anim_digest;
                slot.has_animated = has_animated;
                slot.built = true;
            };
            build_dirty(&mut self.cache.slots, 0, &self.dirty, &build);
        }
        // What stands on the world for others, raised to the ground under it.
        self.walkers.clear();
        let up = placed.matrix.matrix3.y_axis.as_vec3();
        let top = (made.maker().filter(|_| looks.levels)).map_or(0, Maker::levels);
        for &Standing {
            place,
            sprite,
            id,
            cell,
            ..
        } in &self.stood
        {
            let local = inverse.transform_point3(place.translation).truncate();
            let Some(tile) = TileWorld::tile_at(local) else {
                continue;
            };
            if (looks.roofed_any && looks.under_roof(made, tile)) || looks.room_hides(tile) {
                continue;
            }
            let Some((key, _)) = chunk_of(tile) else {
                continue;
            };
            let Ok(index) = keys.binary_search_by_key(&[key[1], key[0]], |&[x, y]| [y, x]) else {
                continue;
            };
            let (height, level) = looks.height(made, tile, local);
            let mut at = from_origin(place, origin);
            at.w_axis += (up * height as f32).extend(0.0);
            let at = at * cell;
            let slot = 3 * tile[1].rem_euclid(i64::from(SIDE)) as u32 + 1;
            let down = -local.y - tile[1] as f64;
            let shade = [looks.shade_of(top, level); 4];
            let drawn = (at, sprite, id, Spot::Tile(tile), shade);
            self.walkers
                .push(((key[1], slot, index as u32, down), drawn));
        }
        // Sprites at one place draw in their IDs' order, so a tie's order holds from frame to frame.
        (self.walkers).sort_unstable_by(|(a, drawn_a), (b, drawn_b)| {
            (a.0, a.1, a.2)
                .cmp(&(b.0, b.1, b.2))
                .then(a.3.total_cmp(&b.3))
                .then(drawn_a.2.cmp(&drawn_b.2))
        });
        self.ordered.clear();
        order(
            &keys,
            &self.active_slots,
            &self.cache.slots,
            &self.chunk_ats,
            &self.walkers,
            &mut self.ordered,
        );
        self.keys = keys;
        self.walkers.clear();
        let unders: usize = self
            .active_slots
            .iter()
            .map(|&slot| self.cache.slots[slot as usize].drawn.under.len())
            .sum();
        let count = unders + self.ordered.len();
        let sprites = (
            &self.active_slots[..],
            &self.cache.slots[..],
            &self.chunk_ats[..],
            &self.ordered[..],
        );
        let shaded =
            |light: [Vec3; 4], shade: [f32; 4]| std::array::from_fn(|at| light[at] * shade[at]);
        let fill = |slots: SpriteSlots<'_>| match (lights.map(id.get()), looks.shades()) {
            (Some(lit), _) => fill_all(
                sprites,
                slots,
                &|slots, slot, &(at, sprite, id, spot, shade)| {
                    let light = shaded(lights.shade(lit, spot), shade);
                    slots.set_shaded(slot, at, &sprite, light, id)
                },
            ),
            (None, true) => fill_all(
                sprites,
                slots,
                &|slots, slot, &(at, sprite, id, _, shade)| {
                    slots.set_shaded(slot, at, &sprite, shade.map(Vec3::splat), id)
                },
            ),
            (None, false) => fill_all(sprites, slots, &|slots, slot, &(at, sprite, id, ..)| {
                slots.set(slot, at, &sprite, id);
            }),
        };
        if super::tile_map::filter_tiles(described, tiles.sampler)
            && !looks.ground
            && !looks.levels
            && looks.room_roof.is_none()
            && self.stood.is_empty()
        {
            draws.fill_tiles(count, fill);
        } else {
            fill(draws.sprite_slots(count));
        }
        self.ordered.clear();
    }

    /// The chunks of the world of ID `id`, made by `generator`, once each of `keys` is made, as
    /// [`draw`](Self::draw) keeps them: so tile light reads the chunks drawing draws.
    pub(super) fn made(
        &mut self,
        id: EntityId,
        generator: Option<Generator<'_>>,
        keys: &[ChunkKey],
    ) -> &Made {
        made_for(&mut self.worlds, self.frame, (id, generator), keys)
    }
}

/// World `id`'s chunks of `worlds`, made by `generator`, once each of `keys` is made and stamped
/// with `frame`, and those not wanted for [`KEPT_FRAMES`] dropped.
fn made_for<'w>(
    worlds: &'w mut Vec<(EntityId, Made, u64)>,
    frame: u64,
    (id, generator): (EntityId, Option<Generator<'_>>),
    keys: &[ChunkKey],
) -> &'w mut Made {
    let at = worlds.binary_search_by_key(&id, |(it, ..)| *it);
    let at = at.unwrap_or_else(|at| {
        worlds.insert(at, (id, Made::default(), frame));
        at
    });
    let (_, made, drawn) = &mut worlds[at];
    *drawn = frame;
    made.renew(generator);
    made.want(keys, frame, MOST_KEPT.max(keys.len()));
    made.drop_before(frame.saturating_sub(KEPT_FRAMES));
    made
}

/// Splitmix64 incremental hasher for chunk cache fingerprints.
struct Hasher(u64);

impl Hasher {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn word(&mut self, word: u64) {
        self.0 = mix(self.0 ^ word);
    }

    fn text(&mut self, text: &str) {
        self.word(text.len() as u64);
        for &byte in text.as_bytes() {
            self.word(u64::from(byte));
        }
    }

    fn tile(&mut self, tile: &Tile) {
        self.text(&tile.symbol);
        self.word(u64::from(tile.cell) << 32 | u64::from(tile.variants));
        self.word(u64::from(tile.frames) << 32 | u64::from(tile.rate.to_bits()));
        self.word(
            u64::from(tile.glow.to_bits()) << 32
                | u64::from(tile.solid) << 8
                | u64::from(tile.joins as u8),
        );
        self.text(&tile.joins_with);
        self.text(&tile.under);
    }

    fn option_texture(&mut self, texture: Option<Texture>) {
        match texture {
            None => self.word(0),
            Some(texture) => {
                self.word(1);
                self.word(u64::from(texture.index()));
            }
        }
    }

    fn finish(self) -> u64 {
        self.0
    }
}

/// Whether `tile` animates across frames over time.
fn is_animated(tile: &Tile) -> bool {
    tile.frames > 1 && tile.rate > 0.0 && tile.rate.is_finite()
}

/// Fingerprint of a world's look inputs shared by all its chunks this frame.
fn world_look_digest(
    generator: Option<Generator<'_>>,
    tiles: &TileWorld,
    legend_digest: u64,
    color: Vec4,
    room_roof: Option<&RoomRoof>,
    described: Option<&Described>,
) -> u64 {
    let mut h = Hasher::new(0x6a09_e667_f3bc_c909);
    match generator {
        None => h.word(0),
        Some(Generator::Side(side)) => {
            h.word(1);
            h.word(side.digest());
        }
        Some(Generator::Terrain(terrain)) => {
            h.word(2);
            h.word(terrain.digest());
        }
    }
    h.option_texture(tiles.sheet);
    h.word(u64::from(tiles.columns) << 32 | u64::from(tiles.rows));
    h.word(u64::from(color.x.to_bits()) << 32 | u64::from(color.y.to_bits()));
    h.word(u64::from(color.z.to_bits()) << 32 | u64::from(color.w.to_bits()));
    h.word(u64::from(tiles.sampler.index()) << 32 | u64::from(tiles.level_shade.to_bits()));
    h.word(legend_digest);
    match &tiles.cliffs {
        None => h.word(0),
        Some(tile) => {
            h.word(1);
            h.tile(tile);
        }
    }
    match &tiles.ramps {
        None => h.word(0),
        Some(tile) => {
            h.word(1);
            h.tile(tile);
        }
    }
    h.word(tiles.roofs.len() as u64);
    for roof in &tiles.roofs {
        h.text(&roof.over);
        h.text(&roof.symbol);
    }
    match room_roof {
        None => h.word(0),
        Some(roof) => {
            h.word(1);
            h.text(&roof.symbol);
            h.word(u64::from(roof.eaves) << 32 | u64::from(roof_height(roof.height).to_bits()));
        }
    }
    h.word(tiles.open_doors.len() as u64);
    for door in &tiles.open_doors {
        h.text(&door.over);
        h.text(&door.symbol);
    }
    match described {
        None => h.word(0),
        Some(described) => {
            h.word(1);
            let cells = &described.cells;
            h.word(u64::from(cells.size[0]) << 32 | u64::from(cells.size[1]));
            h.word(u64::from(cells.cell[0]) << 32 | u64::from(cells.cell[1]));
            h.word(u64::from(cells.gutter) << 32 | u64::from(cells.columns));
            h.word(u64::from(cells.tiles[0].to_bits()) << 32 | u64::from(cells.tiles[1].to_bits()));
            h.word(u64::from(cells.pivot[0].to_bits()) << 32 | u64::from(cells.pivot[1].to_bits()));
            h.word(u64::from(cells.normal) | (u64::from(cells.surface) << 1));
            h.option_texture(described.normal);
            h.option_texture(described.surface);
        }
    }
    h.finish()
}

/// Digest of the discrete animation frames of every animated tile in `tiles` at `seconds`.
fn world_anim_digest(tiles: &TileWorld, legend_animated: bool, seconds: f64) -> u64 {
    let mut h = Hasher::new(0x9b05_688c_2b3e_6c1f);
    let legend_len = tiles.legend.len();
    if legend_animated {
        for (idx, tile) in tiles.legend.iter().enumerate() {
            if is_animated(tile) {
                let frame =
                    ((seconds * f64::from(tile.rate)) as u64 % u64::from(tile.frames)) as u32;
                h.word(idx as u64);
                h.word(u64::from(frame));
            }
        }
    }
    for (offset, tile) in tiles.cliffs.iter().chain(&tiles.ramps).enumerate() {
        if is_animated(tile) {
            let frame = ((seconds * f64::from(tile.rate)) as u64 % u64::from(tile.frames)) as u32;
            h.word((legend_len + offset) as u64);
            h.word(u64::from(frame));
        }
    }
    h.finish()
}

/// Digest of tiles from `sorted` (ordered by `(row, column)`) overlapping the 1-tile halo around
/// the chunk at `corner`. Returns `0` when empty or disjoint.
fn range_digest(sorted: &[[i64; 2]], corner: [i64; 2]) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let min_c = corner[0].saturating_sub(1);
    let max_c = corner[0].saturating_add(i64::from(SIDE));
    let min_r = corner[1].saturating_sub(1);
    let max_r = corner[1].saturating_add(i64::from(SIDE));
    let start = sorted.partition_point(|&[_, r]| r < min_r);
    let mut state = 0u64;
    for &[c, r] in &sorted[start..] {
        if r > max_r {
            break;
        }
        if c >= min_c && c <= max_c {
            state = mix(state ^ c as u64);
            state = mix(state ^ r as u64);
        }
    }
    state
}

/// Per-chunk invalidation fingerprint seeded with `world_digest`.
fn chunk_fingerprint(
    world_digest: u64,
    tiles: &TileWorld,
    looks: &Looks<'_>,
    lifted_sorted: &[[i64; 2]],
    key: ChunkKey,
    corner: [i64; 2],
) -> u64 {
    let mut h = Hasher::new(world_digest);
    let has_edits = !tiles.edits.is_empty();
    let has_floors = !tiles.floors.is_empty();
    h.word(if has_edits {
        tiles.edits.digest_of(key)
    } else {
        0
    });
    h.word(if has_floors {
        tiles.floors.digest_of(key)
    } else {
        0
    });
    if looks.neighbors {
        for [dx, dy] in AROUND {
            let (ed, fl) = match (key[0].checked_add(dx), key[1].checked_add(dy)) {
                (Some(nx), Some(ny)) => {
                    let nkey = [nx, ny];
                    let ed = if has_edits {
                        tiles.edits.digest_of(nkey)
                    } else {
                        0
                    };
                    let fl = if has_floors {
                        tiles.floors.digest_of(nkey)
                    } else {
                        0
                    };
                    (ed, fl)
                }
                _ => (0, 0),
            };
            h.word(ed);
            h.word(fl);
        }
    }
    h.word(range_digest(looks.passing, corner));
    h.word(range_digest(lifted_sorted, corner));
    if let Some((roofs, ..)) = looks.room_roof {
        h.word(roofs.mask_digest(key));
        for [dx, dy] in AROUND {
            let digest = match (key[0].checked_add(dx), key[1].checked_add(dy)) {
                (Some(nx), Some(ny)) => roofs.mask_digest([nx, ny]),
                _ => 0,
            };
            h.word(digest);
        }
        h.word(range_digest(roofs.lifted_sorted(), corner));
    }
    h.finish()
}

/// Runs `build` on each dirty `(slot, key_idx, fp)` entry in `dirty` (sorted by strictly ascending
/// `slot`), splitting `slots` (which begins at cache index `base`) in two for `jobs::join` without
/// allocating.
fn build_dirty(
    slots: &mut [CacheSlot],
    base: usize,
    dirty: &[(u32, usize, u64)],
    build: &(impl Fn(usize, u64, &mut CacheSlot) + Sync),
) {
    match dirty {
        [] => {}
        &[(slot, key_idx, fp)] => {
            let _zone = gg_core::zone!("tile chunk");
            build(key_idx, fp, &mut slots[slot as usize - base]);
        }
        _ => {
            let mid = dirty.len() / 2;
            let (dirty_a, dirty_b) = dirty.split_at(mid);
            let split = dirty_b[0].0 as usize - base;
            let (slots_a, slots_b) = slots.split_at_mut(split);
            let base_b = base + split;
            jobs::join(
                || build_dirty(slots_a, base, dirty_a, build),
                || build_dirty(slots_b, base_b, dirty_b, build),
            );
        }
    }
}

/// Runs `fill` on each sprite of the active chunks' `under` and `ordered` with `slots` and its
/// slot, in the order drawn: every chunk's `under` (composed with its chunk transform), then
/// `ordered`. Past the draws' cap, `slots` has room for only the first sprites.
fn fill_all(
    (active, cache, ats, ordered): (&[u32], &[CacheSlot], &[Mat4], &[Drawn]),
    slots: SpriteSlots<'_>,
    fill: &(impl Fn(&mut SpriteSlots<'_>, usize, &Drawn) + Sync),
) {
    let unders: usize = active
        .iter()
        .map(|&slot| cache[slot as usize].drawn.under.len())
        .sum();
    let unders = unders.min(slots.len());
    let (under, rest) = slots.split_at(unders);
    let ordered = &ordered[..rest.len()];
    jobs::join(
        || fill_unders(active, cache, ats, under, fill),
        || fill_slots(ordered, rest, fill),
    );
}

/// Runs `fill` on each active chunk's `under` sprites composed with its chunk transform `at`, in
/// turn. `slots` may have room for only the first.
///
/// Splits the chunks in two, for two jobs, until a job has a chunk.
fn fill_unders(
    active: &[u32],
    cache: &[CacheSlot],
    ats: &[Mat4],
    slots: SpriteSlots<'_>,
    fill: &(impl Fn(&mut SpriteSlots<'_>, usize, &Drawn) + Sync),
) {
    match active {
        [] => {}
        &[slot] => {
            let under = &cache[slot as usize].drawn.under;
            fill_local_slots(&under[..slots.len()], ats[0], slots, fill);
        }
        _ => {
            let mid = active.len() / 2;
            let unders: usize = active[..mid]
                .iter()
                .map(|&slot| cache[slot as usize].drawn.under.len())
                .sum();
            let unders = unders.min(slots.len());
            let (slots_a, slots_b) = slots.split_at(unders);
            let (active_a, active_b) = active.split_at(mid);
            let (ats_a, ats_b) = ats.split_at(mid);
            jobs::join(
                || fill_unders(active_a, cache, ats_a, slots_a, fill),
                || fill_unders(active_b, cache, ats_b, slots_b, fill),
            );
        }
    }
}

/// Runs `fill` on each chunk-local sprite of `sprites`, composed with `at`, into `slots`.
///
/// Splits sprites in two at a multiple of [`ROWS`], for two jobs, until runs are that many or
/// fewer.
fn fill_local_slots(
    sprites: &[Drawn],
    at: Mat4,
    mut slots: SpriteSlots<'_>,
    fill: &(impl Fn(&mut SpriteSlots<'_>, usize, &Drawn) + Sync),
) {
    let len = sprites.len();
    if len <= ROWS {
        let _zone = (len == ROWS).then(|| gg_core::zone!("tile sprites"));
        for (slot, &(local, sprite, id, spot, shade)) in sprites.iter().enumerate() {
            let drawn = (at * local, sprite, id, spot, shade);
            fill(&mut slots, slot, &drawn);
        }
        return;
    }
    let mid = len.div_ceil(ROWS) / 2 * ROWS;
    let (slots_a, slots_b) = slots.split_at(mid);
    let (sprites_a, sprites_b) = sprites.split_at(mid);
    jobs::join(
        || fill_local_slots(sprites_a, at, slots_a, fill),
        || fill_local_slots(sprites_b, at, slots_b, fill),
    );
}

/// Runs `fill` on each of `sprites` with `slots` and its slot, the one in its place.
///
/// Splits sprites in two at a multiple of [`ROWS`], for two jobs, until runs are that many or
/// fewer.
fn fill_slots(
    sprites: &[Drawn],
    mut slots: SpriteSlots<'_>,
    fill: &(impl Fn(&mut SpriteSlots<'_>, usize, &Drawn) + Sync),
) {
    let len = sprites.len();
    if len <= ROWS {
        let _zone = (len == ROWS).then(|| gg_core::zone!("tile sprites"));
        for (slot, drawn) in sprites.iter().enumerate() {
            fill(&mut slots, slot, drawn);
        }
        return;
    }
    let mid = len.div_ceil(ROWS) / 2 * ROWS;
    let (slots_a, slots_b) = slots.split_at(mid);
    let (sprites_a, sprites_b) = sprites.split_at(mid);
    jobs::join(
        || fill_slots(sprites_a, slots_a, fill),
        || fill_slots(sprites_b, slots_b, fill),
    );
}

/// What stands on a world for others, by where it draws: its chunk's row, its slot, its chunk's
/// place in the keys, how far down its tile it stands; then its sprite.
type Walker = ((i32, u32, u32, f64), Drawn);

/// Pushes active chunks' `over` sprites (composed with each chunk's transform) onto `ordered`
/// nearest last: slot by slot ([`Rows`]), each slot across the chunks of its row of chunks, a
/// chunk each of `keys`, rows of chunks first. Each of `walkers` (already world-space), in the
/// order they draw, follows its chunk's slot.
fn order(
    keys: &[ChunkKey],
    active: &[u32],
    cache: &[CacheSlot],
    ats: &[Mat4],
    walkers: &[Walker],
    ordered: &mut Vec<Drawn>,
) {
    let mut walkers = walkers.iter().peekable();
    let mut first = 0;
    while first < keys.len() {
        let row = keys[first][1];
        let last = (first..keys.len())
            .find(|&at| keys[at][1] != row)
            .unwrap_or(keys.len());
        for slot in 0..SLOTS {
            for index in first..last {
                let chunk = &cache[active[index] as usize].drawn;
                let at = ats[index];
                let [from, to] = [chunk.rows[slot], chunk.rows[slot + 1]].map(|i| i as usize);
                ordered.extend(chunk.over[from..to].iter().map(
                    |&(local, sprite, id, spot, shade)| (at * local, sprite, id, spot, shade),
                ));
                let here = (row, slot as u32, index as u32);
                while let Some((_, drawn)) =
                    walkers.next_if(|((row, slot, index, _), _)| (*row, *slot, *index) == here)
                {
                    ordered.push(*drawn);
                }
            }
        }
        first = last;
    }
}

/// Puts into `ringed` each of `keys` and the 8 chunks round it, once each.
fn ringed(keys: &[ChunkKey], ringed: &mut Vec<ChunkKey>) {
    ringed.clear();
    for &[column, row] in keys {
        for row in row.saturating_sub(1)..=row.saturating_add(1) {
            for column in column.saturating_sub(1)..=column.saturating_add(1) {
                ringed.push([column, row]);
            }
        }
    }
    ringed.sort_unstable();
    ringed.dedup();
}

/// Pushes onto `keys` the chunks overlapping the quadrilateral of `corners`, columns and rows of
/// tiles, reaching `above` rows further up and `below` further down, at most [`MOST_REACH`] each
/// way from the chunk at its middle, rows first.
fn seen(corners: [DVec2; 4], [above, below]: [f64; 2], keys: &mut Vec<ChunkKey>) {
    let least = corners
        .iter()
        .fold(DVec2::INFINITY, |least, &at| least.min(at))
        - DVec2::new(0.0, above);
    let most = corners
        .iter()
        .fold(DVec2::NEG_INFINITY, |most, &at| most.max(at))
        + DVec2::new(0.0, below);
    if !(least.is_finite() && most.is_finite()) {
        return;
    }
    let side = f64::from(SIDE);
    let middle = ((least + most) / 2.0 / side).floor();
    let reach = f64::from(MOST_REACH);
    let chunk = |at: f64, middle: f64| (at / side).floor().clamp(middle - reach, middle + reach);
    let fits = |at: f64| (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&at);
    let [left, right] = [chunk(least.x, middle.x), chunk(most.x, middle.x)];
    let [top, bottom] = [chunk(least.y, middle.y), chunk(most.y, middle.y)];
    if !(fits(left) && fits(right) && fits(top) && fits(bottom)) {
        return;
    }
    for row in top as i32..=bottom as i32 {
        for column in left as i32..=right as i32 {
            keys.push([column, row]);
        }
    }
}

/// Tiles across and down a chunk with a tile round it, as joined tiles read their neighbors.
const RING: usize = SIDE as usize + 2;

/// How a world's tiles look this frame.
struct Looks<'w> {
    lookup: Lookup<'w>,
    tiles: &'w TileWorld,
    cells: Cells<'w>,
    color: Vec4,
    seconds: f64,
    /// Whether any tile joins its neighbors or is ground, or levels draw, so the tiles round a
    /// chunk are read.
    neighbors: bool,
    ground: bool,
    /// Whether cliffs or ramps draw.
    levels: bool,
    /// Each ASCII character's roof's character, 0 for none ([`Roof`](crate::Roof)).
    roofs: [u8; 128],
    /// Whether any character is roofed.
    roofed_any: bool,
    /// The roofed tiles that draw as themselves, viewers standing under them.
    lifted: Option<&'w HashSet<[i64; 2]>>,
    /// Each ASCII door character's open look's character, 0 for none
    /// ([`OpenDoor`](crate::OpenDoor)).
    opens: [u8; 128],
    /// Whether any door has an open look.
    opens_any: bool,
    /// The doors walkers pass this frame, in order of rows, then columns.
    passing: &'w [[i64; 2]],
    /// The roof over rooms: what it covers this frame, the tile it draws as, and how many tiles
    /// up ([`RoomRoof`]).
    room_roof: Option<(&'w Roofs, &'w Tile, f32)>,
}

impl<'w> Looks<'w> {
    /// Whether levels shade what's drawn.
    fn shades(&self) -> bool {
        self.levels && self.tiles.level_shade > 0.0
    }

    fn new(
        tiles: &'w TileWorld,
        described: Option<&'w Described>,
        tint: Vec4,
        seconds: f64,
    ) -> Self {
        let lookup = tiles.lookup();
        let ground = lookup.has_ground();
        let levels = tiles.cliffs.is_some() || tiles.ramps.is_some();
        let sides = lookup.has_sides();
        // Last to first, so the first that names a character counts.
        let table = |pairs: &mut dyn DoubleEndedIterator<Item = (&str, &str)>| {
            let mut table = [0; 128];
            for (over, symbol) in pairs.rev() {
                let Some(symbol) = one(symbol) else {
                    continue;
                };
                let over = over.chars().filter(char::is_ascii);
                over.for_each(|at| table[at as usize] = u8::try_from(symbol).unwrap_or(0));
            }
            table
        };
        let roofs = table(&mut tiles.roofs.iter().map(|roof| (&*roof.over, &*roof.symbol)));
        let opens = table(&mut (tiles.open_doors.iter()).map(|door| (&*door.over, &*door.symbol)));
        Self {
            lookup,
            tiles,
            cells: Cells::new(tiles.sheet, [tiles.columns, tiles.rows], described),
            color: tiles.color * tint,
            seconds,
            neighbors: ground || levels || sides,
            ground,
            levels,
            roofed_any: roofs.iter().any(|&roof| roof != 0),
            roofs,
            lifted: None,
            opens_any: opens.iter().any(|&open| open != 0),
            opens,
            passing: &[],
            room_roof: None,
        }
    }

    /// The character an open door of `symbol` draws as, if it has an open look.
    fn open(&self, symbol: char) -> Option<char> {
        let open = *self.opens.get(symbol as usize)?;
        (open != 0).then_some(char::from(open))
    }

    /// Whether a room's roof no viewer lifts hides what stands at `at`.
    fn room_hides(&self, at: [i64; 2]) -> bool {
        (self.room_roof).is_some_and(|(roofs, ..)| roofs.bits(at) & HIDES != 0)
    }

    /// The character `symbol`'s roof draws as, if it's roofed.
    fn roof(&self, symbol: char) -> Option<char> {
        let roof = *self.roofs.get(symbol as usize)?;
        (roof != 0).then_some(char::from(roof))
    }

    /// The roof over a tile of `symbol` and `floor`: its character's, else its floor's.
    fn roof_over(&self, symbol: char, floor: char) -> Option<char> {
        self.roof(symbol).or_else(|| self.roof(floor))
    }

    /// The character the tile of `symbol` and `floor` at `at`, a column and row, draws as if its
    /// roof draws: the roof's, unless a viewer has lifted it.
    fn roofed(&self, symbol: char, floor: char, at: [i64; 2]) -> Option<char> {
        let roof = self.roof_over(symbol, floor)?;
        (!self.lifted.is_some_and(|lifted| lifted.contains(&at))).then_some(roof)
    }

    /// Whether the tile at `at` is under a roof no viewer has lifted.
    fn under_roof(&self, made: &Made, at: [i64; 2]) -> bool {
        let symbol = self.symbol(made, at).0;
        self.roofed(symbol, self.floor(at), at).is_some()
    }

    /// The floor laid at `at`, a column and row: [`NO_FLOOR`] for none.
    fn floor(&self, at: [i64; 2]) -> char {
        self.tiles.floor(at).unwrap_or(NO_FLOOR)
    }

    /// Puts into `lifted` the roofed tiles a viewer on `tile` stands under: those joined to it by
    /// sides through roofed tiles that aren't solid, and the solid ones beside them or at their
    /// corners, up to [`MOST_LIFTED`]. `flood` is its scratch.
    fn lift(
        &self,
        made: &Made,
        tile: [i64; 2],
        lifted: &mut HashSet<[i64; 2]>,
        flood: &mut Vec<[i64; 2]>,
    ) {
        // Whether the tile at `at` is roofed, and if it is, whether it's open: not solid.
        let open = |at: [i64; 2]| {
            let symbol = self.symbol(made, at).0;
            let solid = self.lookup.tile(symbol).is_some_and(|tile| tile.solid);
            self.roof_over(symbol, self.floor(at)).map(|_| !solid)
        };
        if open(tile) != Some(true) || !lifted.insert(tile) {
            return;
        }
        flood.clear();
        flood.push(tile);
        let mut count = 1;
        // The sides first, then the diagonals, which lift only walls: a room's corners.
        let around = [
            [0, -1],
            [1, 0],
            [0, 1],
            [-1, 0],
            [1, -1],
            [1, 1],
            [-1, 1],
            [-1, -1],
        ];
        while let Some([column, row]) = flood.pop() {
            for (index, [dx, dy]) in around.into_iter().enumerate() {
                if count >= MOST_LIFTED {
                    return;
                }
                let near = [column + dx, row + dy];
                let (Some(open), side) = (open(near), index < 4) else {
                    continue;
                };
                if (side || !open) && lifted.insert(near) {
                    count += 1;
                    if open {
                        flood.push(near);
                    }
                }
            }
        }
    }

    /// The character at `at`, a column and row, and its made byte: its edit, else its chunk's
    /// made tile where `made` holds it, else what its maker makes there. A byte of 0 without a
    /// maker.
    fn symbol(&self, made: &Made, at: [i64; 2]) -> (char, u8) {
        let Some((key, place)) = chunk_of(at) else {
            return (' ', 0);
        };
        let edited = self.tiles.edits.get(key, place);
        let (Some(maker), layers) = (made.maker(), made.get(key)) else {
            return (edited.unwrap_or(' '), 0);
        };
        // Bytes only where levels draw: a byte reads its neighbors' levels.
        let byte = match layers {
            Some(layers) => Some(layers[usize::from(place)]),
            None if self.levels => Some(maker.byte_at(at[0], at[1])),
            None => None,
        };
        let symbol = edited.unwrap_or_else(|| match byte {
            Some(byte) => maker.symbol_of(byte),
            None => maker.symbol_at(at[0], at[1]),
        });
        (symbol, byte.unwrap_or(0))
    }

    /// How high what stands at `local`, on tile `tile`, stands in tiles, and its tile's level:
    /// its tile's level, or on a ramp, rising across it toward the side it climbs. 0 where levels
    /// don't draw.
    fn height(&self, made: &Made, tile: [i64; 2], local: DVec2) -> (f64, u8) {
        let Some(maker) = made.maker().filter(|_| self.levels) else {
            return (0.0, 0);
        };
        let level = |at: [i64; 2]| maker.level_of(self.symbol(made, at).1);
        let byte = self.symbol(made, tile).1;
        let here = maker.level_of(byte);
        let [column, row] = tile;
        let sides = [
            [column, row - 1],
            [column + 1, row],
            [column, row + 1],
            [column - 1, row],
        ];
        let up = (maker.slope_of(byte) == Slope::Ramp)
            .then(|| (0..4).find(|&side| level(sides[side]) > here))
            .flatten();
        let Some(up) = up else {
            return (f64::from(here), here);
        };
        // How far across the tile, from its left, and up it, from its front.
        let across = local.x - column as f64;
        let back = local.y + row as f64 + 1.0;
        let climbed = [back, across, 1.0 - back, 1.0 - across][up].clamp(0.0, 1.0);
        (f64::from(here) + climbed, here)
    }

    /// How a tile `level` draws shaded, the highest level `highest`: `level_shade` darker for
    /// each level below it.
    fn shade_of(&self, highest: u8, level: u8) -> f32 {
        let below = f32::from(highest.saturating_sub(level));
        (1.0 - self.tiles.level_shade * below).max(0.0)
    }

    /// Pushes what the chunk whose top left tile is at `corner`, a column and row, draws in
    /// chunk-local coordinates: onto `out`'s first the lowest level's ground pieces, and onto its
    /// second, by slot ([`Rows`]), what's ordered among what stands. Its tiles are its made
    /// `layers` but where `edits`' first changes them, and its floors `edits`' second. `out`'s
    /// third holds a row's late pieces until the row is drawn. Returns where each slot begins in
    /// `out`'s second, and whether any emitted sprite came from an animated tile.
    fn chunk(
        &self,
        (made, layers, [edits, floored]): (&Made, &[u8; AREA], [Changed<'_>; 2]),
        corner: [i64; 2],
        id: EntityId,
        [under, out, late]: [&mut Vec<Drawn>; 3],
    ) -> (Rows, bool) {
        // Fast skip for empty chunks without a generator before zeroing the ring buffers.
        if edits.is_empty()
            && floored.is_empty()
            && !self.levels
            && self.room_roof.is_none()
            && self.roof_over(' ', NO_FLOOR).is_none()
            && self.open(' ').is_none()
            && self.lookup.tile(' ').is_none()
            && self.lookup.ground(' ').is_none()
            && made.maker().is_none()
        {
            let empty_neighbors = !self.neighbors
                || (self.tiles.edits.is_empty() && self.tiles.floors.is_empty())
                || chunk_of(corner).is_some_and(|(key, _)| {
                    AROUND.into_iter().all(|[dx, dy]| {
                        let (Some(nx), Some(ny)) = (key[0].checked_add(dx), key[1].checked_add(dy))
                        else {
                            return true;
                        };
                        (self.tiles.edits.is_empty() || self.tiles.edits.chunk([nx, ny]).is_empty())
                            && (self.tiles.floors.is_empty()
                                || self.tiles.floors.chunk([nx, ny]).is_empty())
                    })
                });
            if empty_neighbors {
                return ([out.len() as u32; SLOTS + 1], false);
            }
        }
        let tiles = self.tiles;
        let mut rows = [0; SLOTS + 1];
        let mut has_animated = false;
        // The chunk's characters and made bytes and, where tiles join, those of a tile round it.
        let mut ring = [' '; RING * RING];
        let mut floors = [NO_FLOOR; RING * RING];
        let mut bytes = [0; RING * RING];
        for &(place, floor) in floored {
            let [x, y] = [
                usize::from(place) % RING_SIDE,
                usize::from(place) / RING_SIDE,
            ];
            floors[(y + 1) * RING + x + 1] = floor;
        }
        let mut edits = edits.iter().peekable();
        for place in 0..AREA as u16 {
            let edited = edits
                .next_if(|&&(at, _)| at == place)
                .map(|&(_, symbol)| symbol);
            let symbol = edited.unwrap_or_else(|| match made.maker() {
                Some(maker) => maker.symbol_of(layers[usize::from(place)]),
                None => ' ',
            });
            let [x, y] = [
                usize::from(place) % RING_SIDE,
                usize::from(place) / RING_SIDE,
            ];
            ring[(y + 1) * RING + x + 1] = symbol;
            bytes[(y + 1) * RING + x + 1] = layers[usize::from(place)];
        }
        if self.neighbors {
            for y in 0..RING {
                for x in 0..RING {
                    if (1..=RING_SIDE).contains(&x) && (1..=RING_SIDE).contains(&y) {
                        continue;
                    }
                    let place = [corner[0] + x as i64 - 1, corner[1] + y as i64 - 1];
                    (ring[y * RING + x], bytes[y * RING + x]) = self.symbol(made, place);
                    floors[y * RING + x] = self.floor(place);
                }
            }
        }
        // Doors walkers pass draw open.
        if self.opens_any && !self.passing.is_empty() {
            for (at, symbol) in ring.iter_mut().enumerate() {
                let Some(open) = self.open(*symbol) else {
                    continue;
                };
                let [x, y] = [(at % RING) as i64, (at / RING) as i64];
                let [column, row] = [corner[0] + x - 1, corner[1] + y - 1];
                let passed = self
                    .passing
                    .binary_search_by_key(&(row, column), |&[c, r]| (r, c));
                if passed.is_ok() {
                    *symbol = open;
                }
            }
        }
        // Roofed tiles draw as their roofs, without their floors, their levels their own.
        if self.roofed_any {
            for (at, (symbol, floor)) in ring.iter_mut().zip(&mut floors).enumerate() {
                let [x, y] = [(at % RING) as i64, (at / RING) as i64];
                let place = [corner[0] + x - 1, corner[1] + y - 1];
                if let Some(roof) = self.roofed(*symbol, *floor, place) {
                    (*symbol, *floor) = (roof, NO_FLOOR);
                }
            }
        }
        // Spaces without floors draw nothing where levels don't draw, no room's roof covers them
        // and the legend has no space: as most of a world without a generator does.
        if !self.levels
            && self.room_roof.is_none()
            && self.lookup.tile(' ').is_none()
            && self.lookup.ground(' ').is_none()
            && ring.iter().all(|&symbol| symbol == ' ')
            && floors.iter().all(|&floor| floor == NO_FLOOR)
        {
            return ([out.len() as u32; SLOTS + 1], false);
        }
        // Each tile's ground: its floor's, else its character's.
        let ground_of = |at: usize| {
            let floor = (floors[at] != NO_FLOOR).then(|| self.lookup.ground(floors[at]));
            floor.flatten().or_else(|| self.lookup.ground(ring[at]))
        };
        let sprite = |cell: u32| self.cells.sprite(cell, self.color, tiles.sampler);
        let floor = |cell: u32| self.cells.floor(cell, self.color, tiles.sampler);
        let standing = self.cells.standing;
        let lookup = &self.lookup;
        let maker = made.maker().filter(|_| self.levels);
        let level = |at: usize| maker.map_or(0, |maker| maker.level_of(bytes[at]));
        let highest = maker.map_or(0, Maker::levels);
        let shade = |at: usize| self.shade_of(highest, level(at));
        // The tiles a room's roof covers, as no viewer lifts it.
        let mut roofed = [0; RING * RING];
        if let Some((roofs, ..)) = self.room_roof {
            roofs.ring(corner, RING, &mut roofed);
        }
        // A corner piece's shades, its corners at the middles of the tiles round it, turned as it
        // is: the corner whose tile up and left is the ring's `x` of row `y`.
        let corner_shade = |x: usize, y: usize, quarters: u8| -> [f32; 4] {
            let world = [
                (y + 1) * RING + x,
                (y + 1) * RING + x + 1,
                y * RING + x + 1,
                y * RING + x,
            ]
            .map(shade);
            let quarters = usize::from(quarters & 3);
            std::array::from_fn(|at| world[(at + 4 - quarters) % 4])
        };
        for y in 0..RING_SIDE {
            rows[3 * y] = out.len() as u32;
            late.clear();
            // The corners below row `y`: the ring's row `y + 1` holds the tiles above them.
            for x in 0..RING_SIDE {
                let [column, row] = [corner[0] + x as i64, corner[1] + y as i64 + 1];
                // Variants by the corner's place, wrapped to 32 bits: alike in each chunk's corner.
                let place = [column as u32, row as u32];
                let quads =
                    [[0, 0], [1, 0], [0, 1], [1, 1]].map(|[dx, dy]| (y + 1 + dy) * RING + x + dx);
                let levels = quads.map(level);
                let [low, high] =
                    [levels.iter().min(), levels.iter().max()].map(|at| *at.expect("four levels"));
                // Whether a piece of the tiles that reach `surface` rises in front over what's
                // behind, so it hides the feet of what stands on row `y`. Once one does, the
                // pieces above it draw after the row too, so each stands on the last.
                let climbs = |surface: u8| {
                    (0..2).any(|side| levels[2 + side] >= surface && levels[side] < surface)
                };
                let mut after = false;
                for surface in low..=high {
                    after |= climbs(surface);
                    let raised = Vec3::new(x as f32, -(y as f32) - 1.0 + f32::from(surface), 0.0);
                    // A cliff's piece rises a level from the one below. A wall's stands on its own
                    // ground, ordered among what stands there, and any other ground's is its
                    // square alone.
                    let mut push =
                        |tile: &Tile, cell: u32, quarters: u8, [cliff, after]: [bool; 2]| {
                            has_animated |= is_animated(tile);
                            let (color, sampler) = (self.color, tiles.sampler);
                            let (rise, (square, sprite)) = match cliff {
                                true => (1.0, (standing, sprite(cell))),
                                false => (0.0, self.cells.piece(tile.joins, cell, color, sampler)),
                            };
                            let between = raised - Vec3::new(0.0, rise, 0.0);
                            let turned = Mat4::from_translation(between) * quarter_turns(quarters);
                            let (sprite, spot) =
                                glowing(tile, sprite, Spot::Corner([column, row], quarters));
                            let shade = match spot {
                                Spot::Glows => [1.0; 4],
                                _ => corner_shade(x, y + 1, quarters),
                            };
                            let drawn = (turned * square, sprite, id.get(), spot, shade);
                            let flat = cliff || !stands(tile.joins);
                            match (surface, after) {
                                (0, _) if flat => under.push(drawn),
                                (_, false) => out.push(drawn),
                                (_, true) => late.push(drawn),
                            }
                        };
                    // A cliff's piece for the step up to `surface`, standing on the level below.
                    if let (Some(cliffs), true) = (&tiles.cliffs, surface > low) {
                        let covered = (0..4).fold(0, |covered, bit| {
                            covered | u8::from(levels[bit] >= surface) << bit
                        });
                        if let Some((piece, quarters)) = join_piece(cliffs.joins, covered) {
                            let cell = cell_of(cliffs, place[0], place[1], self.seconds, piece);
                            push(cliffs, cell, quarters, [true, after]);
                        }
                    }
                    if self.ground {
                        let grounds = std::array::from_fn(|at| {
                            (levels[at] >= surface)
                                .then(|| ground_of(quads[at]))
                                .flatten()
                        });
                        for (ground, covered) in CornerPieces::new(grounds) {
                            let tile = lookup.at(ground);
                            let Some((piece, quarters)) = join_piece(tile.joins, covered) else {
                                continue;
                            };
                            let cell = cell_of(tile, place[0], place[1], self.seconds, piece);
                            after |= stands(tile.joins) && rises(covered);
                            push(tile, cell, quarters, [false, after]);
                        }
                    }
                }
            }
            // A room's roof over the corners below row `y`, raised, after what stands on the row.
            if let Some((_, roof, height)) = self.room_roof {
                for x in 0..RING_SIDE {
                    let quads = [[0, 0], [1, 0], [0, 1], [1, 1]]
                        .map(|[dx, dy]| (y + 1 + dy) * RING + x + dx);
                    let covered = (0..4).fold(0, |covered, bit| {
                        covered | u8::from(roofed[quads[bit]] & COVERED != 0) << bit
                    });
                    let Some((piece, quarters)) = join_piece(roof.joins, covered) else {
                        continue;
                    };
                    let [column, row] = [corner[0] + x as i64, corner[1] + y as i64 + 1];
                    let place = [column as u32, row as u32];
                    // As high over the highest level it covers.
                    let under = (0..4).filter(|&bit| covered & 1 << bit != 0);
                    let level = under.map(|bit| level(quads[bit])).max().unwrap_or(0);
                    let up = -(y as f32) - 1.0 + f32::from(level) + height;
                    let turned = Mat4::from_translation(Vec3::new(x as f32, up, 0.0))
                        * quarter_turns(quarters);
                    let (square, sprite) =
                        floor(cell_of(roof, place[0], place[1], self.seconds, piece));
                    let (sprite, spot) =
                        glowing(roof, sprite, Spot::Corner([column, row], quarters));
                    let shade = match spot {
                        Spot::Glows => [1.0; 4],
                        _ => corner_shade(x, y + 1, quarters),
                    };
                    has_animated |= is_animated(roof);
                    late.push((turned * square, sprite, id.get(), spot, shade));
                }
            }
            rows[3 * y + 1] = out.len() as u32;
            for x in 0..RING_SIDE {
                let [column, row] = [corner[0] + x as i64, corner[1] + y as i64];
                let place = [column as u32, row as u32];
                let here = (y + 1) * RING + x + 1;
                let raised = f32::from(level(here));
                let middle = Vec3::new(x as f32 + 0.5, -(y as f32) - 0.5 + raised, 0.0);
                let local = Mat4::from_translation(middle);
                let stand = local * standing;
                let spot = Spot::Tile([column, row]);
                let shades = [shade(here); 4];
                let tile_shade = |spot| match spot {
                    Spot::Glows => [1.0; 4],
                    _ => shades,
                };
                // A ramp, by the side it climbs to, standing on its tile.
                if let (Some(ramps), Some(maker)) = (&tiles.ramps, maker)
                    && maker.slope_of(bytes[here]) == Slope::Ramp
                {
                    let sides = [here - RING, here + 1, here + RING, here - 1];
                    let up = (0..4)
                        .find(|&side| level(sides[side]) > level(here))
                        .unwrap_or(0);
                    let cell = cell_in(ramps, place, self.seconds, 4, up as u32);
                    let (sprite, spot) = glowing(ramps, sprite(cell), spot);
                    has_animated |= is_animated(ramps);
                    out.push((stand, sprite, id.get(), spot, tile_shade(spot)));
                }
                let symbol = ring[here];
                let Some(tile) = lookup.tile(symbol).filter(|tile| !is_ground(tile.joins)) else {
                    continue;
                };
                if let Some(under) = lookup.under(tile) {
                    let (square, sprite) = floor(look_under(under, place, self.seconds));
                    let (sprite, spot) = glowing(under, sprite, spot);
                    has_animated |= is_animated(under);
                    out.push((local * square, sprite, id.get(), spot, tile_shade(spot)));
                }
                let near = |dx: i32, dy: i32| {
                    let [x, y] = [x as i32 + 1 + dx, y as i32 + 1 + dy];
                    Some(ring[y as usize * RING + x as usize])
                };
                let cell = tile_look(tile, place, self.seconds, near);
                let (sprite, spot) = glowing(tile, sprite(cell), spot);
                has_animated |= is_animated(tile);
                out.push((stand, sprite, id.get(), spot, tile_shade(spot)));
            }
            rows[3 * y + 2] = out.len() as u32;
            out.append(late);
        }
        rows[SLOTS] = out.len() as u32;
        (rows, has_animated)
    }
}

/// Tiles across a chunk.
const RING_SIDE: usize = SIDE as usize;

/// A chunk's changed tiles or floors, each its place and character, in order of place.
type Changed<'e> = &'e [(u16, char)];

/// A tile without a floor, as drawing reads floors.
const NO_FLOOR: char = '\0';

#[cfg(test)]
mod tests {
    use gg_renderer::{Mipmaps, Sampler, Texture, Textures};

    use super::*;
    use crate::sheet::SheetCells;
    use crate::tile_world::maker;
    use crate::{Joins, OpenDoor, PathGrid, Roof, RoomRoof, TerrainGen, Tile, TileGen, Transform};

    /// Two textures: a sheet's colors, then its normal map.
    fn textures() -> [Texture; 2] {
        let mut textures = Textures::default();
        ["colors", "normals"].map(|name| {
            let added = textures.add(name, [1, 1], &[0; 4], Mipmaps::None);
            added.expect("a texture")
        })
    }

    /// A baked sheet of 64 by 128 cells, a tile across and two down, with a normal map.
    fn described() -> Described {
        let maps = ["color", "normal"].map(String::from);
        Described {
            cells: SheetCells::from_parts(
                [[68 * 4, 132 * 8], [64, 128]],
                (2, 4),
                (Some(1.0), 1.0),
                [0.0, -0.25],
                &maps,
            ),
            normal: Some(textures()[1]),
            surface: None,
            packed: None,
        }
    }

    /// A world of ground `g` and trees `T` on it, the trees' cell 16.
    fn trees() -> TileWorld {
        let tree = Tile {
            under: "g".into(),
            ..Tile::new('T', 16)
        };
        TileWorld {
            sheet: Some(textures()[0]),
            legend: vec![Tile::new('g', 0).joined(Joins::Dual, "", ""), tree].into(),
            ..TileWorld::default()
        }
    }

    /// What a chunk of `tiles` whose top left tile is `corner` draws, its tiles `g` but where
    /// `trees` stand: its ground, then what stands, and where each slot of that begins.
    fn chunk(
        tiles: &TileWorld,
        described: &Described,
        corner: [i64; 2],
        trees: &[u16],
    ) -> (Vec<Drawn>, Vec<Drawn>, Rows) {
        let edits: Vec<(u16, char)> = (0..AREA as u16)
            .map(|place| (place, if trees.contains(&place) { 'T' } else { 'g' }))
            .collect();
        let looks = Looks::new(tiles, Some(described), Vec4::ONE, 0.0);
        let (mut under, mut over, mut late) = (Vec::new(), Vec::new(), Vec::new());
        let id = EntityId::new(1).expect("an ID");
        let (rows, _) = looks.chunk(
            (&Made::default(), &[0; AREA], [&edits, &[]]),
            corner,
            id,
            [&mut under, &mut over, &mut late],
        );
        (under, over, rows)
    }

    /// A baked sheet's cell stands on its tile, inside its gutters, lit by its maps: its ground
    /// square on the tile and what rises a tile above it.
    #[test]
    fn a_tall_cell_stands_on_its_tile_lit() {
        let (tiles, described) = (trees(), described());
        let tree = 5 * SIDE as u16 + 3;
        let (under, over, _) = chunk(&tiles, &described, [0, 0], &[tree]);
        assert_eq!(under.len(), AREA, "a ground piece a corner");
        let (at, sprite, ..) = under[2 * SIDE as usize + 5];
        let bottom = at.transform_point3(Vec3::new(0.0, -0.5, 0.0));
        let top = at.transform_point3(Vec3::new(0.0, 0.5, 0.0));
        assert_eq!([bottom.x, bottom.y, top.y], [5.0, -3.5, -2.5]);
        assert_eq!(sprite.rect, described.cells.floor(15));
        let (at, sprite, ..) = *over.last().expect("the tree");
        let bottom = at.transform_point3(Vec3::new(0.0, -0.5, 0.0));
        let top = at.transform_point3(Vec3::new(0.0, 0.5, 0.0));
        assert_eq!([bottom.x, bottom.y, top.y], [3.5, -6.0, -4.0]);
        assert_eq!(sprite.rect, described.cells.rect(16));
        assert!(sprite.lit);
        assert_eq!(sprite.normal_map, described.normal);
        assert_eq!(sprite.surface_map, None);
    }

    /// A wall's pieces stand whole on their corners, among the objects: its face before what's on it
    /// and its top after what it hides. Flat ground stays under all.
    #[test]
    fn walls_stand_among_what_stands() {
        let mut tiles = trees();
        let tree =
            |symbol: char, under: &str| Tile::new(symbol, 48).joined(Joins::Alone, "", under);
        tiles.legend = vec![
            Tile::new('g', 0).joined(Joins::Dual, "", ""),
            Tile::new('T', 16).joined(Joins::Walls, "", ""),
            tree('b', "T"),
        ]
        .into();
        let described = described();
        let wall = 5 * SIDE as u16 + 3;
        let (under, over, rows) = chunk(&tiles, &described, [0, 0], &[wall]);
        assert_eq!(under.len(), AREA, "a ground piece a corner");
        assert_eq!(over.len(), 4, "a piece a corner of the wall");
        let slot = |slot: usize| over[rows[slot] as usize..rows[slot + 1] as usize].len();
        assert_eq!(
            [slot(3 * 4 + 2), slot(3 * 5)],
            [2, 2],
            "its top, then its face"
        );
        let (at, sprite, ..) = over[0];
        let bottom = at.transform_point3(Vec3::new(0.0, -0.5, 0.0));
        let top = at.transform_point3(Vec3::new(0.0, 0.5, 0.0));
        assert_eq!([bottom.x, bottom.y, top.y], [3.0, -5.5, -3.5]);
        assert_eq!(sprite.rect, described.cells.rect(16 + 8));
    }

    /// What stands draws row by row across a row of chunks, nearest last: a tree on row 2 of the
    /// chunk on the right draws before one on row 10 of the chunk on the left, and what stands on
    /// the world for others follows its row's objects.
    #[test]
    fn what_stands_draws_nearest_last_across_chunks() {
        let (tiles, described) = (trees(), described());
        let left = chunk(&tiles, &described, [0, 0], &[10 * SIDE as u16 + 31]);
        let right = chunk(&tiles, &described, [SIDE as i64, 0], &[2 * SIDE as u16]);
        let slot = |key: ChunkKey, (under, over, rows)| CacheSlot {
            key: (EntityId::new(1).expect("an ID"), key),
            fingerprint: 0,
            anim_digest: 0,
            has_animated: false,
            built: true,
            last_frame: 1,
            occupied: true,
            drawn: ChunkDrawn {
                under,
                over,
                late: Vec::new(),
                rows,
            },
        };
        let walker = |x: f32| {
            let at = Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
            (at, Sprite::default(), 2, Spot::Tile([0, 0]), [1.0; 4])
        };
        let walkers = [
            ((0, 7, 0, 0.5), walker(0.5)),
            ((0, 31, 1, 0.5), walker(40.5)),
        ];
        let mut ordered = Vec::new();
        let cache = [slot([0, 0], left), slot([1, 0], right)];
        let ats = [
            Mat4::IDENTITY,
            Mat4::from_translation(Vec3::new(SIDE as f32, 0.0, 0.0)),
        ];
        order(
            &[[0, 0], [1, 0]],
            &[0, 1],
            &cache,
            &ats,
            &walkers,
            &mut ordered,
        );
        let rows: Vec<f32> = (ordered.iter())
            .map(|(at, ..)| at.transform_point3(Vec3::ZERO).x)
            .collect();
        assert_eq!(rows, [0.5, 32.5, 31.5, 40.5]);
    }

    /// Terrain of seed 4, its grounds, cliffs and ramps drawn from a plain sheet.
    fn terrain() -> (TerrainGen, TileWorld) {
        let grounds = "~w.dgT^Mick";
        let legend = (grounds.chars().zip(0..))
            .map(|(symbol, cell)| Tile::new(symbol, cell).joined(Joins::Dual, "", ""))
            .collect();
        let tiles = TileWorld {
            legend,
            cliffs: Some(Tile::new(' ', 48).joined(Joins::Dual, "", "")),
            ramps: Some(Tile::new(' ', 64)),
            ..TileWorld::default()
        };
        let generator = TerrainGen {
            seed: 4,
            ..TerrainGen::default()
        };
        (generator, tiles)
    }

    /// The first tile of the chunks from (0, 0) to (3, 3), away from their edges, that `wanted`
    /// takes, with the maker of `generator`.
    fn find(generator: &TerrainGen, wanted: impl Fn(&Maker, [i64; 2]) -> bool) -> [i64; 2] {
        let maker = maker(Some(Generator::from(generator))).expect("a maker");
        (0..128 * 128)
            .map(|at| [at % 128, at / 128])
            .filter(|&[x, y]| (2..30).contains(&(x % 32)) && (2..30).contains(&(y % 32)))
            .find(|&at| wanted(&maker, at))
            .expect("found")
    }

    /// The level of the tile at `at`.
    fn level(maker: &Maker, [x, y]: [i64; 2]) -> u8 {
        maker.level_of(maker.byte_at(x, y))
    }

    /// What the chunk of `tiles` holding `tile` draws: its lowest ground, what's ordered, and
    /// where each slot begins.
    fn drawn(
        generator: &TerrainGen,
        tiles: &TileWorld,
        tile: [i64; 2],
    ) -> (Made, Vec<Drawn>, Vec<Drawn>, Rows) {
        let (key, _) = chunk_of(tile).expect("a chunk");
        let mut made = Made::default();
        made.renew(Some(Generator::from(generator)));
        made.want(&[key], 1, 4);
        let layers = *made.get(key).expect("made");
        let looks = Looks::new(tiles, None, Vec4::ONE, 0.0);
        let corner = chunk_corner(key);
        let at = Mat4::from_translation(Vec3::new(corner[0] as f32, -(corner[1] as f32), 0.0));
        let (mut under, mut over, mut late) = (Vec::new(), Vec::new(), Vec::new());
        let id = EntityId::new(1).expect("an ID");
        let (rows, _) = looks.chunk(
            (&made, &layers, [&[], &[]]),
            corner,
            id,
            [&mut under, &mut over, &mut late],
        );
        for drawn in under.iter_mut().chain(&mut over) {
            drawn.0 = at * drawn.0;
        }
        (made, under, over, rows)
    }

    /// The middle of a sprite drawn at `at`.
    fn middle(at: Mat4) -> Vec2 {
        at.transform_point3(Vec3::ZERO).truncate()
    }

    /// A tile on a level draws as many tiles up: its ground pieces, the cliff's piece below it
    /// standing a level lower, and a ramp up to it on its own tile, at its foot's level. The
    /// lowest level's ground draws first, under all.
    #[test]
    fn levels_raise_ground_cliffs_and_ramps() {
        let (generator, tiles) = terrain();
        let ramp = find(&generator, |maker, [x, y]| {
            let byte = maker.byte_at(x, y);
            let here = maker.level_of(byte);
            maker.slope_of(byte) == Slope::Ramp && level(maker, [x, y - 1]) == here + 1
        });
        let maker = maker(Some(Generator::from(&generator))).expect("a maker");
        let low = f32::from(level(&maker, ramp));
        let (_, under, over, _) = drawn(&generator, &tiles, ramp);
        let [x, y] = ramp.map(|at| at as f32);
        let ramped = (over.iter()).find(|drawn| drawn.3 == Spot::Tile(ramp));
        let ramped = ramped.map(|drawn| middle(drawn.0));
        assert_eq!(ramped, Some(Vec2::new(x + 0.5, -y - 0.5 + low)));
        let corner = (over.iter())
            .filter(|drawn| matches!(drawn.3, Spot::Corner(at, _) if at == ramp))
            .map(|drawn| middle(drawn.0).y + y);
        let raised: Vec<f32> = corner.collect();
        assert!(
            raised.contains(&low),
            "a cliff's piece on {low}: {raised:?}"
        );
        assert!(
            raised.contains(&(low + 1.0)),
            "ground on {}: {raised:?}",
            low + 1.0
        );
        let unraised = |drawn: &Drawn| match drawn.3 {
            Spot::Corner([_, row], _) => middle(drawn.0).y == -(row as f32),
            Spot::Tile(_) | Spot::Glows => false,
        };
        assert!(under.iter().all(unraised), "level 0's ground, unraised");
    }

    /// A corner whose tile in front rises over the tile behind draws after what stands on the
    /// row behind, so the terrace hides its feet; one that doesn't draws before it.
    #[test]
    fn a_terrace_in_front_draws_after_the_row_behind() {
        let (generator, tiles) = terrain();
        let foot = find(&generator, |maker, [x, y]| {
            level(maker, [x, y]) == 0 && level(maker, [x, y + 1]) == 1
        });
        let (_, _, over, rows) = drawn(&generator, &tiles, foot);
        let y = foot[1].rem_euclid(i64::from(SIDE)) as usize;
        let slot = |slot: usize| &over[rows[slot] as usize..rows[slot + 1] as usize];
        let below = |drawn: &&Drawn| {
            matches!(drawn.3, Spot::Corner([column, row], _)
                if row == foot[1] + 1 && (column == foot[0] || column == foot[0] + 1))
        };
        let late = slot(3 * y + 2).iter().any(|drawn| below(&drawn));
        assert!(late, "the terrace's pieces after row {}", foot[1]);
        let early = slot(3 * y).iter().filter(below).count();
        assert_eq!(early, 0, "none of the terrace's before it");
    }

    /// What stands for others stands as high as its ground: on a ramp, rising across it.
    #[test]
    fn what_stands_rises_up_a_ramp() {
        let (generator, tiles) = terrain();
        let ramp = find(&generator, |maker, [x, y]| {
            let byte = maker.byte_at(x, y);
            let here = maker.level_of(byte);
            maker.slope_of(byte) == Slope::Ramp && level(maker, [x, y - 1]) == here + 1
        });
        let (made, ..) = drawn(&generator, &tiles, ramp);
        let looks = Looks::new(&tiles, None, Vec4::ONE, 0.0);
        let low = f64::from(level(made.maker().expect("a maker"), ramp));
        let [x, y] = ramp.map(|at| at as f64);
        let at = |up: f64| {
            looks
                .height(&made, ramp, DVec2::new(x + 0.5, -y - 1.0 + up))
                .0
        };
        assert_eq!([at(0.0), at(0.25), at(1.0)], [low, low + 0.25, low + 1.0]);
        let flat = TileWorld {
            cliffs: None,
            ramps: None,
            ..tiles.clone()
        };
        let flat = Looks::new(&flat, None, Vec4::ONE, 0.0);
        assert_eq!(
            flat.height(&made, ramp, DVec2::new(x, -y)).0,
            0.0,
            "no levels drawn"
        );
    }

    /// A world of mountain `M` round a cave of `v` on row 5, columns 2 to 9, and another on row
    /// 20; and two rooms of floor `=` side by side, walled by `#`, from row 10. The caves are
    /// roofed by the mountain, the rooms and their walls by roof `R`.
    fn roofed() -> TileWorld {
        let dual = |symbol: char, cell: u32| Tile::new(symbol, cell).joined(Joins::Dual, "", "");
        let mut tiles = TileWorld {
            columns: 16,
            rows: 4,
            legend: vec![
                dual('M', 0),
                dual('v', 16),
                dual('=', 32),
                dual('R', 48),
                Tile::new('#', 63).solid(),
            ]
            .into(),
            roofs: vec![Roof::new("v", 'M'), Roof::new("=#", 'R')],
            ..TileWorld::default()
        };
        let room = |x: i64, y: i64| match (x, y) {
            (1..=9, 10..=14) if x == 1 || x == 5 || x == 9 || y == 10 || y == 14 => Some('#'),
            (1..=9, 10..=14) => Some('='),
            _ => None,
        };
        for place in 0..AREA as u16 {
            let [x, y] = [i64::from(place % 32), i64::from(place / 32)];
            let symbol = match (x, y) {
                (2..=9, 5 | 20) => 'v',
                _ => room(x, y).unwrap_or('M'),
            };
            tiles.set(None::<&TileGen>, [x, y], symbol);
        }
        tiles
    }

    /// The rows of the corners of `drawn` whose sprite is a piece of the dual-grid set of
    /// `cell`, its 16 cells.
    fn rows_of(looks: &Looks, drawn: &[Drawn], cell: u32) -> Vec<i64> {
        let rects: Vec<_> = (cell..cell + 16)
            .map(|cell| (looks.cells.floor(cell, Vec4::ONE, Sampler::NearestClamp).1).rect)
            .collect();
        let mut rows: Vec<i64> = (drawn.iter())
            .filter(|drawn| rects.contains(&drawn.1.rect))
            .filter_map(|drawn| match drawn.3 {
                Spot::Corner([_, row], _) => Some(row),
                Spot::Tile(_) | Spot::Glows => None,
            })
            .collect();
        rows.sort_unstable();
        rows.dedup();
        rows
    }

    /// A roof draws as its tile until a viewer stands under it: then the cave or room it stands
    /// in, and that room's walls, draw as themselves, and nothing beyond them.
    #[test]
    fn a_roof_draws_until_a_viewer_lifts_it() {
        let tiles = roofed();
        let made = Made::default();
        let draw = |looks: &Looks| {
            let (mut under, mut over, mut late) = (Vec::new(), Vec::new(), Vec::new());
            let id = EntityId::new(1).expect("an ID");
            looks.chunk(
                (&made, &[0; AREA], [tiles.edits.chunk([0, 0]), &[]]),
                [0, 0],
                id,
                [&mut under, &mut over, &mut late],
            );
            under.extend(over);
            under
        };
        let looks = Looks::new(&tiles, None, Vec4::ONE, 0.0);
        let roofed = draw(&looks);
        assert!(rows_of(&looks, &roofed, 16).is_empty(), "no cave drawn");
        assert!(rows_of(&looks, &roofed, 32).is_empty(), "no floor drawn");
        assert!(looks.under_roof(&made, [4, 5]));
        let (mut lifted, mut flood) = (HashSet::new(), Vec::new());
        looks.lift(&made, [4, 5], &mut lifted, &mut flood);
        assert_eq!(lifted.len(), 8, "the cave's 8 tiles");
        looks.lift(&made, [3, 12], &mut lifted, &mut flood);
        assert_eq!(lifted.len(), 8 + 9 + 16);
        assert!(lifted.contains(&[5, 12]) && !lifted.contains(&[6, 12]));
        let looks = Looks {
            lifted: Some(&lifted),
            ..looks
        };
        assert!(!looks.under_roof(&made, [4, 5]));
        assert!(looks.under_roof(&made, [4, 20]), "the other cave");
        let peeked = draw(&looks);
        assert_eq!(rows_of(&looks, &peeked, 16), [5, 6], "the cave's corners");
        assert_eq!(rows_of(&looks, &peeked, 32), [11, 12, 13, 14]);
        let walls = (peeked.iter()).filter(|drawn| {
            drawn.1.rect
                == looks
                    .cells
                    .sprite(63, Vec4::ONE, Sampler::NearestClamp)
                    .rect
        });
        let walls = walls.filter_map(|drawn| match drawn.3 {
            Spot::Tile(at) => Some(at),
            Spot::Corner(..) | Spot::Glows => None,
        });
        assert!(
            walls.clone().all(|[x, _]| (1..=5).contains(&x)),
            "the left room's walls"
        );
        assert_eq!(walls.count(), 16);
    }

    /// A floor draws as its tile's ground, under the wall standing on it, and its roof draws over
    /// the tile, wall and all.
    #[test]
    fn floors_draw_under_walls_and_take_roofs() {
        let dual = |symbol: char, cell: u32| Tile::new(symbol, cell).joined(Joins::Dual, "", "");
        let mut tiles = TileWorld {
            columns: 16,
            rows: 4,
            legend: vec![
                dual('g', 0),
                dual('w', 16),
                dual('R', 32),
                Tile::new('#', 63).solid().joined(Joins::Alone, "", "g"),
            ]
            .into(),
            ..TileWorld::default()
        };
        for place in 0..AREA as u16 {
            let [x, y] = [i64::from(place % 32), i64::from(place / 32)];
            let wall = y == 4 && (2..=4).contains(&x);
            tiles.set(None::<&TileGen>, [x, y], if wall { '#' } else { 'g' });
        }
        for x in 2..=4 {
            for y in 2..=4 {
                assert!(tiles.set_floor([x, y], Some('w')));
            }
        }
        assert!(!tiles.set_floor([2, 2], Some('w')), "laid already");
        assert!(tiles.set_floor([3, 3], None) && tiles.set_floor([3, 3], Some('w')));
        let made = Made::default();
        let draw = |tiles: &TileWorld| {
            let looks = Looks::new(tiles, None, Vec4::ONE, 0.0);
            let (mut under, mut over, mut late) = (Vec::new(), Vec::new(), Vec::new());
            let id = EntityId::new(1).expect("an ID");
            let edits = [tiles.edits.chunk([0, 0]), tiles.floors.chunk([0, 0])];
            looks.chunk(
                (&made, &[0; AREA], edits),
                [0, 0],
                id,
                [&mut under, &mut over, &mut late],
            );
            under.extend(over);
            let wall = looks
                .cells
                .sprite(63, Vec4::ONE, Sampler::NearestClamp)
                .rect;
            let walls = under.iter().filter(|drawn| drawn.1.rect == wall).count();
            ([16, 32].map(|cell| rows_of(&looks, &under, cell)), walls)
        };
        let ([floor, roof], walls) = draw(&tiles);
        assert_eq!(
            floor,
            [2, 3, 4, 5],
            "the floor's corners, under the walls too"
        );
        assert!(roof.is_empty());
        assert_eq!(walls, 3);
        tiles.roofs = vec![Roof::new("w", 'R')];
        let ([floor, roof], walls) = draw(&tiles);
        assert!(floor.is_empty(), "the roof covers the floor");
        assert_eq!(roof, [2, 3, 4, 5]);
        assert_eq!(walls, 0, "and the walls on it");
    }

    /// A world of ground `g` round a walled room: walls `#` round columns 2 to 6 of rows 2 to 6, a
    /// door `+` in its front at column 4, a bed's solid footprint in its back left corner, and a
    /// plank floor `p` laid outdoors at (10, 10). Its path grid's rooms are roofed by `R`, 2 tiles
    /// up, with eaves a tile beyond the walls. An open door draws as `-`.
    fn walled() -> (World, Entity) {
        let dual = |symbol: char, cell: u32| Tile::new(symbol, cell).joined(Joins::Dual, "", "");
        let mut tiles = TileWorld {
            columns: 16,
            rows: 4,
            legend: vec![
                dual('g', 0),
                dual('p', 16),
                dual('R', 32),
                Tile::new('#', 63).solid(),
                Tile::new('+', 62),
                Tile::new('-', 61),
            ]
            .into(),
            room_roof: Some(RoomRoof::new('R')),
            open_doors: vec![OpenDoor::new("+", '-')],
            ..TileWorld::default()
        };
        for place in 0..AREA as u16 {
            let [x, y] = [i64::from(place % 32), i64::from(place / 32)];
            let symbol = match (x, y) {
                (4, 6) => '+',
                (2..=6, 2..=6) if x == 2 || x == 6 || y == 2 || y == 6 => '#',
                _ => 'g',
            };
            tiles.set(None::<&TileGen>, [x, y], symbol);
        }
        assert!(tiles.set_floor([10, 10], Some('p')));
        let grid = PathGrid {
            doors: "+".into(),
            ..PathGrid::default()
        };
        let mut world = World::default();
        let entity = world.spawn((Transform::IDENTITY, tiles, grid));
        let bed = crate::Footprint {
            columns: 1,
            rows: 1,
            solid: true,
        };
        let bed = world.spawn((Transform::from_translation(DVec3::new(3.5, -3.5, 0.0)), bed));
        world.set_parent(bed, Some(entity)).expect("parented");
        (world, entity)
    }

    /// A room's roof covers its tiles, its walls and doors, and its eaves, but no floor outdoors.
    #[test]
    fn a_room_s_roof_covers_its_walls_and_eaves_until_lifted() {
        let (mut world, entity) = walled();
        let roof = RoomRoof::new('R');
        let mut roofs = Roofs::new(entity);
        let frame = |world: &World, roofs: &mut Roofs, viewers: &[[i64; 2]]| {
            roofs.frame(world, &roof, &[[0, 0]], viewers.iter().copied());
        };
        frame(&world, &mut roofs, &[]);
        let both = COVERED | HIDES;
        assert_eq!(roofs.bits([4, 4]), both, "its tiles");
        assert_eq!(roofs.bits([2, 2]), both, "its walls' corner");
        assert_eq!(roofs.bits([3, 3]), both, "the bed in the corner");
        assert_eq!(roofs.bits([4, 6]), COVERED, "its door");
        assert_eq!(
            roofs.bits([1, 1]),
            COVERED,
            "its eaves, round the bed's corner too"
        );
        assert_eq!(roofs.bits([1, 2]), COVERED);
        assert_eq!(roofs.bits([4, 7]), COVERED, "the eaves before its door");
        assert_eq!(roofs.bits([0, 4]), 0, "past its eaves");
        assert_eq!(roofs.bits([10, 10]), 0, "a floor outdoors");
        let lifted = [[4, 4], [2, 2], [4, 6], [1, 1], [7, 7]];
        frame(&world, &mut roofs, &[[4, 4]]);
        assert_eq!(lifted.map(|at| roofs.bits(at)), [0; 5], "lifted inside");
        frame(&world, &mut roofs, &[[0, 4]]);
        assert_eq!(roofs.bits([4, 4]), both, "not from outdoors");
        frame(&world, &mut roofs, &[[4, 6]]);
        assert_eq!(
            lifted.map(|at| roofs.bits(at)),
            [0; 5],
            "lifted from its door"
        );
        let set = |world: &mut World, symbol| {
            let tiles = world.get_mut::<TileWorld>(entity).expect("a tile world");
            tiles.set(None::<&TileGen>, [2, 4], symbol);
        };
        set(&mut world, 'g');
        frame(&world, &mut roofs, &[]);
        assert_eq!([[4, 4], [2, 2]].map(|at| roofs.bits(at)), [0; 2], "opened");
        set(&mut world, '#');
        frame(&world, &mut roofs, &[]);
        assert_eq!(roofs.bits([4, 4]), both, "built again");
    }

    /// A room's roof draws as its tile's pieces on the dual grid, 2 tiles up, each corner's after
    /// the objects of the row above it. A door walkers pass draws as its open look.
    #[test]
    fn a_room_s_roof_draws_raised_and_a_passed_door_open() {
        let (world, entity) = walled();
        let tiles = world.get::<TileWorld>(entity).expect("a tile world");
        let mut roofs = Roofs::new(entity);
        let roof = tiles.room_roof.clone().expect("a roof");
        roofs.frame(&world, &roof, &[[0, 0]], std::iter::empty());
        let base = Looks::new(tiles, None, Vec4::ONE, 0.0);
        let tile = base.lookup.tile('R').expect("the roof's tile");
        let passing = [[4, 6]];
        let looks = Looks {
            room_roof: Some((&roofs, tile, 2.0)),
            passing: &passing,
            ..base
        };
        let (mut under, mut over, mut late) = (Vec::new(), Vec::new(), Vec::new());
        let id = EntityId::new(1).expect("an ID");
        let edits = [tiles.edits.chunk([0, 0]), tiles.floors.chunk([0, 0])];
        let (rows, _) = looks.chunk(
            (&Made::default(), &[0; AREA], edits),
            [0, 0],
            id,
            [&mut under, &mut over, &mut late],
        );
        let rects: Vec<_> = (32..48)
            .map(|cell| (looks.cells.floor(cell, Vec4::ONE, Sampler::NearestClamp).1).rect)
            .collect();
        let pieces: Vec<usize> = (0..over.len())
            .filter(|&at| rects.contains(&over[at].1.rect))
            .collect();
        assert_eq!(pieces.len(), 64);
        for at in pieces {
            let Spot::Corner([column, row], _) = over[at].3 else {
                panic!("a corner's piece");
            };
            let raised = Vec2::new(column as f32, -(row as f32) + 2.0);
            assert_eq!(middle(over[at].0), raised);
            let slot = (0..SLOTS)
                .find(|&slot| (rows[slot] as usize..rows[slot + 1] as usize).contains(&at));
            assert_eq!(
                slot,
                Some(3 * (row as usize - 1) + 2),
                "after row {}",
                row - 1
            );
        }
        let rect = |cell| {
            looks
                .cells
                .sprite(cell, Vec4::ONE, Sampler::NearestClamp)
                .rect
        };
        let door = over.iter().find(|drawn| drawn.3 == Spot::Tile([4, 6]));
        assert_eq!(door.map(|drawn| drawn.1.rect), Some(rect(61)), "open");
        let shut = Looks {
            passing: &[],
            ..looks
        };
        over.clear();
        shut.chunk(
            (&Made::default(), &[0; AREA], edits),
            [0, 0],
            id,
            [&mut under, &mut over, &mut late],
        );
        let door = over.iter().find(|drawn| drawn.3 == Spot::Tile([4, 6]));
        assert_eq!(door.map(|drawn| drawn.1.rect), Some(rect(62)), "shut");
    }

    /// A glowing tile in a chunk on a described sheet with levels and `level_shade` draws its
    /// colors times its glow, unlit, without its maps, at `Spot::Glows`, with shade `[1.0; 4]`,
    /// objects and ground pieces alike; non-glowing tiles draw lit and shaded by their level.
    #[test]
    fn a_glowing_tile_in_a_chunk_draws_unlit_and_unshaded() {
        let mut described = described();
        described.surface = described.normal;
        let lava = Tile {
            glow: 2.5,
            ..Tile::new('L', 16).joined(Joins::Turned, "", "")
        };
        let tree = Tile::new('T', 24).joined(Joins::Alone, "", "g");
        let brazier = Tile {
            glow: 3.0,
            ..Tile::new('!', 25).joined(Joins::Alone, "", "g")
        };
        let tiles = TileWorld {
            sheet: Some(textures()[0]),
            color: Vec4::new(0.8, 0.6, 0.4, 0.9),
            legend: vec![
                Tile::new('g', 0).joined(Joins::Dual, "", ""),
                lava,
                tree,
                brazier,
            ]
            .into(),
            cliffs: Some(Tile::new(' ', 0).joined(Joins::Dual, "", "")),
            level_shade: 0.2,
            ..TileWorld::default()
        };
        let generator = TerrainGen::default();
        let mut made = Made::default();
        made.renew(Some(Generator::from(&generator)));
        let edits: Vec<(u16, char)> = (0..AREA as u16)
            .map(|place| {
                let symbol = match (place % SIDE as u16, place / SIDE as u16) {
                    (4, 4) => 'L',
                    (8, 4) => '!',
                    (12, 4) => 'T',
                    _ => 'g',
                };
                (place, symbol)
            })
            .collect();
        let tint = Vec4::new(0.5, 1.0, 0.5, 0.5);
        let base = tiles.color * tint;
        let looks = Looks::new(&tiles, Some(&described), tint, 0.0);
        let (mut under, mut over, mut late) = (Vec::new(), Vec::new(), Vec::new());
        let id = EntityId::new(1).expect("an ID");
        looks.chunk(
            (&made, &[0; AREA], [&edits, &[]]),
            [0, 0],
            id,
            [&mut under, &mut over, &mut late],
        );
        let plain = over
            .iter()
            .find(|drawn| drawn.1.rect == described.cells.rect(24))
            .expect("the plain tree");
        assert_eq!(plain.1.color, base);
        assert!(plain.1.lit);
        assert_eq!(plain.1.normal_map, described.normal);
        assert_eq!(plain.1.surface_map, described.surface);
        assert_eq!(plain.3, Spot::Tile([12, 4]));
        assert!(plain.4[0] < 1.0, "shaded by level_shade: {:?}", plain.4);

        let object = over
            .iter()
            .find(|drawn| drawn.1.rect == described.cells.rect(25))
            .expect("the glowing brazier");
        assert_eq!(object.1.color, (base.truncate() * 3.0).extend(base.w));
        assert!(!object.1.lit);
        assert_eq!(object.1.normal_map, None);
        assert_eq!(object.1.surface_map, None);
        assert_eq!(object.3, Spot::Glows);
        assert_eq!(object.4, [1.0; 4]);

        let ground_rect = described.cells.floor(16);
        let glowing_ground: Vec<&Drawn> = under
            .iter()
            .filter(|drawn| drawn.1.rect == ground_rect)
            .collect();
        assert_eq!(glowing_ground.len(), 4, "four corners round the lava tile");
        for piece in glowing_ground {
            assert_eq!(piece.1.color, (base.truncate() * 2.5).extend(base.w));
            assert!(!piece.1.lit);
            assert_eq!(piece.1.normal_map, None);
            assert_eq!(piece.1.surface_map, None);
            assert_eq!(piece.3, Spot::Glows);
            assert_eq!(piece.4, [1.0; 4]);
        }

        let plain_ground = under
            .iter()
            .find(|drawn| drawn.3 == Spot::Corner([12, 4], 0))
            .expect("plain ground corner");
        assert!(plain_ground.1.lit);
        assert!(plain_ground.4[0] < 1.0, "{:?}", plain_ground.4);
    }

    /// Runs one frame of `WorldsDrawn` on `entity` and returns its `Draws`.
    #[expect(clippy::too_many_arguments, reason = "test helper matching draw")]
    fn draw_frame(
        drawn: &mut WorldsDrawn,
        world: &World,
        entity: Entity,
        tint: Vec4,
        origin: DVec3,
        view: [Vec2; 2],
        seconds: f64,
        standing: Vec<Standing>,
    ) -> Draws {
        let mut draws = Draws::default();
        let lights = TileLights::default();
        drawn.begin();
        drawn.draw(
            world,
            entity,
            tint,
            (origin, Some(view)),
            (seconds, &lights),
            standing.into_iter(),
            &mut draws,
        );
        drawn.finish();
        draws
    }

    /// A world-space view rectangle covering chunks `[min_cx..=max_cx, min_cy..=max_cy]` (relative
    /// to `origin`) for an untransformed tile world.
    fn chunks_view(origin: DVec3, cx: [i32; 2], cy: [i32; 2]) -> [Vec2; 2] {
        let side = SIDE as f64;
        let min_x = cx[0] as f64 * side + 4.0 - origin.x;
        let max_x = (cx[1] + 1) as f64 * side - 4.0 - origin.x;
        let max_y = -(cy[0] as f64 * side + 4.0) - origin.y;
        let min_y = -((cy[1] + 1) as f64 * side - 4.0) - origin.y;
        [
            Vec2::new(min_x as f32, min_y as f32),
            Vec2::new(max_x as f32, max_y as f32),
        ]
    }

    /// Camera pan (`origin` change), world `Transform` change, and time advance on static chunks
    /// hit the chunk cache with zero rebuilds while producing identical draws; tint changes
    /// invalidate.
    #[test]
    fn cache_hits_on_pan_transform_and_time_for_static_chunks() {
        let mut world = World::seeded(1);
        let tiles = TileWorld {
            legend: vec![
                Tile::new('g', 0).joined(Joins::Dual, "", ""),
                Tile::new('#', 16),
                Tile::new('d', 17),
                Tile::new('o', 18),
                Tile::new('~', 19),
            ]
            .into(),
            ..TileWorld::default()
        };
        let entity = world.spawn((Transform::IDENTITY, tiles, TileGen::default()));
        let mut drawn = WorldsDrawn::default();

        let view0 = chunks_view(DVec3::ZERO, [0, 1], [0, 1]);
        let first = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view0,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 4, "initial 2x2 build");
        assert!(!first.is_empty());

        // Steady frame: 0 rebuilds, identical draws.
        let second = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view0,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 4, "steady frame hits cache");
        assert!(second == first);

        // Camera pan (`origin` changes, same 4 chunks remain visible): 0 rebuilds, exact match.
        let panned_origin = DVec3::new(12.25, -7.5, 0.0);
        let view_panned = chunks_view(panned_origin, [0, 1], [0, 1]);
        let panned = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            panned_origin,
            view_panned,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 4, "camera pan hits cache");
        let fresh_panned = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            panned_origin,
            view_panned,
            0.0,
            Vec::new(),
        );
        assert!(panned == fresh_panned);

        // World transform changes (translate + scale): 0 rebuilds, exact match against fresh build.
        *world.get_mut::<Transform>(entity).expect("transform") = Transform {
            translation: DVec3::new(5.0, 3.0, 0.0),
            scale: Vec3::new(2.0, 2.0, 1.0),
            ..Transform::IDENTITY
        };
        let shifted_view = [Vec2::new(9.0, -121.0), Vec2::new(129.0, -1.0)];
        let moved = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            shifted_view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 4, "world transform change hits cache");
        let fresh_moved = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            shifted_view,
            0.0,
            Vec::new(),
        );
        assert!(moved == fresh_moved);

        // Time advances on static chunks: 0 rebuilds.
        let later = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            shifted_view,
            12.5,
            Vec::new(),
        );
        assert_eq!(
            drawn.rebuilds, 4,
            "time advance on static chunks hits cache"
        );
        assert!(later == moved);

        // Tint changes: all 4 chunks invalidate and match a fresh build.
        let tint = Vec4::new(0.5, 0.75, 1.0, 1.0);
        let tinted = draw_frame(
            &mut drawn,
            &world,
            entity,
            tint,
            DVec3::ZERO,
            shifted_view,
            12.5,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 8, "tint change invalidates visible chunks");
        let fresh_tinted = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            tint,
            DVec3::ZERO,
            shifted_view,
            12.5,
            Vec::new(),
        );
        assert!(tinted == fresh_tinted);
    }

    /// An edit or floor change invalidates only the edited chunk and its 8 neighbors when
    /// neighbors are read, or only the edited chunk alone when not; distant chunks stay cached.
    #[test]
    fn edit_invalidates_edited_chunk_and_eight_neighbors_only() {
        let mut world = World::seeded(1);
        let tiles = TileWorld {
            legend: vec![
                Tile::new('g', 0).joined(Joins::Dual, "", ""),
                Tile::new('w', 16).joined(Joins::Dual, "", ""),
                Tile::new('#', 32),
            ]
            .into(),
            ..TileWorld::default()
        };
        let entity = world.spawn((Transform::IDENTITY, tiles));
        let mut drawn = WorldsDrawn::default();
        // 5x3 grid of chunks: x in 0..=4, y in 0..=2 (15 chunks).
        let view = chunks_view(DVec3::ZERO, [0, 4], [0, 2]);
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 15);

        // Edit in chunk (1, 1): invalidates (1, 1) and its 8 neighbors (0..=2, 0..=2) = 9 chunks.
        // Distant chunks (3..=4, 0..=2) stay cached.
        world
            .get_mut::<TileWorld>(entity)
            .expect("tiles")
            .set(None::<&TileGen>, [40, 40], 'g');
        let after_edit = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 15 + 9, "edited chunk + 8 neighbors");
        let fresh_edit = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(after_edit == fresh_edit);

        // Floor edit in chunk (1, 1): invalidates the same 9 chunks.
        world
            .get_mut::<TileWorld>(entity)
            .expect("tiles")
            .set_floor([40, 40], Some('w'));
        let after_floor = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 15 + 9 + 9, "floor edit + 8 neighbors");
        let fresh_floor = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(after_floor == fresh_floor);

        // Without neighbor-reading joins, an edit invalidates only its own chunk (1 rebuild).
        let mut solo_world = World::seeded(2);
        let solo_tiles = TileWorld {
            legend: vec![Tile::new('#', 0)].into(),
            ..TileWorld::default()
        };
        let solo_entity = solo_world.spawn((Transform::IDENTITY, solo_tiles));
        let mut solo_drawn = WorldsDrawn::default();
        let _ = draw_frame(
            &mut solo_drawn,
            &solo_world,
            solo_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(solo_drawn.rebuilds, 15);
        solo_world
            .get_mut::<TileWorld>(solo_entity)
            .expect("tiles")
            .set(None::<&TileGen>, [40, 40], '#');
        let _ = draw_frame(
            &mut solo_drawn,
            &solo_world,
            solo_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(
            solo_drawn.rebuilds, 16,
            "without neighbors, only edited chunk rebuilds"
        );
    }

    /// An animated chunk rebuilds only when its discrete animation frame ticks, while static
    /// sibling chunks stay cached.
    #[test]
    fn animated_chunk_rebuilds_only_on_frame_tick_while_static_sibling_stays_cached() {
        let mut world = World::seeded(1);
        let mut tiles = TileWorld {
            columns: 8,
            rows: 2,
            legend: vec![
                Tile::new('s', 0),
                Tile {
                    frames: 4,
                    rate: 2.0,
                    ..Tile::new('a', 4)
                },
            ]
            .into(),
            ..TileWorld::default()
        };
        // Static tile in chunk (0, 0); animated tile in chunk (2, 0).
        tiles.set(None::<&TileGen>, [5, 5], 's');
        tiles.set(None::<&TileGen>, [69, 5], 'a');
        let entity = world.spawn((Transform::IDENTITY, tiles));
        let mut drawn = WorldsDrawn::default();
        let view = chunks_view(DVec3::ZERO, [0, 2], [0, 0]);

        let t0 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 3);
        let id = world.id(entity).expect("id");
        let is_anim = |d: &WorldsDrawn, key: ChunkKey| {
            d.cache.slots[*d.cache.index.get(&(id, key)).expect("cached") as usize].has_animated
        };
        assert!(!is_anim(&drawn, [0, 0]));
        assert!(!is_anim(&drawn, [1, 0]));
        assert!(is_anim(&drawn, [2, 0]));

        // Same discrete frame (0.25 * 2.0 = 0.5 -> frame 0): 0 rebuilds.
        let t1 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.25,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 3, "no rebuild within same animation frame");
        assert!(t1 == t0);

        // Next discrete frame (0.5 * 2.0 = 1.0 -> frame 1): only animated chunk (2, 0) rebuilds.
        let t2 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.5,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 4, "only animated chunk rebuilds on tick");
        assert!(t2 != t0);
        let fresh_t2 = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.5,
            Vec::new(),
        );
        assert!(t2 == fresh_t2);

        // Still frame 1 at 0.99s: 0 rebuilds.
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.99,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 4);

        // Frame 2 at 1.0s: again only animated chunk rebuilds.
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            1.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 5);
    }

    /// Changing a baked sheet's [`Described`] metadata (as on `.sheet` hot reload) invalidates
    /// cached chunks immediately.
    #[test]
    fn described_sheet_change_invalidates_cache() {
        use std::sync::Arc;

        use gg_world::WorldInternal;

        use crate::registry::Assets;

        let mut world = World::seeded(1);
        let [sheet, normals] = textures();
        let mut tiles = trees();
        tiles.sheet = Some(sheet);
        tiles.set(None::<&TileGen>, [3, 5], 'T');
        let entity = world.spawn((Transform::IDENTITY, tiles));

        let with_sheet = |desc: Described| {
            let mut assets = Assets::default();
            assets.add_texture(sheet, Arc::from("colors.png"), Arc::from("colors"));
            assets.set_sheet(sheet, Some(desc));
            Arc::new(assets)
        };

        let mut desc = described();
        world.share_assets(&with_sheet(desc.clone()));
        assert!(world.assets().sheet(sheet).is_some());

        let mut drawn = WorldsDrawn::default();
        let view = chunks_view(DVec3::ZERO, [0, 0], [0, 0]);
        let d1 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 1);

        // Same Described: cache hit.
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 1);

        // Hot-reload `.sheet` pivot change: invalidates cache and produces updated draws.
        desc.cells.pivot = [0.0, 0.0];
        world.share_assets(&with_sheet(desc.clone()));
        let d2 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 2, "pivot change invalidates chunk");
        assert!(d2 != d1);
        let fresh_d2 = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(d2 == fresh_d2);

        // Adding a surface map texture on the same sheet handle also invalidates.
        desc.surface = Some(normals);
        world.share_assets(&with_sheet(desc));
        let d3 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 3, "surface map change invalidates chunk");
        assert!(d3 != d2);
    }

    /// `open_doors`, `roofs`, and `room_roof` invalidate only the chunks affected by passing
    /// doors, lifted roofs, or rebuilt room masks.
    #[test]
    fn open_doors_roofs_and_room_roof_invalidate_per_chunk() {
        let standing_at = |x: f64, y: f64, peeks: bool| Standing {
            place: DAffine3::from_translation(DVec3::new(x + 0.5, -(y + 0.5), 0.0)),
            sprite: Sprite::default(),
            id: 99,
            peeks,
            cell: Mat4::IDENTITY,
        };

        // Part A: `open_doors` + `room_roof` using `walled()` (room in chunk (0, 0)).
        let (mut world, entity) = walled();
        let mut drawn = WorldsDrawn::default();
        // View covers chunks (0, 0), (1, 0), (2, 0) (3 chunks).
        let view = chunks_view(DVec3::ZERO, [0, 2], [0, 0]);
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 3);
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, 3, "steady frame hits cache");

        // Walker passes the door at (4, 6) in chunk (0, 0): only chunk (0, 0) rebuilds.
        let on_door = vec![standing_at(4.0, 6.0, false)];
        let d_door = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            on_door,
        );
        assert_eq!(drawn.rebuilds, 4, "open door invalidates only chunk (0, 0)");
        let fresh_door = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 6.0, false)],
        );
        assert!(d_door == fresh_door);

        // Same walker still on door: 0 rebuilds.
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 6.0, false)],
        );
        assert_eq!(drawn.rebuilds, 4);

        // Peeking viewer enters the room at (4, 4) in chunk (0, 0): lifts room roof in chunk (0, 0)
        // only (and leaves door shut); distant chunks (1, 0) and (2, 0) stay cached.
        let d_lifted = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 4.0, true)],
        );
        assert_eq!(
            drawn.rebuilds, 5,
            "room roof lift invalidates only chunk (0, 0)"
        );
        let fresh_lifted = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 4.0, true)],
        );
        assert!(d_lifted == fresh_lifted);

        // Same peeking viewer stays inside: 0 rebuilds.
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 4.0, true)],
        );
        assert_eq!(drawn.rebuilds, 5);

        // Breaking wall (2, 4) invalidates room chunk (0, 0) and its neighbor (1, 0); distant
        // chunk (2, 0) stays cached.
        world
            .get_mut::<TileWorld>(entity)
            .expect("tiles")
            .set(None::<&TileGen>, [2, 4], 'g');
        let d_opened = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(
            drawn.rebuilds, 7,
            "room mask change invalidates only affected chunk and neighbor"
        );
        let fresh_opened = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(d_opened == fresh_opened);

        // Part B: `tiles.roofs` per-chunk invalidation using `roofed()`.
        let mut roof_world = World::seeded(3);
        let roof_entity = roof_world.spawn((Transform::IDENTITY, roofed()));
        let mut roof_drawn = WorldsDrawn::default();
        let _ = draw_frame(
            &mut roof_drawn,
            &roof_world,
            roof_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(roof_drawn.rebuilds, 3);
        // Peeking viewer lifts cave at (4, 5) strictly inside chunk (0, 0): only chunk (0, 0)
        // rebuilds.
        let d_cave = draw_frame(
            &mut roof_drawn,
            &roof_world,
            roof_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 5.0, true)],
        );
        assert_eq!(
            roof_drawn.rebuilds, 4,
            "roof lift invalidates only chunk (0, 0)"
        );
        let fresh_cave = draw_frame(
            &mut WorldsDrawn::default(),
            &roof_world,
            roof_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 5.0, true)],
        );
        assert!(d_cave == fresh_cave);
        // Steady with same viewer: 0 rebuilds.
        let _ = draw_frame(
            &mut roof_drawn,
            &roof_world,
            roof_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            vec![standing_at(4.0, 5.0, true)],
        );
        assert_eq!(roof_drawn.rebuilds, 4);
    }

    /// Empty chunks without a generator skip building cleanly (while respecting neighbor edits),
    /// and the cache evicts/reuses slots past [`MOST_KEPT`] and recycles stale slots in `finish`.
    #[test]
    fn empty_chunk_fast_skip_and_eviction_reuse() {
        // Part A: Empty chunks fast-skip and cache as empty.
        let mut empty_world = World::seeded(1);
        let empty_tiles = TileWorld {
            legend: vec![Tile::new('g', 0).joined(Joins::Dual, "", "")].into(),
            ..TileWorld::default()
        };
        let empty_entity = empty_world.spawn((Transform::IDENTITY, empty_tiles));
        let mut empty_drawn = WorldsDrawn::default();
        let view4 = chunks_view(DVec3::ZERO, [0, 3], [0, 3]);
        let d0 = draw_frame(
            &mut empty_drawn,
            &empty_world,
            empty_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view4,
            0.0,
            Vec::new(),
        );
        assert!(d0.is_empty());
        assert_eq!(empty_drawn.rebuilds, 16);
        let _ = draw_frame(
            &mut empty_drawn,
            &empty_world,
            empty_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view4,
            0.0,
            Vec::new(),
        );
        assert_eq!(empty_drawn.rebuilds, 16, "empty chunks stay cached");

        // A neighbor chunk's ground edit on the border must NOT be falsely fast-skipped by (0, 0).
        empty_world
            .get_mut::<TileWorld>(empty_entity)
            .expect("tiles")
            .set(None::<&TileGen>, [-1, 5], 'g');
        let view_one = chunks_view(DVec3::ZERO, [0, 0], [0, 0]);
        let d_border = draw_frame(
            &mut empty_drawn,
            &empty_world,
            empty_entity,
            Vec4::ONE,
            DVec3::ZERO,
            view_one,
            0.0,
            Vec::new(),
        );
        assert!(
            !d_border.is_empty(),
            "chunk (0, 0) draws dual-grid corners from left neighbor (-1, 0)"
        );

        // Part B: Eviction past MOST_KEPT reuses existing slots and Vec capacities without growing
        // `slots` past MOST_KEPT, and `finish()` recycles expired/dropped worlds' slots.
        let mut world = World::seeded(2);
        let tiles = TileWorld {
            legend: vec![Tile::new('g', 0), Tile::new('#', 1), Tile::new('d', 2)].into(),
            ..TileWorld::default()
        };
        let entity = world.spawn((Transform::IDENTITY, tiles, TileGen::default()));
        let mut drawn = WorldsDrawn::default();

        // 18 non-overlapping 8x8 views = 1,152 distinct chunks > MOST_KEPT (1,024).
        for step in 0..18i32 {
            let cx0 = step * 8;
            let view = chunks_view(DVec3::ZERO, [cx0, cx0 + 7], [0, 7]);
            let _ = draw_frame(
                &mut drawn,
                &world,
                entity,
                Vec4::ONE,
                DVec3::ZERO,
                view,
                0.0,
                Vec::new(),
            );
        }
        assert_eq!(
            drawn.cache.slots.len(),
            MOST_KEPT,
            "eviction caps pooled slots at MOST_KEPT"
        );
        assert_eq!(drawn.cache.index.len(), MOST_KEPT);
        assert!(drawn.cache.free.is_empty());
        assert!(
            drawn.cache.free.capacity() >= drawn.cache.slots.len(),
            "free list pre-reserved so finish() never allocates"
        );

        // Keep only 1 chunk alive past KEPT_FRAMES: the other MOST_KEPT - 1 recycle into `free`.
        let one_view = chunks_view(DVec3::ZERO, [0, 0], [0, 0]);
        for _ in 0..=KEPT_FRAMES + 1 {
            let _ = draw_frame(
                &mut drawn,
                &world,
                entity,
                Vec4::ONE,
                DVec3::ZERO,
                one_view,
                0.0,
                Vec::new(),
            );
        }
        assert_eq!(drawn.cache.index.len(), 1);
        assert_eq!(drawn.cache.free.len(), MOST_KEPT - 1);
        assert_eq!(drawn.cache.slots.len(), MOST_KEPT);

        // Dropping the world (not drawn for a frame) recycles its remaining cached chunk too.
        drawn.begin();
        drawn.finish();
        assert!(drawn.cache.index.is_empty());
        assert_eq!(drawn.cache.free.len(), MOST_KEPT);
    }

    /// Room-scoped roof invalidation: a distant edit causes 0 rebuilds, multi-chunk room breaks
    /// and wall seals match a fresh `WorldsDrawn`, lifted room shape edits refresh `lifted`, and
    /// `PathGrid::room_most` edits invalidate all chunks.
    #[test]
    fn room_roof_scoped_invalidation_multichunk_lifted_and_room_most() {
        let standing_at = |x: f64, y: f64, peeks: bool| Standing {
            place: DAffine3::from_translation(DVec3::new(x + 0.5, -(y + 0.5), 0.0)),
            sprite: Sprite::default(),
            id: 77,
            peeks,
            cell: Mat4::IDENTITY,
        };

        // 1. Distant edit causes 0 rebuilds in visible chunks.
        let (mut world, entity) = walled();
        let mut drawn = WorldsDrawn::default();
        let view = chunks_view(DVec3::ZERO, [0, 2], [0, 0]);
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        let baseline = drawn.rebuilds;
        assert_eq!(baseline, 3);
        world
            .get_mut::<TileWorld>(entity)
            .expect("tiles")
            .set(None::<&TileGen>, [330, 5], '#');
        let d_far = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(
            drawn.rebuilds, baseline,
            "distant edit in chunk (10, 0) causes 0 rebuilds in chunks (0..=2, 0)"
        );
        let fresh_far = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(d_far == fresh_far);

        // 2. Multi-chunk room spanning chunks (0, 0), (1, 0), and (2, 0): break & seal in (2, 0).
        let dual = |symbol: char, cell: u32| Tile::new(symbol, cell).joined(Joins::Dual, "", "");
        let mut tiles = TileWorld {
            columns: 16,
            rows: 4,
            legend: vec![
                dual('g', 0),
                dual('R', 32),
                Tile::new('#', 63).solid(),
                Tile::new('+', 62),
            ]
            .into(),
            room_roof: Some(RoomRoof::new('R')),
            ..TileWorld::default()
        };
        for col in 0..96i64 {
            for row in 0..16i64 {
                let wall = (col == 2 || col == 70) && (2..=8).contains(&row)
                    || (row == 2 || row == 8) && (2..=70).contains(&col);
                tiles.set(None::<&TileGen>, [col, row], if wall { '#' } else { 'g' });
            }
        }
        let mut world = World::seeded(145);
        let entity = world.spawn((
            Transform::IDENTITY,
            tiles,
            PathGrid {
                doors: "+".into(),
                ..PathGrid::default()
            },
        ));
        let mut drawn = WorldsDrawn::default();
        let d_sealed0 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        let fresh_sealed0 = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(d_sealed0 == fresh_sealed0);
        let steady_before = drawn.rebuilds;
        let _ = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert_eq!(drawn.rebuilds, steady_before);

        // Break wall at (70, 5) in chunk (2, 0): opens multi-chunk room including chunk (0, 0).
        world
            .get_mut::<TileWorld>(entity)
            .expect("tiles")
            .set(None::<&TileGen>, [70, 5], 'g');
        let d_broken = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        let fresh_broken = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(
            d_broken == fresh_broken,
            "multi-chunk room break matches fresh draw"
        );
        assert!(
            d_broken != d_sealed0,
            "breaking wall removed roof across multi-chunk room"
        );

        // Re-seal wall at (70, 5) in chunk (2, 0): restores multi-chunk room roof in chunk (0, 0).
        world
            .get_mut::<TileWorld>(entity)
            .expect("tiles")
            .set(None::<&TileGen>, [70, 5], '#');
        let d_resealed = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        let fresh_resealed = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(
            d_resealed == fresh_resealed,
            "multi-chunk room seal matches fresh draw"
        );
        assert!(d_resealed == d_sealed0);

        // 3. Lifted room shape change (same RoomId) refreshes `lifted`.
        let viewer = || vec![standing_at(5.0, 5.0, true)];
        let d_lift0 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            viewer(),
        );
        let fresh_lift0 = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            viewer(),
        );
        assert!(d_lift0 == fresh_lift0);
        // Add an alcove bump on the bottom wall inside chunk (0, 0) without changing least region.
        world
            .get_mut::<TileWorld>(entity)
            .expect("tiles")
            .set(None::<&TileGen>, [10, 7], '#');
        let d_lift1 = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            viewer(),
        );
        let fresh_lift1 = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            viewer(),
        );
        assert!(
            d_lift1 == fresh_lift1,
            "lifted room shape change refreshes lifted set"
        );

        // 4. Editing `PathGrid::room_most` invalidates all chunks and matches fresh draw.
        let before_most = drawn.rebuilds;
        world
            .get_mut::<PathGrid>(entity)
            .expect("path grid")
            .room_most = 20;
        let d_most = draw_frame(
            &mut drawn,
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        let fresh_most = draw_frame(
            &mut WorldsDrawn::default(),
            &world,
            entity,
            Vec4::ONE,
            DVec3::ZERO,
            view,
            0.0,
            Vec::new(),
        );
        assert!(d_most == fresh_most, "room_most edit matches fresh draw");
        assert_eq!(
            drawn.rebuilds,
            before_most + 3,
            "room_most edit invalidates all visible chunks"
        );
    }
}
