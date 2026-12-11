//! What's where: the root entities of a component type, indexed by the chunk of the world they
//! stand in, for the simulation to ask which are in a tile, a rectangle or a radius.
//!
//! A [`ChunkIndex<T>`] is a world resource that [`World::chunk_index`](WorldChunks::chunk_index)
//! brings up to date from the tables' change ticks, so a still entity costs nothing. Chunks are
//! [`CHUNK`] units on a side, the same chunks drawing culls sprites by (`draw`'s
//! index).
//!
//! The two indexes share the chunk's size and key, so a chunk is one region to drawing and to the
//! simulation. They share nothing else, because they differ:
//!
//! | | Drawing's | This one |
//! |---|---|---|
//! | Holds | rows of tables that only draw root sprites, with each row's reach | root entities of one component type, by position |
//! | Lives | outside the world, kept by the renderer between frames | in the world, as a resource ticks read |
//! | Order | members as they joined, since a frame sorts what it draws | members by entity ID, so answers don't depend on history |
//! | Brought up to date | once a frame | on any call, mid-tick too |

use std::collections::HashMap;
use std::marker::PhantomData;

use gg_core::math::{DVec2, IVec2};
use gg_world::WorldInternal;

use crate::ecs::{ComponentId, RUN, Table, marked_since};
use crate::sealed::Sealed;
use crate::{Component, Entity, EntityId, Parent, Transform, World};

/// A chunk's side, in world units: drawing's and the simulation's.
pub const CHUNK: f64 = 32.0;

/// The key of the chunk holding (`x`, `y`): its least corner over [`CHUNK`]. `None` for a NaN or a
/// point past `i32`'s chunks.
pub fn chunk_key(x: f64, y: f64) -> Option<[i32; 2]> {
    // Scalar floors: glam's go through libm, which takes a call each.
    let key = [(x / CHUNK).floor(), (y / CHUNK).floor()];
    let keys = f64::from(i32::MIN)..=f64::from(i32::MAX);
    // Written so a NaN key is refused.
    (keys.contains(&key[0]) && keys.contains(&key[1])).then(|| key.map(|key| key as i32))
}

/// The root entities with a `T` and a [`Transform`], by the chunk of the XY plane their translation
/// is in.
///
/// - **What.** An entity is indexed while it has a `T` and a `Transform` and no [`Parent`], and its
///   translation's X and Y are numbers within `i32`'s chunks. A child isn't indexed: its place is
///   its parent's to say.
/// - **Up to date.** [`World::chunk_index`](WorldChunks::chunk_index) brings it up to date before
///   it answers. It looks only at the rows that joined, left or moved since it last did, so still
///   entities cost nothing. A world copied, restored or replaced is indexed afresh.
/// - **Order.** A chunk's members are in entity ID order. Answers go chunk by chunk, rows of chunks
///   from least Y to most and each row from least X, then by ID. So two worlds with the same
///   entities in the same places answer alike, however they came to be: a restored world, a
///   lockstep joiner and a replay agree with the world they copy.
/// - **Copies.** Its copy is empty, so a snapshot pays nothing for it. A restored world indexes
///   afresh on its first call.
///
/// ```
/// # mod gg_engine {
/// #     pub use gg_core::math;
/// #     pub use gg_sim::WorldChunks;
/// #     pub use gg_world::{Name, Transform, World};
/// # }
/// use gg_engine::math::{DVec2, DVec3, IVec2};
/// use gg_engine::{Name, Transform, World, WorldChunks};
///
/// let mut world = World::default();
/// let at = |x, y| Transform::from_translation(DVec3::new(x, y, 0.0));
/// let near = world.spawn((at(1.5, 2.5), Name("near".to_owned())));
/// world.spawn((at(100.5, 2.5), Name("far".to_owned())));
/// let index = world.chunk_index::<Name>();
/// assert_eq!(index.on_tile(IVec2::new(1, 2)).collect::<Vec<_>>(), [near]);
/// let round = index.in_radius(DVec2::ZERO, 10.0);
/// assert_eq!(round.collect::<Vec<_>>(), [near]);
/// ```
pub struct ChunkIndex<T> {
    /// The serial of the world indexed, and its change tick when last brought up to date.
    indexed: Option<(u64, u64)>,
    chunks: Vec<Chunk>,
    /// Each chunk's index by key. Looked up, never iterated.
    lookup: HashMap<[i32; 2], u32>,
    /// The chunks with members ever, by key, Y then X: answers' order.
    order: Vec<([i32; 2], u32)>,
    /// Where each slot's indexed entity is, by slot.
    slots: Vec<Slot>,
    /// Each table's place in the index, by table index.
    tables: Vec<Indexed>,
    /// Entities that left a table since the last update, to look at again.
    left: Vec<Entity>,
    kind: PhantomData<fn() -> T>,
}

