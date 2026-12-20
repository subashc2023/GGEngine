//! Footprints: buildings of several tiles standing on a tile map or tile world, as a bed, a
//! furnace or a barn stands in a colony or farming game.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::{PoisonError, RwLock};

use gg_core::math::DVec2;
use gg_world::WorldInternal;

use crate::ecs::{ComponentId, Measure, RUN, marked_since};
use crate::tile_gen::{Generator, mix};
use crate::tile_world::{ChunkKey, SIDE, TileEdits, chunk_of};
use crate::{Component, Entity, Parent, Reflect, Slope, TileMap, TileWorld, Transform, World};

/// The most tiles a footprint covers each way. A larger size covers this many.
pub const MOST_ACROSS: u32 = 64;

/// The character a solid footprint's tiles hold in the tiles it blocks ([`blocked`]).
const BLOCKS: char = '#';

/// Least tile coordinate covered by an `i32` chunk key.
const MIN_CHUNK_TILE: i64 = i32::MIN as i64 * SIDE as i64;

/// Greatest tile coordinate covered by an `i32` chunk key.
const MAX_CHUNK_TILE: i64 = i32::MAX as i64 * SIDE as i64 + (SIDE as i64 - 1);

/// Makes its entity a building of several tiles on its parent's [`TileMap`] or [`TileWorld`]: a
/// bed, a furnace, a barn.
///
/// - **Tiles.** It covers tiles from the tile holding its origin, in its parent's space: `columns`
///   right and `rows` up, each at most [`MOST_ACROSS`]. So its origin's
///   tile is its front left, and a [`Stands`](crate::Stands) sprite on it draws after what stands
///   on the rows behind it.
/// - **Turned.** It has no turn of its own. A building turned a quarter is its `columns` and
///   `rows` swapped, and another sprite.
/// - **Solid.** A solid footprint blocks its tiles on its parent's
///   [`PathGrid`](crate::PathGrid): walkers go round it and rooms flood round it. On a tile world
///   with a body, its tiles collide as the world's solid tiles do. One that isn't solid, as a rug,
///   blocks nothing.
/// - **Drawn.** Drawing is its entity's: a sprite that [`Stands`](crate::Stands) on the world,
///   as a baked sheet's cell framed round its front left tile's middle.
/// - **Placing.** [`fits`] says whether one may stand at a tile.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Footprint {
    /// Tiles across.
    #[reflect(min = 1, default = 1)]
    pub columns: u32,
    /// Tiles up.
    #[reflect(min = 1, default = 1)]
    pub rows: u32,
    /// Whether walkers go round it.
    #[reflect(default = true)]
    pub solid: bool,
}

impl Default for Footprint {
    fn default() -> Self {
        Self {
            columns: 1,
            rows: 1,
            solid: true,
        }
    }
}

impl Component for Footprint {}

impl crate::ecs::Writable for Footprint {}

impl Footprint {
    /// Its tiles' columns and rows as it stands from front left tile `at`: least column and row,
    /// then most, both included.
    pub fn tiles(&self, [column, row]: [i64; 2]) -> [i64; 4] {
        let [across, up] = [self.columns, self.rows].map(|it| i64::from(it.clamp(1, MOST_ACROSS)));
        [
            column,
            row.saturating_sub(up - 1),
            column.saturating_add(across - 1),
            row,
        ]
    }
}

/// Whether `rect` extends beyond the tile coordinates representable by `i32` chunk keys.
fn is_overflow([left, top, right, bottom]: [i64; 4]) -> bool {
    left < MIN_CHUNK_TILE
        || right > MAX_CHUNK_TILE
        || top < MIN_CHUNK_TILE
        || bottom > MAX_CHUNK_TILE
}

/// Whether two inclusive `[left, top, right, bottom]` tile rectangles overlap.
fn rects_overlap(a: [i64; 4], b: [i64; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

/// Clamps `rect` to valid `i32` chunk tile bounds and invokes `visit` with each overlapped chunk
/// key and its inclusive local column and row ranges (`0..=31`).
fn chunk_rect(
    [left, top, right, bottom]: [i64; 4],
    mut visit: impl FnMut(ChunkKey, RangeInclusive<u16>, RangeInclusive<u16>),
) {
    if right < MIN_CHUNK_TILE
        || left > MAX_CHUNK_TILE
        || bottom < MIN_CHUNK_TILE
        || top > MAX_CHUNK_TILE
    {
        return;
    }
    let cl = left.max(MIN_CHUNK_TILE);
    let cr = right.min(MAX_CHUNK_TILE);
    let ct = top.max(MIN_CHUNK_TILE);
    let cb = bottom.min(MAX_CHUNK_TILE);
    let side = i64::from(SIDE);
    let cx0 = cl.div_euclid(side) as i32;
    let cx1 = cr.div_euclid(side) as i32;
    let cy0 = ct.div_euclid(side) as i32;
    let cy1 = cb.div_euclid(side) as i32;
    for cy in cy0..=cy1 {
        let chunk_y0 = i64::from(cy) * side;
        let ly0 = (ct.max(chunk_y0) - chunk_y0) as u16;
        let ly1 = (cb.min(chunk_y0 + side - 1) - chunk_y0) as u16;
        for cx in cx0..=cx1 {
            let chunk_x0 = i64::from(cx) * side;
            let lx0 = (cl.max(chunk_x0) - chunk_x0) as u16;
            let lx1 = (cr.min(chunk_x0 + side - 1) - chunk_x0) as u16;
            visit([cx, cy], lx0..=lx1, ly0..=ly1);
        }
    }
}

/// The front left tile and footprint of `entity`, if it has a [`Footprint`] and a transform: the
/// tile holding its origin in its parent's space.
fn placed(world: &World, entity: Entity) -> Option<([i64; 2], Footprint)> {
    let footprint = *world.get::<Footprint>(entity)?;
    let at = world.get::<Transform>(entity)?.translation;
    let tile = TileWorld::tile_at(DVec2::new(at.x, at.y))?;
    Some((tile, footprint))
}

/// Each footprint on `grid`, a tile map's or tile world's entity: its child's entity, front left
/// tile and footprint, in child order.
pub fn footprints_on(
    world: &World,
    grid: Entity,
) -> impl Iterator<Item = (Entity, [i64; 2], Footprint)> + '_ {
    let children = world.children(grid).ok().into_iter().flatten();
    children.filter_map(move |child| placed(world, child).map(|(at, it)| (child, at, it)))
}

/// A digest of where `grid`'s solid footprints stand, which changes as one is added, moved,
/// resized or taken away. 0 for none.
pub(crate) fn digest_on(world: &World, grid: Entity) -> u64 {
    let solid = footprints_on(world, grid).filter(|(_, _, footprint)| footprint.solid);
    solid.fold(0, |state, (_, at, footprint)| {
        let rect = footprint.tiles(at);
        rect.iter()
            .fold(mix(state ^ 0xf007), |state, &it| mix(state ^ it as u64))
    })
}

/// The most bytes [`blocked`] makes for each of `grid`'s solid footprints, in order: its tiles' and
/// those of the chunks it's in, as if it shared none with another.
///
/// A load of a world from another run charges them before `blocked` runs. That bounds the tiles
/// `blocked` sets, though each set's time grows with its chunk's tiles (docs/DEFECTS.md's
/// Physics).
pub(crate) fn blocked_bytes(world: &World, grid: Entity) -> impl Iterator<Item = usize> + '_ {
    let solid = footprints_on(world, grid).filter(|(_, _, footprint)| footprint.solid);
    solid.map(|(_, at, footprint)| {
        let [left, top, right, bottom] = footprint.tiles(at);
        let side = i64::from(SIDE);
        let chunks = |from: i64, to: i64| to.div_euclid(side) - from.div_euclid(side) + 1;
        let tiles = (right - left + 1) * (bottom - top + 1);
        let chunks = chunks(left, right) * chunks(top, bottom);
        tiles as usize * BLOCKED_TILE + chunks as usize * BLOCKED_CHUNK
    })
}

