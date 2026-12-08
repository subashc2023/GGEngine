//! A world's memory, with the simulations' resources and components in it.

use crate::ecs::*;
use crate::{Belt, Transform, WorldChunks};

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