/// A chunk's members, by ID.
struct Chunk {
    key: [i32; 2],
    members: Vec<(EntityId, Entity)>,
}

/// Where a slot's indexed entity is.
#[derive(Clone, Copy)]
struct Slot {
    /// The entity, or [`Entity::DEAD`] if the slot has none indexed.
    entity: Entity,
    id: Option<EntityId>,
    chunk: u32,
    at: DVec2,
}

impl Slot {
    const NONE: Self = Self {
        entity: Entity::DEAD,
        id: None,
        chunk: 0,
        at: DVec2::ZERO,
    };
}

/// A table's place in the index.
#[derive(Default)]
struct Indexed {
    /// Whether its rows are indexed.
    on: bool,
    /// Each row's entity when last brought up to date. Taking a row out moves the last row into its
    /// place without marking it, so a row whose entity differs is looked at afresh.
    entities: Vec<Entity>,
}

impl<T> Default for ChunkIndex<T> {
    fn default() -> Self {
        Self {
            indexed: None,
            chunks: Vec::new(),
            lookup: HashMap::new(),
            order: Vec::new(),
            slots: Vec::new(),
            tables: Vec::new(),
            left: Vec::new(),
            kind: PhantomData,
        }
    }
}

impl<T> ChunkIndex<T> {
    /// Forgets every entity, keeping the memory of the slots and tables.
    fn reset(&mut self) {
        self.indexed = None;
        self.chunks.clear();
        self.lookup.clear();
        self.order.clear();
        self.slots.clear();
        self.tables.clear();
        self.left.clear();
    }
}

/// Empty: a copy indexes afresh.
impl<T> Clone for ChunkIndex<T> {
    fn clone(&self) -> Self {
        Self::default()
    }

    /// Forgets everything, keeping the memory.
    fn clone_from(&mut self, _: &Self) {
        self.reset();
    }
}

/// What chunk indexes add to [`World`]: the [`ChunkIndex`] of a component, kept up to date.
///
/// It's implemented only for `World`. The prelude brings it in scope.
pub trait WorldChunks: Sealed {
    /// The root entities with a `T` and a [`Transform`], indexed by chunk ([`ChunkIndex`]), brought
    /// up to date.
    ///
    /// The world keeps the index as a resource. Bringing it up to date costs the entities that
    /// joined, left or moved since the last call. Once grown, it allocates nothing for entities
    /// that come and go within the chunks it has.
    fn chunk_index<T: Component>(&mut self) -> &ChunkIndex<T>;
}

impl WorldChunks for World {
    fn chunk_index<T: Component>(&mut self) -> &ChunkIndex<T> {
        if self.resource::<ChunkIndex<T>>().is_none() {
            self.insert_resource(ChunkIndex::<T>::default());
            self.measure_resource::<ChunkIndex<T>>();
        }
        let changed = self.resource_scope(|world, index: &mut ChunkIndex<T>| index.update(world));
        if changed == Some(true) {
            // Marks from here on are past the tick it was brought up to date at.
            self.advance();
        }
        self.resource::<ChunkIndex<T>>().expect("inserted")
    }
}