/// What [`blocked_bytes`] charges for a tile a footprint blocks, in bytes: its place and
/// character, 8 bytes, in its chunk's list. The list doubles as it grows, and the lists it grew
/// through together take less than four times its tiles'. A debug build made 21 bytes a tile of
/// footprints of 64 tiles each way, spread apart (`rebuilt_physics_is_charged_for_what_it_makes`).
const BLOCKED_TILE: usize = 32;

/// What [`blocked_bytes`] charges for each chunk a footprint is in, in bytes: the chunk's entry
/// among the edits' chunks, about twice what a debug build made. Footprints of a tile each, each
/// in a chunk of its own, made 81 bytes a chunk beside their tiles.
const BLOCKED_CHUNK: usize = 192;

/// The tiles `grid`'s solid footprints block, as edits of [`BLOCKS`]: what a path grid and a tile
/// world's colliders read.
pub(crate) fn blocked(world: &World, grid: Entity) -> TileEdits {
    let mut batch = TileEdits::batch();
    for (_, at, footprint) in footprints_on(world, grid) {
        if !footprint.solid {
            continue;
        }
        chunk_rect(footprint.tiles(at), |key, cols, rows| {
            batch.push_chunk_rect(key, cols, rows, BLOCKS);
        });
    }
    batch.finish()
}

/// Chunk-indexed cache of living [`Footprint`] entities and per-grid blocked [`TileEdits`]
/// overlays, kept incrementally in sync with the ECS.
///
/// Nothing in it is simulation state: clones are empty and rebuild lazily on sync.
#[derive(Default)]
pub(crate) struct FootprintIndex {
    inner: RwLock<Inner>,
}

impl Clone for FootprintIndex {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Measure for FootprintIndex {
    fn bytes(&self) -> usize {
        let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        let tables: usize = inner
            .tables
            .iter()
            .map(|t| size_of::<WatchedTable>() + t.entities.capacity() * size_of::<Entity>())
            .sum();
        let by_entity = inner.by_entity.capacity() * (size_of::<(Entity, u32)>() + 1);
        let entries = inner.entries.capacity() * size_of::<Option<Entry>>()
            + inner.free.capacity() * size_of::<u32>();
        let grids: usize = inner
            .grids
            .values()
            .map(|g| {
                let chunks: usize = g
                    .chunks
                    .values()
                    .map(|v| {
                        size_of::<(ChunkKey, Vec<u32>)>() + 1 + v.capacity() * size_of::<u32>()
                    })
                    .sum();
                let empty_buckets = (g.chunks.capacity() - g.chunks.len())
                    * (size_of::<(ChunkKey, Vec<u32>)>() + 1);
                size_of::<(Entity, GridFootprints)>()
                    + 1
                    + chunks
                    + empty_buckets
                    + g.overflow.capacity() * size_of::<u32>()
                    + g.blocked.heap_bytes()
                    + g.last_changed.capacity() * size_of::<ChunkKey>()
            })
            .sum();
        let scratch = inner.left.capacity() * size_of::<Entity>()
            + inner.dirty_grids.capacity() * size_of::<Entity>()
            + inner.dirty_chunks.capacity() * size_of::<(Entity, ChunkKey)>()
            + inner.changed_tmp.capacity() * size_of::<ChunkKey>()
            + inner.chunk_tiles.capacity() * size_of::<(u16, char)>();
        size_of::<Self>() + tables + by_entity + entries + grids + scratch
    }
}

#[derive(Clone, Copy)]
struct Entry {
    entity: Entity,
    grid: Entity,
    rect: [i64; 4],
    solid: bool,
    overflow: bool,
}

struct WatchedTable {
    table: u32,
    entities: Vec<Entity>,
}

struct GridFootprints {
    /// Entry slots (both solid and non-solid) whose rect overlaps each valid chunk.
    chunks: HashMap<ChunkKey, Vec<u32>>,
    /// Entry slots whose rect extends beyond `i32` chunk bounds.
    overflow: Vec<u32>,
    /// Total living entries on this grid.
    count: usize,
    /// Incremental overlay of tiles blocked by solid footprints on this grid.
    blocked: TileEdits,
    /// Unique non-zero generation of this grid entry.
    grid_gen: u64,
    /// Monotonic counter incremented only when `blocked` actually changes.
    solid_epoch: u64,
    /// Chunks whose `blocked` tiles changed on the most recent `solid_epoch` bump.
    last_changed: Vec<ChunkKey>,
}

#[derive(Default)]
struct Inner {
    serial: u64,
    types_rev: u64,
    tick: u64,
    world_tables: usize,
    ids: Option<[ComponentId; 3]>,
    tables: Vec<WatchedTable>,
    by_entity: HashMap<Entity, u32>,
    entries: Vec<Option<Entry>>,
    free: Vec<u32>,
    grids: HashMap<Entity, GridFootprints>,
    next_grid_gen: u64,
    left: Vec<Entity>,
    dirty_grids: Vec<Entity>,
    dirty_chunks: Vec<(Entity, ChunkKey)>,
    changed_tmp: Vec<ChunkKey>,
    chunk_tiles: Vec<(u16, char)>,
}

/// Pushes onto `left` any entity in `known` that no longer sits at the same row in `entities`.
fn left_rows(known: &[Entity], entities: &[Entity], left: &mut Vec<Entity>) {
    for run in 0..known.len().div_ceil(RUN) {
        let rows = run * RUN..known.len().min((run + 1) * RUN);
        let now = rows.start.min(entities.len())..rows.end.min(entities.len());
        if known[rows.clone()] == entities[now] {
            continue;
        }
        for row in rows {
            if entities.get(row) != Some(&known[row]) {
                left.push(known[row]);
            }
        }
    }
}

/// Removes `slot` from `list` in O(len) via `swap_remove`.
fn remove_slot(list: &mut Vec<u32>, slot: u32) {
    if let Some(pos) = list.iter().position(|&it| it == slot) {
        list.swap_remove(pos);
    }
}

impl Inner {
    fn reset(&mut self) {
        self.tick = 0;
        self.tables.clear();
        self.by_entity.clear();
        self.entries.clear();
        self.free.clear();
        self.grids.clear();
        self.left.clear();
        self.dirty_grids.clear();
        self.dirty_chunks.clear();
        self.changed_tmp.clear();
        self.chunk_tiles.clear();
    }

