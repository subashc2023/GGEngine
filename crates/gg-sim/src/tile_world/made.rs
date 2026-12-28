//! Chunks made from a tile world's generator, kept while something needs them.

use std::collections::HashMap;

use gg_core::math::{DAffine3, DVec2};

use super::{AREA, ChunkKey, SIDE, TileWorld, chunk_corner, made_by, maker};
use crate::ecs::Measure;
use crate::tile_gen::{Generator, Maker};
use crate::{Entity, StreamingSource, World, jobs};

/// The most chunks a streaming source asks for each way from its own: 65 by 65 chunks at most.
const MOST_REACH: i64 = 32;

/// A tile world's chunks made, kept between ticks while something needs them.
///
/// - **Slots.** Each chunk made holds a slot of 1,024 bytes, a layer of its generator's each
///   (`Layer`). A chunk dropped leaves its slot for the next. So a world
///   makes chunks without allocating once it has as many slots as it keeps, and never holds more
///   than its most.
/// - **Stamps.** A chunk asked for is stamped with the asking pass's number. A pass drops what no
///   pass before it asked for since the last. A chunk past the most takes the slot of the chunk
///   least lately asked for that this pass hasn't asked for.
/// - **The generator.** Chunks are kept by the digest of the generator that made them. A changed
///   generator drops them all.
#[derive(Default)]
pub struct Made {
    /// The digest of the generator its chunks were made by, as [`made_by`] gives it.
    made: u64,
    /// What makes them: none without a generator.
    maker: Option<Maker>,
    /// Each chunk's slot. Looked up, never iterated.
    index: HashMap<ChunkKey, u32>,
    slots: Vec<Slot>,
    /// Slots no chunk holds.
    free: Vec<u32>,
    /// Slots made this pass, to fill.
    fresh: Vec<u32>,
    /// Chunks made since it was made, for probes.
    pub(crate) made_count: u64,
    /// Chunks dropped since it was made, for probes.
    pub(crate) dropped_count: u64,
}

struct Slot {
    key: ChunkKey,
    /// The pass that last asked for it.
    seen: u64,
    held: bool,
    layers: Box<[u8; AREA]>,
}

impl Made {
    /// Whether `generator` is what makes its chunks.
    fn by(&self, generator: Option<Generator<'_>>) -> bool {
        made_by(generator) == self.made && self.maker.is_some() == generator.is_some()
    }

    /// Drops every chunk if `generator` isn't what made them.
    pub fn renew(&mut self, generator: Option<Generator<'_>>) {
        if self.by(generator) {
            return;
        }
        self.made = made_by(generator);
        self.maker = maker(generator);
        self.index.clear();
        self.free.clear();
        for (index, slot) in (0..).zip(&mut self.slots) {
            if slot.held {
                self.dropped_count += 1;
            }
            slot.held = false;
            self.free.push(index);
        }
    }

    /// What makes its chunks, if there's a generator.
    #[doc(hidden)]
    pub fn maker(&self) -> Option<&Maker> {
        self.maker.as_ref()
    }

    /// How many chunks it holds.
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// Whether it holds no chunks.
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// The bytes it holds.
    pub(crate) fn bytes(&self) -> usize {
        let slot = size_of::<Slot>() + AREA;
        let index = self.index.capacity() * (size_of::<(ChunkKey, u32)>() + 1);
        self.slots.capacity() * slot + index + (self.free.capacity() + self.fresh.capacity()) * 4
    }

    /// Chunk `key`'s layers, if it's made.
    #[doc(hidden)]
    pub fn get(&self, key: ChunkKey) -> Option<&[u8; AREA]> {
        let slot = *self.index.get(&key)?;
        Some(&self.slots[slot as usize].layers)
    }

    /// Stamps chunk `key` with `pass` if it's made.
    pub(crate) fn keep(&mut self, key: ChunkKey, pass: u64) {
        if let Some(&slot) = self.index.get(&key) {
            self.slots[slot as usize].seen = pass;
        }
    }

    /// Makes each of `keys` that isn't made yet, keeping at most `most` chunks, and stamps each
    /// with `pass`.
    ///
    /// The chunks made are made on the job system's threads. A key past the most, with every slot
    /// asked for by `pass`, isn't made.
    pub fn want(&mut self, keys: &[ChunkKey], pass: u64, most: usize) {
        self.fresh.clear();
        for &key in keys {
            if let Some(&slot) = self.index.get(&key) {
                self.slots[slot as usize].seen = pass;
                continue;
            }
            let Some(slot) = self.take_slot(pass, most) else {
                break;
            };
            let at = &mut self.slots[slot as usize];
            (at.key, at.seen, at.held) = (key, pass, true);
            self.index.insert(key, slot);
            self.fresh.push(slot);
        }
        if self.fresh.is_empty() {
            return;
        }
        self.made_count += self.fresh.len() as u64;
        self.fresh.sort_unstable();
        let mut jobs: Vec<(ChunkKey, &mut [u8; AREA])> = Vec::with_capacity(self.fresh.len());
        let mut fresh = self.fresh.iter().peekable();
        for (index, slot) in (0..).zip(&mut self.slots) {
            if fresh.next_if_eq(&&index).is_some() {
                jobs.push((slot.key, &mut slot.layers));
            }
        }
        make(self.maker.as_ref(), &mut jobs);
    }