impl<T: Component> crate::ecs::Measure for ChunkIndex<T> {
    fn bytes(&self) -> usize {
        let members = self.chunks.iter().map(|chunk| chunk.members.capacity());
        let entities = self.tables.iter().map(|table| table.entities.capacity());
        size_of::<Self>()
            + self.chunks.capacity() * size_of::<Chunk>()
            + members.sum::<usize>() * size_of::<(EntityId, Entity)>()
            + crate::ecs::map_bytes(&self.lookup)
            + self.order.capacity() * size_of::<([i32; 2], u32)>()
            + self.slots.capacity() * size_of::<Slot>()
            + self.tables.capacity() * size_of::<Indexed>()
            + (entities.sum::<usize>() + self.left.capacity()) * size_of::<Entity>()
    }
}

impl<T: Component> ChunkIndex<T> {
    /// Brings it up to date with `world`. Returns whether it looked at a change, after which the
    /// world's change tick must move on.
    fn update(&mut self, world: &World) -> bool {
        let now = world.change_tick();
        let since = match self.indexed {
            Some((serial, tick)) if serial == world.serial() => Some(tick),
            _ => {
                self.reset();
                None
            }
        };
        let columns = [
            world.component::<T>(),
            world.component::<Transform>(),
            world.component::<Parent>(),
        ];
        let [Some(kind), Some(transform), parent] = columns else {
            self.indexed = Some((world.serial(), now));
            return false;
        };
        self.slots.resize(world.slots(), Slot::NONE);
        self.tables
            .resize_with(world.tables().len(), Default::default);
        let mut changed = since.is_none();
        for (index, rows) in world.tables().iter().enumerate() {
            let on = rows.has(kind) && rows.has(transform) && !parent.is_some_and(|p| rows.has(p));
            let was = self.tables[index].on;
            if !on {
                if was {
                    changed = true;
                    let gone = &mut self.tables[index];
                    gone.on = false;
                    self.left.append(&mut gone.entities);
                }
                continue;
            }
            let marks = [rows.joined(), rows.changed(transform).expect("it has one")];
            let known = &self.tables[index].entities;
            let len = rows.entities().len();
            let swapped = !was || len != known.len() || since.is_none_or(|t| marks[0].since(t));
            let moved = since.is_none_or(|tick| marks[1].since(tick));
            if !swapped && !moved {
                continue;
            }
            changed = true;
            self.update_table(world, index, rows, transform, since, swapped);
        }
        for at in 0..self.left.len() {
            let entity = self.left[at];
            let slot = self.slots[entity.slot()];
            let still = world.table_row(entity).is_some_and(|(table, _)| {
                (self.tables.get(table as usize)).is_some_and(|indexed| indexed.on)
            });
            if slot.entity == entity && !still {
                self.remove(entity.slot());
            }
        }
        self.left.clear();
        if changed {
            self.indexed = Some((world.serial(), now));
        }
        changed
    }

    /// Brings table `index`'s rows up to date: those whose transforms changed since `since`, and,
    /// where rows may have been `swapped` in or out, those of other entities than before.
    fn update_table(
        &mut self,
        world: &World,
        index: usize,
        rows: &Table,
        transform: ComponentId,
        since: Option<u64>,
        swapped: bool,
    ) {
        let entities = rows.entities();
        let transforms = rows.column::<Transform>(transform).expect("it has one");
        let marks = rows.changed(transform).expect("it has one");
        let mut known = std::mem::take(&mut self.tables[index].entities);
        let since = since.filter(|&tick| self.tables[index].on && !marks.all_since(tick));
        let place = |this: &mut Self, row: usize| {
            let entity = entities[row];
            let id = world.id(entity).expect("a row's entity is alive");
            this.place(entity, id, transforms[row].translation.truncate());
        };
        match since {
            None => (0..entities.len()).for_each(|row| place(self, row)),
            Some(tick) => {
                marked_since(&[marks], entities.len(), tick).for_each(|row| place(self, row))
            }
        }
        if swapped {
            // Rows of other entities than before: those gone, to look at once every table has
            // been, and those come. Runs alike are passed whole.
            let len = entities.len().max(known.len());
            for run in 0..len.div_ceil(RUN) {
                let rows = run * RUN..len.min((run + 1) * RUN);
                let within = |of: &[Entity]| rows.start.min(of.len())..rows.end.min(of.len());
                if entities[within(entities)] == known[within(&known)] {
                    continue;
                }
                for row in rows {
                    let (was, now) = (known.get(row), entities.get(row));
                    if was == now {
                        continue;
                    }
                    if let Some(&was) = was {
                        self.left.push(was);
                    }
                    if now.is_some() && since.is_some() {
                        place(self, row);
                    }
                }
            }
        }
        if swapped {
            known.clear();
            known.extend_from_slice(entities);
        }
        let indexed = &mut self.tables[index];
        indexed.entities = known;
        indexed.on = true;
    }