    /// Zero-allocation fast check under a read lock: whether the index reflects `world` as-is.
    fn is_current(&self, world: &World) -> bool {
        if self.serial != world.serial()
            || self.types_rev != world.types_revision()
            || world.tables().len() < self.world_tables
        {
            return false;
        }
        let current_ids = match (
            world.component::<Footprint>(),
            world.component::<Transform>(),
            world.component::<Parent>(),
        ) {
            (Some(fp), Some(tr), Some(pa)) => Some([fp, tr, pa]),
            _ => None,
        };
        if self.ids != current_ids {
            return false;
        }
        let Some([fp, tr, pa]) = current_ids else {
            return true;
        };
        let tables = world.tables();
        let mut matched = 0usize;
        for &table_idx in world.tables_with(fp) {
            let table = &tables[table_idx as usize];
            if !table.has(tr) || !table.has(pa) {
                continue;
            }
            let Some(watched) = self.tables.get(matched) else {
                return false;
            };
            if watched.table != table_idx {
                return false;
            }
            matched += 1;
            if table.entities().len() != watched.entities.len() {
                return false;
            }
            let tick = self.tick;
            if table.joined().since(tick)
                || table.changed(fp).is_some_and(|c| c.since(tick))
                || table.changed(tr).is_some_and(|c| c.since(tick))
                || table.changed(pa).is_some_and(|c| c.since(tick))
            {
                return false;
            }
        }
        matched == self.tables.len()
    }

    /// Incrementally brings the index up to date with `world`.
    fn sync(&mut self, world: &World) {
        let serial = world.serial();
        let types_rev = world.types_revision();
        let table_count = world.tables().len();
        let current_ids = match (
            world.component::<Footprint>(),
            world.component::<Transform>(),
            world.component::<Parent>(),
        ) {
            (Some(fp), Some(tr), Some(pa)) => Some([fp, tr, pa]),
            _ => None,
        };
        let full_rebuild = self.serial != serial
            || self.types_rev != types_rev
            || table_count < self.world_tables
            || self.ids != current_ids;
        if full_rebuild {
            self.reset();
            self.serial = serial;
            self.types_rev = types_rev;
            self.world_tables = table_count;
            self.ids = current_ids;
        } else {
            self.world_tables = table_count;
        }
        let since = self.tick;
        self.tick = world.take_change_tick();
        let Some([fp_id, tr_id, pa_id]) = current_ids else {
            return;
        };
        self.left.clear();
        self.dirty_grids.clear();
        self.dirty_chunks.clear();
        let tables = world.tables();
        let mut pos = 0usize;
        for &table_idx in world.tables_with(fp_id) {
            let table = &tables[table_idx as usize];
            if !table.has(tr_id) || !table.has(pa_id) {
                continue;
            }
            while pos < self.tables.len() && self.tables[pos].table < table_idx {
                pos += 1;
            }
            let is_new = if pos < self.tables.len() && self.tables[pos].table == table_idx {
                full_rebuild
            } else {
                self.tables.insert(
                    pos,
                    WatchedTable {
                        table: table_idx,
                        entities: Vec::new(),
                    },
                );
                true
            };
            let entities = table.entities();
            let footprints = table.column::<Footprint>(fp_id).expect("has Footprint");
            let transforms = table.column::<Transform>(tr_id).expect("has Transform");
            let parents = table.column::<Parent>(pa_id).expect("has Parent");
            if is_new {
                for row in 0..entities.len() {
                    self.upsert(
                        entities[row],
                        parents[row].0,
                        &transforms[row],
                        footprints[row],
                    );
                }
                let known = &mut self.tables[pos].entities;
                known.clear();
                known.extend_from_slice(entities);
            } else {
                let joined = table.joined();
                let fp_ch = table.changed(fp_id).expect("has Footprint");
                let tr_ch = table.changed(tr_id).expect("has Transform");
                let pa_ch = table.changed(pa_id).expect("has Parent");
                let swapped =
                    entities.len() != self.tables[pos].entities.len() || joined.since(since);
                let modified = fp_ch.since(since) || tr_ch.since(since) || pa_ch.since(since);
                if swapped || modified {
                    if swapped {
                        left_rows(&self.tables[pos].entities, entities, &mut self.left);
                        let known = &mut self.tables[pos].entities;
                        known.clear();
                        known.extend_from_slice(entities);
                    }
                    let marks = [joined, fp_ch, tr_ch, pa_ch];
                    for row in marked_since(&marks, entities.len(), since) {
                        self.upsert(
                            entities[row],
                            parents[row].0,
                            &transforms[row],
                            footprints[row],
                        );
                    }
                }
            }
            pos += 1;
        }
        // Remove entities that left watched tables and are no longer in any watched table.
        for i in 0..self.left.len() {
            let entity = self.left[i];
            let still_watched = world.table_row(entity).is_some_and(|(table_idx, _)| {
                self.tables
                    .binary_search_by_key(&table_idx, |w| w.table)
                    .is_ok()
            });
            if !still_watched {
                self.remove_entity(entity);
            }
        }
        self.left.clear();
        // Drop grids whose last footprint left.
        for i in 0..self.dirty_grids.len() {
            let grid_entity = self.dirty_grids[i];
            if self.grids.get(&grid_entity).is_some_and(|g| g.count == 0) {
                self.grids.remove(&grid_entity);
            }
        }
        self.dirty_grids.clear();
        self.flush_dirty_chunks();
    }

    fn grid_mut(&mut self, grid: Entity) -> &mut GridFootprints {
        let next_gen = &mut self.next_grid_gen;
        self.grids.entry(grid).or_insert_with(|| {
            *next_gen += 1;
            GridFootprints {
                chunks: HashMap::new(),
                overflow: Vec::new(),
                count: 0,
                blocked: TileEdits::default(),
                grid_gen: *next_gen,
                solid_epoch: 0,
                last_changed: Vec::new(),
            }
        })
    }