    /// A slot for a chunk asked for by `pass`: a free one or a new one, once chunks least lately
    /// asked for before `pass` are dropped down to under `most`. `None` if every chunk was asked
    /// for by `pass`.
    fn take_slot(&mut self, pass: u64, most: usize) -> Option<u32> {
        while self.index.len() >= most {
            let held = (0..).zip(&mut self.slots).filter(|(_, slot)| slot.held);
            let oldest = held.filter(|(_, slot)| slot.seen < pass);
            let (index, slot) = oldest.min_by_key(|(_, slot)| slot.seen)?;
            slot.held = false;
            self.index.remove(&slot.key);
            self.free.push(index);
            self.dropped_count += 1;
        }
        if let Some(slot) = self.free.pop() {
            return Some(slot);
        }
        self.slots.push(Slot {
            key: [0, 0],
            seen: 0,
            held: false,
            layers: Box::new([0; AREA]),
        });
        Some(self.slots.len() as u32 - 1)
    }

    /// Drops every chunk last asked for before `pass`.
    #[doc(hidden)]
    pub fn drop_before(&mut self, pass: u64) {
        for (index, slot) in (0..).zip(&mut self.slots) {
            if slot.held && slot.seen < pass {
                slot.held = false;
                self.index.remove(&slot.key);
                self.free.push(index);
                self.dropped_count += 1;
            }
        }
    }
}

/// Fills each job's layers with what `maker` makes in its chunk: air without one. Halves go to the
/// job system's other threads.
fn make(maker: Option<&Maker>, jobs: &mut [(ChunkKey, &mut [u8; AREA])]) {
    match jobs {
        [] => {}
        [(key, layers)] => match maker {
            Some(maker) => maker.square(chunk_corner(*key), SIDE as usize, &mut layers[..]),
            None => layers.fill(0),
        },
        _ => {
            let (left, right) = jobs.split_at_mut(jobs.len() / 2);
            jobs::join(|| make(maker, left), || make(maker, right));
        }
    }
}

/// The chunks made of the world's [`TileWorld`]s, kept around what needs them: a
/// [`Resource`](crate::Resource) that [`step_animation`](crate::step_animation) adds.
///
/// - **What needs them.** Each tick, a world keeps made the chunks whose nearest tile is within
///   each [`StreamingSource`]'s radius, at most 32 chunks each way from the source's, and physics'
///   chunks near bodies. Chunks a source is within its radius plus a chunk of stay made, so a
///   source on a chunk's edge doesn't flip it in and out. Others are dropped.
/// - **Bounds.** A world keeps at most its [`TileWorld::most`] chunks, 1 KB each.
/// - **State.** Nothing made is the world's state: a tile is the same made again. So its copy is
///   empty, a snapshot pays nothing for it, and a restored world or a joiner makes afresh.
#[derive(Default)]
pub struct TileChunks {
    /// Each tile world's chunks, by entity, in order of the entities' bits.
    worlds: Vec<(Entity, Made)>,
    /// The number of the pass, a tick's, that stamps what it asks for.
    pass: u64,
    /// Keys asked for, and kept, this pass.
    wanted: Vec<ChunkKey>,
    kept: Vec<ChunkKey>,
}

/// Empty, as made chunks are no part of the world's state.
impl Clone for TileChunks {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Measure for TileChunks {
    fn bytes(&self) -> usize {
        let worlds = self
            .worlds
            .iter()
            .map(|(_, made)| made.bytes())
            .sum::<usize>();
        size_of::<Self>() + worlds + (self.wanted.capacity() + self.kept.capacity()) * 8
    }
}

impl TileChunks {
    /// The pass that stamps what's asked for now.
    pub(crate) fn pass(&self) -> u64 {
        self.pass
    }

    /// `entity`'s chunks made, if `generator` is what made them.
    pub(crate) fn of(&self, entity: Entity, generator: Option<Generator<'_>>) -> Option<&Made> {
        let at = self
            .worlds
            .binary_search_by_key(&entity.to_bits(), |(it, _)| it.to_bits());
        let made = &self.worlds[at.ok()?].1;
        made.by(generator).then_some(made)
    }