    /// Indexes `entity`, of ID `id`, at `at`, out of the place it or its slot's last entity had.
    fn place(&mut self, entity: Entity, id: EntityId, at: DVec2) {
        let slot = entity.slot();
        let had = self.slots[slot];
        let key = chunk_key(at.x, at.y);
        if had.entity == entity && key == Some(self.chunks[had.chunk as usize].key) {
            self.slots[slot].at = at;
            return;
        }
        self.remove(slot);
        let Some(key) = key else {
            return;
        };
        let chunk = match self.lookup.get(&key) {
            Some(&chunk) => chunk,
            None => {
                let chunk = self.chunks.len() as u32;
                self.chunks.push(Chunk {
                    key,
                    members: Vec::new(),
                });
                self.lookup.insert(key, chunk);
                let place = self
                    .order
                    .partition_point(|&(other, _)| yx(other) < yx(key));
                self.order.insert(place, (key, chunk));
                chunk
            }
        };
        let members = &mut self.chunks[chunk as usize].members;
        let place = members.partition_point(|&(other, _)| other < id);
        members.insert(place, (id, entity));
        self.slots[slot] = Slot {
            entity,
            id: Some(id),
            chunk,
            at,
        };
    }

    /// Takes slot `slot`'s indexed entity, if any, out of its chunk.
    fn remove(&mut self, slot: usize) {
        let had = std::mem::replace(&mut self.slots[slot], Slot::NONE);
        let Some(id) = had.id else {
            return;
        };
        let members = &mut self.chunks[had.chunk as usize].members;
        if let Ok(place) = members.binary_search_by(|&(other, _)| other.cmp(&id)) {
            members.remove(place);
        }
    }