    fn link_entry(&mut self, slot: u32, entry: Entry) {
        let grid = self.grid_mut(entry.grid);
        grid.count += 1;
        if entry.overflow {
            grid.overflow.push(slot);
        }
        chunk_rect(entry.rect, |key, _, _| {
            grid.chunks.entry(key).or_default().push(slot);
        });
        if entry.solid {
            let grid_entity = entry.grid;
            chunk_rect(entry.rect, |key, _, _| {
                self.dirty_chunks.push((grid_entity, key));
            });
        }
    }

    fn unlink_entry(&mut self, slot: u32, entry: Entry) {
        if let Some(grid) = self.grids.get_mut(&entry.grid) {
            grid.count -= 1;
            if entry.overflow {
                remove_slot(&mut grid.overflow, slot);
            }
            chunk_rect(entry.rect, |key, _, _| {
                if let Some(list) = grid.chunks.get_mut(&key) {
                    remove_slot(list, slot);
                    if list.is_empty() {
                        grid.chunks.remove(&key);
                    }
                }
            });
            if grid.count == 0 {
                self.dirty_grids.push(entry.grid);
            }
        }
        if entry.solid {
            let grid_entity = entry.grid;
            chunk_rect(entry.rect, |key, _, _| {
                self.dirty_chunks.push((grid_entity, key));
            });
        }
    }

    fn upsert(
        &mut self,
        entity: Entity,
        grid: Entity,
        transform: &Transform,
        footprint: Footprint,
    ) {
        let at = transform.translation;
        let Some(tile) = TileWorld::tile_at(DVec2::new(at.x, at.y)) else {
            self.remove_entity(entity);
            return;
        };
        let rect = footprint.tiles(tile);
        let solid = footprint.solid;
        let overflow = is_overflow(rect);
        let next = Entry {
            entity,
            grid,
            rect,
            solid,
            overflow,
        };
        if let Some(&slot) = self.by_entity.get(&entity) {
            let old = self.entries[slot as usize].expect("indexed slot");
            if old.grid == next.grid && old.rect == next.rect && old.solid == next.solid {
                return;
            }
            if old.grid == next.grid && old.rect == next.rect {
                // Only `solid` toggled: chunk membership is unchanged.
                self.entries[slot as usize] = Some(next);
                chunk_rect(rect, |key, _, _| {
                    self.dirty_chunks.push((grid, key));
                });
                return;
            }
            self.unlink_entry(slot, old);
            self.entries[slot as usize] = Some(next);
            self.link_entry(slot, next);
        } else {
            let slot = self.free.pop().unwrap_or_else(|| {
                let s = self.entries.len() as u32;
                self.entries.push(None);
                s
            });
            self.entries[slot as usize] = Some(next);
            self.by_entity.insert(entity, slot);
            self.link_entry(slot, next);
        }
    }

    fn remove_entity(&mut self, entity: Entity) {
        let Some(slot) = self.by_entity.remove(&entity) else {
            return;
        };
        let Some(old) = self.entries[slot as usize].take() else {
            return;
        };
        self.free.push(slot);
        self.unlink_entry(slot, old);
    }

    fn flush_dirty_chunks(&mut self) {
        if self.dirty_chunks.is_empty() {
            return;
        }
        self.dirty_chunks
            .sort_unstable_by_key(|&(grid, [x, y])| (grid.to_bits(), y, x));
        self.dirty_chunks.dedup();
        let side = i64::from(SIDE);
        let mut idx = 0;
        while idx < self.dirty_chunks.len() {
            let grid_entity = self.dirty_chunks[idx].0;
            let end = idx + self.dirty_chunks[idx..].partition_point(|&(g, _)| g == grid_entity);
            if let Some(grid) = self.grids.get_mut(&grid_entity) {
                self.changed_tmp.clear();
                for &(_, key) in &self.dirty_chunks[idx..end] {
                    self.chunk_tiles.clear();
                    if let Some(slots) = grid.chunks.get(&key) {
                        let mut mask = [0u64; 16];
                        let chunk_x0 = i64::from(key[0]) * side;
                        let chunk_y0 = i64::from(key[1]) * side;
                        let chunk_x1 = chunk_x0 + side - 1;
                        let chunk_y1 = chunk_y0 + side - 1;
                        for &slot in slots {
                            let entry = self.entries[slot as usize].expect("listed slot");
                            if !entry.solid {
                                continue;
                            }
                            let [l, t, r, b] = entry.rect;
                            let lx0 = (l.max(chunk_x0) - chunk_x0) as u32;
                            let lx1 = (r.min(chunk_x1) - chunk_x0) as u32;
                            let ly0 = (t.max(chunk_y0) - chunk_y0) as u32;
                            let ly1 = (b.min(chunk_y1) - chunk_y0) as u32;
                            let width = lx1 - lx0 + 1;
                            let row_bits: u64 = if width == 32 {
                                u64::from(u32::MAX)
                            } else {
                                ((1u64 << width) - 1) << lx0
                            };
                            for ly in ly0..=ly1 {
                                let shift = (ly & 1) * 32;
                                mask[(ly / 2) as usize] |= row_bits << shift;
                            }
                        }
                        for (word_idx, &word) in mask.iter().enumerate() {
                            let mut bits = word;
                            let base = (word_idx * 64) as u16;
                            while bits != 0 {
                                let tz = bits.trailing_zeros() as u16;
                                self.chunk_tiles.push((base + tz, BLOCKS));
                                bits &= bits - 1;
                            }
                        }
                    }
                    if grid.blocked.replace_chunk(key, &self.chunk_tiles) {
                        self.changed_tmp.push(key);
                    }
                }
                if !self.changed_tmp.is_empty() {
                    grid.solid_epoch = grid.solid_epoch.wrapping_add(1);
                    grid.last_changed.clear();
                    grid.last_changed.extend_from_slice(&self.changed_tmp);
                }
            }
            idx = end;
        }
        self.dirty_chunks.clear();
    }

