//! What a world's memory holds, by table and component, and what it keeps beside them.
//!
//! Counts are of the room containers hold, not their lengths, so a list grown and emptied still
//! counts. A hash map's room is estimated from its capacity as `std`'s maps lay it out.

use std::collections::HashMap;
use std::mem::size_of;

use super::{EntityId, Meta, World};

/// A world's memory in bytes, from [`World::memory`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    /// The living entities.
    pub entities: usize,
    /// Each table, in the order made.
    pub tables: Vec<TableMemory>,
    /// Each slot's generation, place and links, persistent ID and interpolation reset, and the free
    /// slots.
    pub slots: usize,
    /// The index of living entities by ID, and of the IDs vacant slots keep.
    pub ids: usize,
    /// Each resource counted, by its type's name, such as a [`ChunkIndex`](crate::ChunkIndex).
    pub resources: Vec<(&'static str, usize)>,
}

/// A table's memory in bytes, in [`Memory`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableMemory {
    pub rows: usize,
    /// Each column's component's name, its rows' room, and what its values hold on the heap as
    /// [`Component::heap_bytes`](super::Component::heap_bytes) counts it.
    pub columns: Vec<(String, usize, usize)>,
    /// When each row last changed, a tick per row per column and one for joining.
    pub change_ticks: usize,
    /// Each row's entity.
    pub entities: usize,
    /// Each row's term of the world's hash, and its blocks' digests.
    pub hashed: usize,
}

impl Memory {
    /// All its bytes.
    pub fn total(&self) -> usize {
        let tables = self.tables.iter().map(TableMemory::total).sum::<usize>();
        let resources = self.resources.iter().map(|(_, bytes)| bytes).sum::<usize>();
        tables + self.slots + self.ids + resources
    }

    /// Its columns' bytes by component name, in name order: rows' room, then heap.
    pub fn by_component(&self) -> Vec<(&str, usize, usize)> {
        let mut by_name: Vec<(&str, usize, usize)> = Vec::new();
        let columns = self.tables.iter().flat_map(|table| &table.columns);
        for (name, room, heap) in columns {
            match by_name.iter_mut().find(|(had, ..)| had == name) {
                Some((_, rooms, heaps)) => {
                    *rooms += room;
                    *heaps += heap;
                }
                None => by_name.push((name, *room, *heap)),
            }
        }
        by_name.sort_unstable_by_key(|&(name, ..)| name);
        by_name
    }

    /// The bytes its tables keep beside their values: change ticks, entities and hash state.
    pub fn table_overhead(&self) -> [usize; 3] {
        let each = self.tables.iter();
        each.fold([0; 3], |[ticks, entities, hashed], table| {
            [
                ticks + table.change_ticks,
                entities + table.entities,
                hashed + table.hashed,
            ]
        })
    }
}

impl TableMemory {
    /// All its bytes.
    pub fn total(&self) -> usize {
        let columns = self.columns.iter().map(|(_, room, heap)| room + heap);
        columns.sum::<usize>() + self.change_ticks + self.entities + self.hashed
    }
}

/// The bytes `map`'s table holds, estimated from its capacity: a power of two of buckets, at most
/// 7/8 full, each an entry and a control byte, plus a group of control bytes.
pub(crate) fn map_bytes<K, V, S>(map: &HashMap<K, V, S>) -> usize {
    let capacity = map.capacity();
    if capacity == 0 {
        return 0;
    }
    let buckets = match capacity < 8 {
        true => (capacity + 1).next_power_of_two(),
        false => (capacity * 8 / 7).next_power_of_two(),
    };
    buckets * (size_of::<(K, V)>() + 1) + 16
}

impl World {
    /// The bytes the room of its tables' rows and of its slots takes, about, from their
    /// capacities: room its rows and entities may have left, which a copy into its memory keeps.
    ///
    /// It reads capacities, which differ between peers, so it may steer memory, never what peers
    /// compare.
    pub(crate) fn room_bytes(&self) -> u64 {
        let tables = self.tables.iter();
        let tables: usize = tables.map(|table| table.room_bytes(&self.components)).sum();
        let slots = self.meta.capacity() * size_of::<Meta>()
            + self.entity_ids.capacity() * size_of::<Option<EntityId>>()
            + self.resets.capacity() * size_of::<u64>()
            + self.free.capacity() * size_of::<u32>();
        (tables + slots) as u64
    }

    /// What its memory holds, in bytes, by table and component, and what it keeps beside them.
    ///
    /// It visits every value of a type that counts its heap bytes, so call it for a report, not
    /// each tick.
    pub fn memory(&self) -> Memory {
        let tables = self.tables.iter().map(|table| {
            let columns = table.components().iter().zip(table.columns().iter());
            let columns = columns.map(|(&id, column)| {
                let [room, heap] = column.bytes();
                (self.components.name(id).to_owned(), room, heap)
            });
            let [change_ticks, entities, hashed] = table.overhead();
            TableMemory {
                rows: table.entities().len(),
                columns: columns.collect(),
                change_ticks,
                entities,
                hashed,
            }
        });
        let tables: Vec<TableMemory> = tables.collect();
        let slots = self.meta.capacity() * size_of::<Meta>()
            + self.entity_ids.capacity() * size_of::<Option<EntityId>>()
            + self.resets.capacity() * size_of::<u64>()
            + self.free.capacity() * size_of::<u32>();
        Memory {
            entities: tables.iter().map(|table| table.rows).sum(),
            tables,
            slots,
            ids: map_bytes(&self.by_id) + map_bytes(&self.kept),
            resources: self.resources.bytes().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Belt, Transform};

    /// A world's memory counts each table's columns, what belts' items hold, and its chunk
    /// indexes, and its copies count the same.
    #[test]
    fn memory_counts_columns_heaps_and_indexes() {
        let mut world = World::seeded(1);
        assert_eq!(world.memory().total(), 0, "an empty world holds nothing");
        for n in 0..100 {
            world.spawn(Transform::from_xyz(f64::from(n), 0.0, 0.0));
        }
        let mut belt = Belt::default();
        for at in 0..8 {
            belt.insert(belt.length - at * 100, 0);
        }
        world.spawn((Transform::IDENTITY, belt));
        let memory = world.memory();
        assert_eq!(memory.entities, 101);
        assert_eq!(
            memory.tables.iter().map(|table| table.rows).sum::<usize>(),
            101
        );
        let components = memory.by_component();
        let transform = components
            .iter()
            .find(|(name, ..)| name.ends_with("Transform"));
        let transform = transform.expect("a Transform column");
        assert!(transform.1 >= 101 * size_of::<Transform>());
        let belts = components.iter().find(|(name, ..)| name.ends_with("Belt"));
        assert!(belts.expect("a Belt column").2 >= 8 * 8, "its items");
        assert!(memory.slots >= 101 * size_of::<Meta>());
        assert!(memory.ids >= 101 * 16, "the ID index");
        assert!(memory.resources.is_empty());

        world.chunk_index::<Transform>();
        let indexed = world.memory();
        let [(name, bytes)] = indexed.resources[..] else {
            panic!("one index: {:?}", indexed.resources);
        };
        assert!(
            name.contains("ChunkIndex") && bytes > 101 * 8,
            "{name}: {bytes}"
        );
        assert_eq!(
            world.clone().memory().resources.len(),
            1,
            "a copy counts it"
        );
        assert!(indexed.total() > memory.total());
    }
}