    /// How many entities it indexes.
    pub fn len(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.members.len()).sum()
    }

    /// Whether it indexes no entity.
    pub fn is_empty(&self) -> bool {
        self.chunks.iter().all(|chunk| chunk.members.is_empty())
    }

    /// Where indexed `entity` stands, its translation's X and Y; `None` if it isn't indexed.
    pub fn position(&self, entity: Entity) -> Option<DVec2> {
        let slot = self.slots.get(entity.slot())?;
        (slot.entity == entity).then_some(slot.at)
    }

    /// The entities in chunk `key`, the chunk from `key` times [`CHUNK`] to the next, by ID.
    pub fn in_chunk(&self, key: IVec2) -> impl Iterator<Item = Entity> + '_ {
        let chunk = self.lookup.get(&key.to_array());
        let members = chunk.map_or(&[][..], |&chunk| &self.chunks[chunk as usize].members);
        members.iter().map(|&(_, entity)| entity)
    }

    /// The entities on tile `tile`, the unit square from `tile` to `tile` + 1, by ID.
    pub fn on_tile(&self, tile: IVec2) -> impl Iterator<Item = Entity> + '_ {
        let least = tile.as_dvec2();
        let within = move |at: DVec2| at.cmpge(least).all() && at.cmplt(least + 1.0).all();
        self.within(least, least + 1.0, within)
    }

    /// The entities within the rectangle from `least` to `most`, edges included, chunk by chunk.
    pub fn in_rect(&self, least: DVec2, most: DVec2) -> impl Iterator<Item = Entity> + '_ {
        let within = move |at: DVec2| at.cmpge(least).all() && at.cmple(most).all();
        self.within(least, most, within)
    }

    /// The entities within `radius` of `middle`, the edge included, chunk by chunk.
    pub fn in_radius(&self, middle: DVec2, radius: f64) -> impl Iterator<Item = Entity> + '_ {
        let within = move |at: DVec2| at.distance_squared(middle) <= radius * radius;
        self.within(middle - radius, middle + radius, within)
    }

    /// The entities of the chunks the rectangle from `least` to `most` overlaps for which `within`
    /// holds of their positions, chunk by chunk.
    fn within<'a>(
        &'a self,
        least: DVec2,
        most: DVec2,
        within: impl Fn(DVec2) -> bool + Copy + 'a,
    ) -> impl Iterator<Item = Entity> + 'a {
        let key = |at: DVec2| {
            let key = (at / CHUNK).floor();
            let limit = |n: f64| n.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            [limit(key.x), limit(key.y)]
        };
        let (low, high) = (key(least), key(most));
        // A NaN corner overlaps nothing, nor does a rectangle turned inside out.
        let any = least.cmple(most).all() && !self.order.is_empty();
        let [first, last] =
            [self.order.first(), self.order.last()].map(|at| at.map_or(0, |at| at.0[1]));
        let rows = any.then(|| low[1].max(first)..=high[1].min(last));
        let order = &self.order;
        rows.into_iter()
            .flatten()
            .flat_map(move |y| {
                let start = order.partition_point(|&(other, _)| yx(other) < (y, low[0]));
                let end = order.partition_point(|&(other, _)| yx(other) <= (y, high[0]));
                order[start..end.max(start)].iter()
            })
            .flat_map(move |&(_, chunk)| self.chunks[chunk as usize].members.iter())
            .filter(move |&&(_, entity)| within(self.slots[entity.slot()].at))
            .map(|&(_, entity)| entity)
    }
}