    fn overlaps_any(&self, grid: Entity, rect: [i64; 4], ignoring: Option<Entity>) -> bool {
        let Some(grid) = self.grids.get(&grid) else {
            return false;
        };
        let hits = |slots: &[u32]| {
            slots.iter().any(|&slot| {
                let entry = self.entries[slot as usize].expect("listed slot");
                Some(entry.entity) != ignoring && rects_overlap(entry.rect, rect)
            })
        };
        if hits(&grid.overflow) {
            return true;
        }
        let mut found = false;
        chunk_rect(rect, |key, _, _| {
            if !found
                && let Some(slots) = grid.chunks.get(&key)
                && hits(slots)
            {
                found = true;
            }
        });
        found
    }
}

impl FootprintIndex {
    fn ensure_current(&self, world: &World) {
        {
            let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
            if inner.is_current(world) {
                return;
            }
        }
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        if !inner.is_current(world) {
            inner.sync(world);
        }
    }
}

/// Inserts and brings the world's [`FootprintIndex`] up to date. No-op if `Footprint` is not
/// registered in `world`.
pub(crate) fn sync(world: &mut World) {
    if world.component::<Footprint>().is_none() {
        return;
    }
    if world.resource::<FootprintIndex>().is_none() {
        world.insert_resource(FootprintIndex::default());
        world.measure_resource::<FootprintIndex>();
    }
    let index = world.resource::<FootprintIndex>().expect("inserted");
    index.ensure_current(world);
}

/// Deterministic digest of the tiles blocked by solid footprints on `grid`, `0` when none.
#[cfg(test)]
pub(crate) fn solid_digest_of(world: &World, grid: Entity) -> u64 {
    if let Some(index) = world.resource::<FootprintIndex>() {
        index.ensure_current(world);
        let inner = index.inner.read().unwrap_or_else(PoisonError::into_inner);
        return inner.grids.get(&grid).map_or(0, |g| {
            if g.blocked.is_empty() {
                0
            } else {
                g.blocked.whole_digest()
            }
        });
    }
    if world.component::<Footprint>().is_none() {
        return 0;
    }
    let b = blocked(world, grid);
    if b.is_empty() { 0 } else { b.whole_digest() }
}

/// Incremental [`TileEdits`] overlay of tiles blocked by solid footprints on `grid` (`Arc`-cloned
/// in O(1) when [`FootprintIndex`] is active).
pub(crate) fn blocked_of(world: &World, grid: Entity) -> TileEdits {
    if let Some(index) = world.resource::<FootprintIndex>() {
        index.ensure_current(world);
        let inner = index.inner.read().unwrap_or_else(PoisonError::into_inner);
        return inner
            .grids
            .get(&grid)
            .map_or_else(TileEdits::default, |g| g.blocked.clone());
    }
    if world.component::<Footprint>().is_none() {
        return TileEdits::default();
    }
    blocked(world, grid)
}

/// Brings a colony grid's cached blocked `TileEdits` up to date from [`FootprintIndex`], using the
/// O(dirty chunks) `last_changed` fast path when `solid_epoch == prev + 1`.
pub(crate) fn sync_colony_grid(
    world: &World,
    grid: Entity,
    fresh: bool,
    seen: &mut Option<(u64, u64)>,
    current: &mut TileEdits,
    changed: &mut Vec<ChunkKey>,
) {
    if let Some(index) = world.resource::<FootprintIndex>() {
        index.ensure_current(world);
        let inner = index.inner.read().unwrap_or_else(PoisonError::into_inner);
        match inner.grids.get(&grid) {
            None => {
                if fresh {
                    *current = TileEdits::default();
                    *seen = Some((0, 0));
                } else if *seen != Some((0, 0)) {
                    let empty = TileEdits::default();
                    empty.changed_from(current, changed);
                    *current = empty;
                    *seen = Some((0, 0));
                }
            }
            Some(g) => {
                let now = (g.grid_gen, g.solid_epoch);
                if fresh {
                    *current = g.blocked.clone();
                    *seen = Some(now);
                } else if *seen != Some(now) {
                    if let Some((prev_gen, prev_epoch)) = *seen
                        && prev_gen == g.grid_gen
                        && g.solid_epoch == prev_epoch.wrapping_add(1)
                    {
                        changed.extend_from_slice(&g.last_changed);
                    } else {
                        g.blocked.changed_from(current, changed);
                    }
                    *current = g.blocked.clone();
                    *seen = Some(now);
                }
            }
        }
        return;
    }
    if world.component::<Footprint>().is_none() {
        if fresh {
            *current = TileEdits::default();
            *seen = Some((0, 0));
        } else if *seen != Some((0, 0)) {
            let empty = TileEdits::default();
            empty.changed_from(current, changed);
            *current = empty;
            *seen = Some((0, 0));
        }
        return;
    }
    let next = blocked(world, grid);
    if !fresh {
        next.changed_from(current, changed);
    }
    *current = next;
    *seen = None;
}

/// Whether a footprint of `size`, columns and rows, may stand from front left tile `at` on `grid`, a tile map's or
/// tile world's entity, `ignoring` one footprint, as the one being moved.
///
/// It fits where each of its tiles:
///
/// - is on the map, for a tile map;
/// - isn't solid, as the legend says;
/// - on a tile world whose generator makes levels, is flat and on the level of the others;
/// - is under no other footprint of `grid`'s, solid or not.
///
/// What a tile may hold besides, as water or a floor of its own, is the game's to say. A `grid`
/// without tiles fits nothing.
pub fn fits(
    world: &World,
    grid: Entity,
    at: [i64; 2],
    size: [u32; 2],
    ignoring: Option<Entity>,
) -> bool {
    let [columns, rows] = size;
    let [across, up] = [columns, rows].map(|it| i64::from(it.clamp(1, MOST_ACROSS)));
    if at[0].checked_add(across - 1).is_none() || at[1].checked_sub(up - 1).is_none() {
        return false;
    }
    let rect = Footprint {
        columns,
        rows,
        solid: true,
    }
    .tiles(at);
    let taken = if let Some(index) = world.resource::<FootprintIndex>() {
        index.ensure_current(world);
        let inner = index.inner.read().unwrap_or_else(PoisonError::into_inner);
        inner.overlaps_any(grid, rect, ignoring)
    } else {
        footprints_on(world, grid).any(|(entity, at, footprint)| {
            Some(entity) != ignoring && rects_overlap(footprint.tiles(at), rect)
        })
    };
    if taken {
        return false;
    }
    let [left, top, right, bottom] = rect;
    let tiles = (top..=bottom).flat_map(|row| (left..=right).map(move |column| [column, row]));
    if let Some(map) = world.get::<TileMap>(grid) {
        let lookup = map.legend.lookup();
        return tiles.into_iter().all(|[column, row]| {
            let (Ok(column), Ok(row)) = (u32::try_from(column), u32::try_from(row)) else {
                return false;
            };
            map.symbol(column, row)
                .is_some_and(|symbol| !lookup.solid(symbol))
        });
    }
    let Some(world_tiles) = world.get::<TileWorld>(grid) else {
        return false;
    };
    // Its maker is made once, because making it digests the whole generator.
    let maker = crate::tile_world::maker(Generator::of(world, grid));
    let lookup = world_tiles.lookup();
    let mut level = None;
    tiles.into_iter().all(|tile| {
        if chunk_of(tile).is_none() {
            return false;
        }
        let (here, slope) = TileWorld::level_made(maker.as_ref(), tile);
        let flat = slope == Slope::Flat && *level.get_or_insert(here) == here;
        flat && !lookup.solid(world_tiles.tile_made(maker.as_ref(), tile))
    })
}

#[cfg(test)]
mod tests {
    use gg_core::math::DVec3;