    /// `entity`'s chunks made, made `generator`'s.
    pub(crate) fn of_mut(&mut self, entity: Entity, generator: Option<Generator<'_>>) -> &mut Made {
        let at = self
            .worlds
            .binary_search_by_key(&entity.to_bits(), |(it, _)| it.to_bits());
        let at = at.unwrap_or_else(|at| {
            self.worlds.insert(at, (entity, Made::default()));
            at
        });
        let made = &mut self.worlds[at].1;
        made.renew(generator);
        made
    }

    /// How many chunks are made, over every world.
    pub fn len(&self) -> usize {
        self.worlds.iter().map(|(_, made)| made.len()).sum()
    }

    /// Whether no chunk is made.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many chunks were made, and dropped, since the world's first was.
    pub fn counts(&self) -> [u64; 2] {
        let made = self.worlds.iter().map(|(_, made)| made.made_count).sum();
        let dropped = self.worlds.iter().map(|(_, made)| made.dropped_count).sum();
        [made, dropped]
    }
}

/// Makes each [`TileWorld`]'s chunks around its streaming sources, and drops those nothing asked
/// for this tick or the last, as [`TileChunks`] says. Ticks run it before animation steps.
///
/// A world without tile worlds costs a lookup. A world whose sources stand still allocates nothing.
pub fn stream(world: &mut World) {
    if world.component::<TileWorld>().is_none() {
        return;
    }
    added(world);
    world.resource_scope(|world, chunks: &mut TileChunks| chunks.stream(world));
}

/// Adds the world's [`TileChunks`] if it has none.
pub(crate) fn added(world: &mut World) {
    if world.resource::<TileChunks>().is_none() {
        world.insert_resource(TileChunks::default());
        world.measure_resource::<TileChunks>();
    }
}

impl TileChunks {
    fn stream(&mut self, world: &World) {
        self.pass += 1;
        let pass = self.pass;
        let Self {
            worlds,
            wanted,
            kept,
            ..
        } = self;
        worlds.retain(|(entity, _)| world.get::<TileWorld>(*entity).is_some());
        for (entity, tiles) in world.query::<(Entity, &TileWorld)>() {
            let Ok(placed) = world.global_transform(entity) else {
                continue;
            };
            let inverse = placed.matrix.inverse();
            let scale = placed.matrix.matrix3.x_axis.truncate().length();
            let scale = scale.min(placed.matrix.matrix3.y_axis.truncate().length());
            if !(scale.is_finite() && scale > 0.0) {
                continue;
            }
            wanted.clear();
            kept.clear();
            for (source, streaming) in world.query::<(Entity, &StreamingSource)>() {
                let Ok(at) = world.global_transform(source) else {
                    continue;
                };
                let radius = f64::from(streaming.radius) / scale;
                let local = local_tile(&inverse, at.matrix.translation.truncate());
                around(local, radius, wanted);
                around(local, radius + f64::from(SIDE), kept);
            }
            let at = worlds.binary_search_by_key(&entity.to_bits(), |(it, _)| it.to_bits());
            let at = at.unwrap_or_else(|at| {
                worlds.insert(at, (entity, Made::default()));
                at
            });
            let made = &mut worlds[at].1;
            made.renew(Generator::of(world, entity));
            made.want(wanted, pass, tiles.most as usize);
            for &key in kept.iter() {
                made.keep(key, pass);
            }
            // What physics asked for last tick stays, as it asks again after this.
            made.drop_before(pass - 1);
        }
    }
}

/// Where `point`, in the world, is in the tile space whose inverse is `inverse`: the column and row,
/// fractional.
#[doc(hidden)]
pub fn local_tile(inverse: &DAffine3, point: DVec2) -> DVec2 {
    let local = inverse.transform_point3(point.extend(0.0));
    DVec2::new(local.x, -local.y)
}

/// Pushes onto `keys` each chunk whose nearest tile edge is within `radius` tiles of `at`, a column
/// and row, at most [`MOST_REACH`] chunks each way from `at`'s chunk, rows first.
#[doc(hidden)]
pub fn around(at: DVec2, radius: f64, keys: &mut Vec<ChunkKey>) {
    if !(at.is_finite() && radius.is_finite() && radius >= 0.0) {
        return;
    }
    let side = f64::from(SIDE);
    let chunk = |at: f64| (at / side).floor();
    let [x, y] = [chunk(at.x), chunk(at.y)];
    let reach = ((radius / side).ceil()).min(MOST_REACH as f64);
    let fits = |at: f64| (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&at);
    for row in (y - reach) as i64..=(y + reach) as i64 {
        for column in (x - reach) as i64..=(x + reach) as i64 {
            let [left, top] = [column as f64 * side, row as f64 * side];
            let dx = (left - at.x).max(at.x - left - side).max(0.0);
            let dy = (top - at.y).max(at.y - top - side).max(0.0);
            if dx * dx + dy * dy <= radius * radius && fits(column as f64) && fits(row as f64) {
                keys.push([column as i32, row as i32]);
            }
        }
    }
}