/// A key as Y then X, the order answers go in.
fn yx(key: [i32; 2]) -> (i32, i32) {
    (key[1], key[0])
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Vec3};

    use super::*;
    use crate::{Name, Sprite};

    fn at(x: f64, y: f64) -> Transform {
        Transform::from_translation(DVec3::new(x, y, 0.0))
    }

    /// Every chunk's members, by key, for comparing indexes.
    fn members(index: &ChunkIndex<Name>) -> Vec<([i32; 2], Vec<Entity>, Vec<DVec2>)> {
        let chunks = index.order.iter().map(|&(key, chunk)| {
            let members = &index.chunks[chunk as usize].members;
            let entities: Vec<Entity> = members.iter().map(|&(_, entity)| entity).collect();
            let places = entities
                .iter()
                .map(|&entity| index.position(entity).expect("in"));
            (key, entities.clone(), places.collect())
        });
        chunks
            .filter(|(_, entities, _)| !entities.is_empty())
            .collect()
    }

    /// A world's index, built afresh.
    fn afresh(world: &World) -> Vec<([i32; 2], Vec<Entity>, Vec<DVec2>)> {
        let mut index = ChunkIndex::<Name>::default();
        index.update(world);
        members(&index)
    }

    #[test]
    fn tiles_rectangles_and_radii_find_what_stands_in_them() {
        let mut world = World::default();
        let name = |n: &str| Name(n.to_owned());
        let a = world.spawn((at(0.5, 0.5), name("a")));
        let b = world.spawn((at(-0.5, 0.5), name("b")));
        let c = world.spawn((at(40.0, 3.0), name("c")));
        let d = world.spawn((at(5.0, -70.0), name("d")));
        // Without a name, or under a parent, an entity isn't indexed.
        world.spawn(at(0.5, 0.5));
        let child = world.spawn((at(0.5, 0.5), name("child")));
        world.set_parent(child, Some(a)).expect("parented");
        let index = world.chunk_index::<Name>();
        assert_eq!(index.len(), 4);
        let found = |found: &mut dyn Iterator<Item = Entity>| found.collect::<Vec<_>>();
        assert_eq!(found(&mut index.on_tile(IVec2::ZERO)), [a]);
        assert_eq!(found(&mut index.on_tile(IVec2::new(-1, 0))), [b]);
        assert_eq!(found(&mut index.in_chunk(IVec2::new(1, 0))), [c]);
        let every = found(&mut index.in_rect(DVec2::splat(-100.0), DVec2::splat(100.0)));
        // Chunk rows from the least Y: d's, then a's and b's (b's chunk first), then c's.
        assert_eq!(every, [d, b, a, c]);
        assert_eq!(
            found(&mut index.in_radius(DVec2::new(0.0, 0.5), 0.5)),
            [b, a]
        );
        assert_eq!(found(&mut index.in_radius(DVec2::new(40.0, 0.0), 3.0)), [c]);
        let none = DVec2::splat(f64::NAN);
        assert_eq!(found(&mut index.in_rect(none, DVec2::ZERO)), []);
        assert_eq!(index.position(d), Some(DVec2::new(5.0, -70.0)));
    }

    /// Moves, despawns, components given and taken and slots reused keep the index as one built
    /// afresh.
    #[test]
    fn an_index_kept_up_to_date_matches_one_built_afresh() {
        let mut world = World::default();
        let mut entities: Vec<Entity> = (0..300)
            .map(|n| {
                let n = f64::from(n);
                world.spawn((at(n * 3.7 - 500.0, n * 1.3), Name("piece".to_owned())))
            })
            .collect();
        world.chunk_index::<Name>();
        for round in 0..6_usize {
            for (n, &entity) in entities.iter().enumerate() {
                match (n + round) % 7 {
                    0 => {
                        let moved = world.get_mut::<Transform>(entity).expect("alive");
                        moved.translation.x += 33.0;
                    }
                    1 => world.insert(entity, Sprite::default()).expect("alive"),
                    2 if round % 2 == 1 => drop(world.remove::<Name>(entity)),
                    3 if round % 2 == 0 => {
                        world.insert(entity, Name("again".to_owned())).expect("in")
                    }
                    _ => {}
                }
            }
            for _ in 0..20 {
                let gone = entities.remove(round * 11 % entities.len());
                world.despawn(gone).expect("alive");
            }
            for n in 0..15 {
                let spawned = world.spawn((at(f64::from(n) * 9.0, -40.0), Name("new".to_owned())));
                entities.push(spawned);
            }
            if round == 3 {
                // A query changing every transform marks the column at once.
                for moved in world.query_mut::<&mut Transform>() {
                    moved.translation.y -= 17.0;
                }
            }
            let kept = members(world.chunk_index::<Name>());
            assert_eq!(kept, afresh(&world), "round {round}");
        }
        // A copy indexes afresh, alike.
        let mut copy = world.clone();
        assert!(
            copy.resource::<ChunkIndex<Name>>()
                .expect("copied")
                .is_empty()
        );
        assert_eq!(members(copy.chunk_index::<Name>()), afresh(&world));
    }

    /// Asking again without a change looks at nothing, and doesn't move the change tick on.
    #[test]
    fn still_entities_cost_nothing() {
        let mut world = World::default();
        for n in 0..50 {
            world.spawn((at(f64::from(n), 0.0), Name("still".to_owned())));
        }
        world.chunk_index::<Name>();
        let tick = world.change_tick();
        let index = world.resource_scope(|world, index: &mut ChunkIndex<Name>| index.update(world));
        assert_eq!(index, Some(false));
        world.chunk_index::<Name>();
        assert_eq!(world.change_tick(), tick);
        // A change after the call is found by the next.
        let moved = world.query::<(Entity, &Name)>().next().expect("one").0;
        world
            .get_mut::<Transform>(moved)
            .expect("alive")
            .translation = Vec3::new(90.0, 0.0, 0.0).as_dvec3();
        let index = world.chunk_index::<Name>();
        assert_eq!(
            index.in_chunk(IVec2::new(2, 0)).collect::<Vec<_>>(),
            [moved]
        );
    }
}