    use super::*;
    use crate::Tile;
    use crate::tile_world::AREA;

    /// Reference tile-by-tile `blocked` using `TileEdits::set`.
    fn blocked_naive(world: &World, grid: Entity) -> TileEdits {
        let mut edits = TileEdits::default();
        for (_, at, footprint) in footprints_on(world, grid) {
            if !footprint.solid {
                continue;
            }
            let [left, top, right, bottom] = footprint.tiles(at);
            for row in top..=bottom {
                for column in left..=right {
                    if let Some((key, place)) = chunk_of([column, row]) {
                        edits.set(key, place, Some(BLOCKS));
                    }
                }
            }
        }
        edits
    }

    fn spawn_fp(world: &mut World, grid: Entity, tile: [i64; 2], fp: Footprint) -> Entity {
        let at = Transform::from_translation(TileWorld::middle(tile).extend(0.0));
        let e = world.spawn((at, fp));
        world.set_parent(e, Some(grid)).expect("alive");
        e
    }

    fn assert_edits_exact(actual: &TileEdits, expected: &TileEdits, ctx: &str) {
        assert_eq!(actual, expected, "{ctx}: TileEdits equality");
        assert_eq!(actual.len(), expected.len(), "{ctx}: chunk count");
        assert_eq!(
            actual.whole_digest(),
            expected.whole_digest(),
            "{ctx}: whole_digest"
        );
        let a: Vec<_> = actual.iter().map(|(k, t)| (k, t.to_vec())).collect();
        let b: Vec<_> = expected.iter().map(|(k, t)| (k, t.to_vec())).collect();
        assert_eq!(a, b, "{ctx}: chunks & tiles");
        for (k, _) in &a {
            assert_eq!(
                actual.digest_of(*k),
                expected.digest_of(*k),
                "{ctx}: digest_of({k:?})"
            );
        }
    }

    /// `TileEditsBatch` and `footprint::blocked` produce bit-for-bit identical `TileEdits` to
    /// per-tile `TileEdits::set` across overlaps, multi-chunk rects, negative coords, out-of-range
    /// boundary straddling, stacked compaction (> 2048 pushes), and `replace_chunk` no-ops.
    #[test]
    fn batch_and_blocked_match_per_tile_set_bit_for_bit() {
        // 1. Direct TileEditsBatch: overlapping writes of different symbols + > 2*AREA compaction.
        let mut batch = TileEdits::batch();
        let mut naive = TileEdits::default();
        let ops: [(ChunkKey, RangeInclusive<u16>, RangeInclusive<u16>, char); 7] = [
            ([0, 0], 0..=31, 0..=31, 'a'),
            ([0, 0], 5..=25, 3..=29, 'b'),
            ([0, 0], 0..=31, 0..=31, 'c'), // triggers > 2*AREA compaction
            ([0, 0], 10..=15, 10..=12, 'd'),
            ([-1, -1], 28..=31, 0..=4, 'x'),
            ([-1, -1], 29..=30, 1..=3, 'y'),
            ([i32::MAX, i32::MIN], 0..=3, 28..=31, 'z'),
        ];
        for (key, cols, rows, sym) in ops {
            batch.push_chunk_rect(key, cols.clone(), rows.clone(), sym);
            for ly in rows {
                for lx in cols.clone() {
                    naive.set(key, ly * SIDE as u16 + lx, Some(sym));
                }
            }
        }
        let built = batch.finish();
        assert_edits_exact(&built, &naive, "TileEditsBatch direct");

        // 2. `replace_chunk` no-ops (empty + equal), replacement, shared CoW, and empty removal.
        let mut edits = TileEdits::default();
        assert!(!edits.replace_chunk([0, 0], &[]));
        let t1 = vec![(0u16, '#'), (33, '#'), (AREA as u16 - 1, '#')];
        assert!(edits.replace_chunk([0, 0], &t1));
        // Equal replacement is a zero-allocation no-op.
        let (allocs, changed) = crate::allocations::counted(|| edits.replace_chunk([0, 0], &t1));
        assert!(!changed);
        assert_eq!(allocs, 0);
        // Shared clone remains untouched when mutating original.
        let snapshot = edits.clone();
        let t2 = vec![(1u16, '#'), (33, '#')];
        assert!(edits.replace_chunk([0, 0], &t2));
        assert_eq!(snapshot.chunk([0, 0]), t1.as_slice());
        assert_eq!(edits.chunk([0, 0]), t2.as_slice());
        assert!(edits.replace_chunk([0, 0], &[]));
        assert!(edits.is_empty());
        assert_eq!(edits, TileEdits::default());

        // 3. `footprint::blocked` with overlapping, multi-chunk, negative, non-solid, and
        //    i32-chunk-boundary-straddling / out-of-range footprints.
        let mut world = World::seeded(7);
        let grid = world.spawn((Transform::IDENTITY, TileWorld::default()));
        let cases = [
            (
                [0, 0],
                Footprint {
                    columns: 1,
                    rows: 1,
                    solid: true,
                },
            ),
            (
                [30, 33],
                Footprint {
                    columns: 64,
                    rows: 64,
                    solid: true,
                },
            ),
            (
                [35, 35],
                Footprint {
                    columns: 10,
                    rows: 10,
                    solid: true,
                },
            ), // overlap
            (
                [-5, 2],
                Footprint {
                    columns: 12,
                    rows: 10,
                    solid: true,
                },
            ), // crosses x=0 & y=0
            (
                [-65, -30],
                Footprint {
                    columns: 40,
                    rows: 40,
                    solid: true,
                },
            ),
            (
                [10, 10],
                Footprint {
                    columns: 8,
                    rows: 8,
                    solid: false,
                },
            ), // non-solid ignored
            // Straddling MAX_CHUNK_TILE (right edge past i32::MAX chunk).
            (
                [MAX_CHUNK_TILE - 3, 5],
                Footprint {
                    columns: 10,
                    rows: 4,
                    solid: true,
                },
            ),
            // Straddling MIN_CHUNK_TILE (top edge past i32::MIN chunk).
            (
                [0, MIN_CHUNK_TILE + 2],
                Footprint {
                    columns: 4,
                    rows: 10,
                    solid: true,
                },
            ),
            // Completely beyond MAX_CHUNK_TILE (still within TileWorld::tile_at's ±2^53).
            (
                [MAX_CHUNK_TILE + 100, MAX_CHUNK_TILE + 100],
                Footprint {
                    columns: 5,
                    rows: 5,
                    solid: true,
                },
            ),
        ];
        for (tile, fp) in cases {
            spawn_fp(&mut world, grid, tile, fp);
        }
        let fast = blocked(&world, grid);
        let slow = blocked_naive(&world, grid);
        assert_edits_exact(&fast, &slow, "footprint::blocked");
    }

    /// 2,000 64×64 footprints (both spread and stacked) build quickly via `TileEditsBatch`.
    #[test]
    fn two_thousand_wide_footprints_build_quickly() {
        let mut world = World::seeded(11);
        let grid = world.spawn((Transform::IDENTITY, TileWorld::default()));
        for i in 0..2_000i64 {
            // Mix spread and stacked footprints so both compaction and multi-chunk paths run.
            let tile = if i < 1_000 {
                [(i % 50) * 100, (i / 50) * 100]
            } else {
                [(i % 10) * 2, (i / 100) * 2]
            };
            spawn_fp(
                &mut world,
                grid,
                tile,
                Footprint {
                    columns: 64,
                    rows: 64,
                    solid: true,
                },
            );
        }
        let edits = blocked(&world, grid);
        // First 1,000 disjoint 64x64 footprints at multiples of 100 cover 1,000 * 9 = 9,000 chunks
        // (minus any overlap with the stacked region near origin).
        assert!(edits.len() > 8_000, "chunks: {}", edits.len());
        assert_eq!(edits.get([0, 0], 0), Some(BLOCKS));
    }

    /// `FootprintIndex` stays equivalent to naive `blocked` and `fits` across spawns, despawns,
    /// moves, resizes, reparenting, solid toggles, archetype changes, extreme coords, and clones,
    /// and steady syncs allocate nothing.
    #[test]
    fn footprint_index_churn_matches_naive_blocked_and_fits() {
        #[derive(Clone, Default, Reflect)]
        struct Tag(u32);
        impl Component for Tag {}
        impl crate::ecs::Writable for Tag {}

        let make_world_tiles = || TileWorld {
            legend: vec![Tile::new('#', 0).solid(), Tile::new(' ', 1)].into(),
            ..TileWorld::default()
        };

        let mut world = World::seeded(19);
        let grid_a = world.spawn((Transform::IDENTITY, make_world_tiles()));
        let grid_b = world.spawn((Transform::IDENTITY, make_world_tiles()));
        let map_grid = world.spawn((
            Transform::IDENTITY,
            TileMap {
                tiles: vec![" ".repeat(20); 20],
                ..TileMap::default()
            },
        ));
        let grids = [grid_a, grid_b, map_grid];

        let check_all = |world: &mut World, entities: &[Entity], label: &str| {
            sync(world);
            // Reference clone WITHOUT FootprintIndex (clone clears FootprintIndex -> remove it).
            let mut ref_world = world.clone();
            let _ = ref_world.remove_resource::<FootprintIndex>();
            for &g in &grids {
                let idx_blocked = blocked_of(world, g);
                let ref_blocked = blocked(&ref_world, g);
                assert_edits_exact(&idx_blocked, &ref_blocked, label);
                let want_digest = if ref_blocked.is_empty() {
                    0
                } else {
                    ref_blocked.whole_digest()
                };
                assert_eq!(solid_digest_of(world, g), want_digest, "{label}: digest");

                // Probe `fits` across spread tiles, sizes, and `ignoring`.
                let probes = [
                    [0, 0],
                    [5, 5],
                    [31, 31],
                    [32, 32],
                    [-2, 3],
                    [10, 10],
                    [MAX_CHUNK_TILE - 2, 0],
                ];
                let sizes = [[1, 1], [3, 4], [64, 64]];
                let ignores: Vec<Option<Entity>> = std::iter::once(None)
                    .chain(entities.iter().take(4).copied().map(Some))
                    .collect();
                for &at in &probes {
                    for &size in &sizes {
                        for &ign in &ignores {
                            assert_eq!(
                                fits(world, g, at, size, ign),
                                fits(&ref_world, g, at, size, ign),
                                "{label}: fits({g:?}, {at:?}, {size:?}, {ign:?})"
                            );
                        }
                    }
                }
            }
        };

        // Step 1: spawn diverse footprints on all 3 grids (including non-solid & overflow).
        let e0 = spawn_fp(
            &mut world,
            grid_a,
            [2, 4],
            Footprint {
                columns: 3,
                rows: 3,
                solid: true,
            },
        );
        let e1 = spawn_fp(
            &mut world,
            grid_a,
            [30, 33],
            Footprint {
                columns: 5,
                rows: 5,
                solid: true,
            },
        );
        let e2 = spawn_fp(
            &mut world,
            grid_a,
            [2, 4],
            Footprint {
                columns: 2,
                rows: 2,
                solid: false,
            },
        );
        let e3 = spawn_fp(
            &mut world,
            grid_a,
            [MAX_CHUNK_TILE - 1, 2],
            Footprint {
                columns: 4,
                rows: 3,
                solid: true,
            },
        );
        let e4 = spawn_fp(
            &mut world,
            grid_b,
            [-2, 3],
            Footprint {
                columns: 4,
                rows: 4,
                solid: true,
            },
        );
        let e5 = spawn_fp(
            &mut world,
            map_grid,
            [4, 6],
            Footprint {
                columns: 3,
                rows: 3,
                solid: true,
            },
        );
        let mut live = vec![e0, e1, e2, e3, e4, e5];
        check_all(&mut world, &live, "initial spawn");

        // Steady sync and queries allocate nothing.
        let (allocs, ()) = crate::allocations::counted(|| {
            sync(&mut world);
            let _ = solid_digest_of(&world, grid_a);
            let _ = blocked_of(&world, grid_a);
            let _ = fits(&world, grid_a, [10, 10], [2, 2], None);
        });
        assert_eq!(
            allocs, 0,
            "steady FootprintIndex read path allocates nothing"
        );

        // Step 2: move within same tile (no-op) and across chunks.
        world.get_mut::<Transform>(e0).expect("alive").translation.z = 5.0;
        check_all(&mut world, &live, "move same tile");
        world.get_mut::<Transform>(e0).expect("alive").translation =
            TileWorld::middle([31, 31]).extend(0.0);
        check_all(&mut world, &live, "move across chunks");

        // Step 3: resize and toggle solid.
        {
            let fp = world.get_mut::<Footprint>(e1).expect("alive");
            fp.columns = 12;
            fp.rows = 8;
        }
        check_all(&mut world, &live, "resize");
        world.get_mut::<Footprint>(e2).expect("alive").solid = true;
        world.get_mut::<Footprint>(e0).expect("alive").solid = false;
        check_all(&mut world, &live, "toggle solid");

        // Step 4: archetype migration (add & remove unrelated component).
        world.insert(e1, Tag(1)).expect("alive");
        check_all(&mut world, &live, "add Tag component");
        world.remove::<Tag>(e1).expect("alive");
        check_all(&mut world, &live, "remove Tag component");

        // Step 5: NaN transform removes from index, valid transform restores it.
        world.get_mut::<Transform>(e4).expect("alive").translation = DVec3::NAN;
        check_all(&mut world, &live, "NaN transform");
        world.get_mut::<Transform>(e4).expect("alive").translation =
            TileWorld::middle([10, 10]).extend(0.0);
        check_all(&mut world, &live, "restored transform");

        // Step 6: reparent between grids, unparent, reparent back.
        world.set_parent(e1, Some(grid_b)).expect("alive");
        check_all(&mut world, &live, "reparent grid_a -> grid_b");
        world.set_parent(e5, None).expect("alive");
        check_all(&mut world, &live, "unparent e5 (drops empty map_grid)");
        world.set_parent(e5, Some(map_grid)).expect("alive");
        check_all(&mut world, &live, "reparent e5 back");

        // Step 7: despawn and verify empty grid cleanup.
        for e in [e0, e1, e2, e3, e4, e5] {
            world.despawn(e).expect("alive");
        }
        live.clear();
        check_all(&mut world, &live, "despawn all");

        // Step 8: colony `sync_colony_grid` fast path (`solid_epoch == prev + 1`) + multi-epoch
        // fallback + clone parity.
        let mut seen = None;
        let mut current = TileEdits::default();
        let mut changed = Vec::new();
        let a = spawn_fp(
            &mut world,
            grid_a,
            [1, 1],
            Footprint {
                columns: 2,
                rows: 2,
                solid: true,
            },
        );
        sync(&mut world);
        sync_colony_grid(&world, grid_a, true, &mut seen, &mut current, &mut changed);
        assert!(changed.is_empty());
        assert_edits_exact(&current, &blocked(&world, grid_a), "colony fresh");

        // Single-epoch mutation: fast path pushes exact dirty chunks.
        world.get_mut::<Transform>(a).expect("alive").translation =
            TileWorld::middle([35, 2]).extend(0.0);
        sync(&mut world);
        changed.clear();
        sync_colony_grid(&world, grid_a, false, &mut seen, &mut current, &mut changed);
        assert_eq!(changed, vec![[0, 0], [1, 0]]);
        assert_edits_exact(&current, &blocked(&world, grid_a), "colony fast path");

        // Clone world (FootprintIndex resets lazily) and mutate clone independently.
        let mut cloned = world.clone();
        let _b = spawn_fp(
            &mut cloned,
            grid_a,
            [-1, -1],
            Footprint {
                columns: 2,
                rows: 2,
                solid: true,
            },
        );
        check_all(&mut cloned, &[], "cloned world mutation");
    }

    /// `FootprintIndex` detects `World::forget_types` via `world.types_revision()` even when new
    /// tables bring `world.tables().len()` back to or past its pre-forget count.
    #[test]
    fn footprint_index_rebuilds_after_forget_types() {
        #[derive(Clone, Default, Reflect)]
        struct Ephemeral(u32);
        impl Component for Ephemeral {}
        impl crate::ecs::Writable for Ephemeral {}

        #[derive(Clone, Default, Reflect)]
        struct FreshA(u32);
        impl Component for FreshA {}
        impl crate::ecs::Writable for FreshA {}

        #[derive(Clone, Default, Reflect)]
        struct FreshB(u32);
        impl Component for FreshB {}
        impl crate::ecs::Writable for FreshB {}

        let mut world = World::seeded(23);
        let grid = world.spawn((
            Transform::IDENTITY,
            TileWorld {
                legend: vec![Tile::new('#', 0).solid(), Tile::new(' ', 1)].into(),
                ..TileWorld::default()
            },
        ));
        let keep_fp = spawn_fp(
            &mut world,
            grid,
            [1, 2],
            Footprint {
                columns: 2,
                rows: 2,
                solid: true,
            },
        );
        // Register `FreshA` and `FreshB` BEFORE recording `keep_len` so only `Ephemeral` is
        // forgotten, forcing `shifted`'s footprint table to shift down into `transient`'s old
        // table index.
        world.register::<FreshA>().expect("registered");
        world.register::<FreshB>().expect("registered");
        let keep_len = world.component_types().len();

        let transient = spawn_fp(
            &mut world,
            grid,
            [6, 6],
            Footprint {
                columns: 2,
                rows: 2,
                solid: true,
            },
        );
        world.insert(transient, Ephemeral(1)).expect("alive");
        let shifted = spawn_fp(
            &mut world,
            grid,
            [12, 12],
            Footprint {
                columns: 3,
                rows: 3,
                solid: true,
            },
        );
        world.insert(shifted, FreshA(7)).expect("alive");

        sync(&mut world);
        let old_tables = world.tables().len();
        let ephemeral_table = world.table_row(transient).map(|(t, _)| t);
        assert_edits_exact(&blocked_of(&world, grid), &blocked(&world, grid), "before");

        // Forget `Ephemeral` so its table is removed and `shifted`'s table shifts into its old
        // index, then create new component tables until `world.tables().len() >= old_tables`.
        world.forget_types(keep_len);
        assert_eq!(
            world.table_row(shifted).map(|(t, _)| t),
            ephemeral_table,
            "shifted footprint table moved into forgotten table's index"
        );
        world.despawn(keep_fp).expect("alive");
        let after_a = spawn_fp(
            &mut world,
            grid,
            [20, 20],
            Footprint {
                columns: 4,
                rows: 2,
                solid: true,
            },
        );
        world.insert(after_a, FreshB(1)).expect("alive");
        let _extra1 = world.spawn((FreshB(2),));
        let _extra2 = world.spawn((Transform::IDENTITY, FreshB(3)));
        assert!(
            world.tables().len() >= old_tables,
            "new tables reached old count ({} >= {old_tables})",
            world.tables().len()
        );

        let mut ref_world = world.clone();
        let _ = ref_world.remove_resource::<FootprintIndex>();
        assert_edits_exact(
            &blocked_of(&world, grid),
            &blocked(&ref_world, grid),
            "after forget_types",
        );
        assert_eq!(
            solid_digest_of(&world, grid),
            blocked(&ref_world, grid).whole_digest(),
            "digest after forget_types"
        );
        for at in [[1, 2], [6, 6], [12, 12], [20, 20], [22, 19], [0, 0]] {
            for size in [[1, 1], [3, 3]] {
                assert_eq!(
                    fits(&world, grid, at, size, None),
                    fits(&ref_world, grid, at, size, None),
                    "fits({at:?}, {size:?}) after forget_types"
                );
            }
        }
    }
}
