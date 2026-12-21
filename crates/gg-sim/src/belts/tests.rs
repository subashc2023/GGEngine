use super::*;
use crate::{Asleep, Transform};
use gg_world::WorldInternal;

/// A line of `length` steps holding items of `kinds` at `places`, front first.
fn line(length: u32, places: &[(u32, u32)]) -> Belt {
    let mut belt = Belt {
        length,
        ..Belt::default()
    };
    for &(at, kind) in places {
        assert!(belt.insert(at, kind), "room at {at}");
    }
    belt
}

fn places(belt: &Belt) -> Vec<(u32, u32)> {
    belt.places().collect()
}

#[test]
fn items_move_to_the_front_and_pack_behind_it() {
    let mut belt = line(1024, &[(900, 1), (500, 2), (100, 3)]);
    for _ in 0..20 {
        belt.advance();
    }
    assert_eq!(places(&belt), [(1024, 1), (660, 2), (260, 3)]);
    // The front item rests while the rest come up behind it, `spacing` apart.
    for _ in 0..200 {
        belt.advance();
    }
    assert_eq!(places(&belt), [(1024, 1), (960, 2), (896, 3)]);
    assert_eq!(belt.moving, 3, "every item is packed");
    assert_eq!(belt.front(), Some(1));
    // Taking the front lets the queue move on together.
    assert_eq!(belt.take_front(), Some(1));
    belt.advance();
    assert_eq!(places(&belt), [(968, 2), (904, 3)]);
}

#[test]
fn items_go_on_and_come_off_at_points_where_theres_room() {
    let mut belt = line(1024, &[(512, 1)]);
    assert!(!belt.insert(560, 2), "too near the item ahead");
    assert!(!belt.insert(470, 2), "too near the item behind");
    assert!(!belt.insert(1025, 2), "past the front");
    assert!(belt.insert(576, 2));
    assert!(belt.insert(448, 3));
    assert!(belt.insert(1024, 4), "at the front");
    assert!(belt.insert(0, 5), "at the start");
    assert_eq!(
        places(&belt),
        [(1024, 4), (576, 2), (512, 1), (448, 3), (0, 5)]
    );
    assert_eq!(belt.take(500, 8), None, "nothing within reach");
    assert_eq!(belt.take(500, 12), Some(1));
    // Of two as near, the one nearer the front.
    assert_eq!(belt.take(512, 64), Some(2));
    assert_eq!(places(&belt), [(1024, 4), (448, 3), (0, 5)]);
    assert!(!belt.room_at_start());
    assert_eq!(belt.take(0, 0), Some(5));
    assert!(belt.room_at_start());
}

/// Spawns `belts`, each feeding the next by index where `feeds` says, and returns them.
fn spawn(world: &mut World, belts: Vec<Belt>) -> Vec<Entity> {
    belts
        .into_iter()
        .map(|belt| world.spawn((Transform::IDENTITY, belt)))
        .collect()
}

fn belt(world: &World, entity: Entity) -> &Belt {
    world.get::<Belt>(entity).expect("a line")
}

#[test]
fn a_line_hands_its_items_to_the_line_it_feeds_until_that_one_is_full() {
    let mut world = World::default();
    let lines = spawn(&mut world, vec![line(1024, &[]), line(256, &[])]);
    let first = world.get_mut::<Belt>(lines[0]).expect("a line");
    first.feeds = Some(lines[1]);
    for n in 0..12 {
        assert!(first.insert(1024 - n * 64, n));
    }
    // Twice the time it takes to cross the second line at 8 steps a tick.
    for _ in 0..64 {
        step_belts(&mut world);
    }
    // The second holds as many as fit, the first the rest, packed behind its front.
    let [first, second] = [0, 1].map(|n| belt(&world, lines[n]));
    assert_eq!(
        places(second),
        [(256, 0), (192, 1), (128, 2), (64, 3), (0, 4)]
    );
    assert_eq!(first.front(), Some(5), "blocked, in the order they went on");
    let waiting: Vec<_> = (5..12).map(|kind| (1024 - (kind - 5) * 64, kind)).collect();
    assert_eq!(places(first), waiting);
}

#[test]
fn lines_merging_into_one_take_turns_by_id() {
    let mut world = World::default();
    let full = |kind| line(512, &[(512, kind), (448, kind), (384, kind)]);
    let lines = spawn(&mut world, vec![full(1), full(2), line(4096, &[])]);
    for &feeder in &lines[..2] {
        let belt = world.get_mut::<Belt>(feeder).expect("a line");
        belt.feeds = Some(lines[2]);
    }
    // Into the side of the third, a quarter of the way along.
    world.get_mut::<Belt>(lines[1]).expect("a line").feeds_at = 1024;
    step_belts(&mut world);
    let least = (lines[..2].iter())
        .min_by_key(|&&line| world.id(line))
        .expect("two");
    let merged = lines[2];
    let first = if *least == lines[0] { 1 } else { 2 };
    let at = if first == 1 { 0 } else { 1024 };
    assert_eq!(
        places(belt(&world, merged)),
        [(at, first)],
        "one a tick, the least ID's"
    );
    for _ in 0..200 {
        step_belts(&mut world);
    }
    let kinds: Vec<_> = belt(&world, merged)
        .places()
        .map(|(_, kind)| kind)
        .collect();
    assert_eq!(kinds, [2, 2, 2, 1, 1, 1], "side entries lead");
    assert!(lines[..2].iter().all(|&line| belt(&world, line).is_empty()));
}

/// `moves` is false only where `advance` changes nothing and brings no item to rest: lines empty,
/// packed, stopped, and with `moving` past their items.
#[test]
fn a_line_that_does_not_move_advances_to_itself() {
    let lines = [
        line(256, &[]),
        line(256, &[(200, 1)]),
        line(1024, &[(900, 1), (500, 2), (100, 3)]),
        Belt {
            speed: 0,
            ..line(1024, &[(500, 1)])
        },
        Belt {
            moving: 7,
            ..line(1024, &[(500, 1)])
        },
    ];
    let mut still = 0;
    for mut belt in lines {
        for _ in 0..200 {
            let (before, moves) = (belt.clone(), belt.moves());
            let came = belt.advance();
            if !moves {
                still += 1;
                assert!(!came && belt == before, "{before:?}");
            }
        }
    }
    assert!(still > 400, "{still}");
}

/// A step writes only the lines that move: a line whose items all rest, or that holds none, stays
/// unmarked, so the hash and a server's states skip it.
#[test]
fn a_step_marks_only_the_lines_that_move() {
    let mut world = World::default();
    let rests = world.spawn((Transform::IDENTITY, line(256, &[(200, 1)])));
    let empty = world.spawn((Transform::IDENTITY, line(256, &[])));
    let moves = world.spawn((Transform::IDENTITY, line(4096, &[(0, 2)])));
    for _ in 0..20 {
        step_belts(&mut world);
    }
    assert_eq!(belt(&world, rests).front(), Some(1), "at rest");
    world.advance();
    let tick = world.change_tick();
    step_belts(&mut world);
    let id = world.component::<Belt>().expect("registered");
    let marked = |entity| {
        let (table, row) = world.table_row(entity).expect("alive");
        let marks = world.tables()[table as usize].changed(id);
        marks.expect("a column").row(row as usize) == tick
    };
    assert_eq!([rests, empty, moves].map(marked), [false, false, true]);
}

#[test]
fn an_item_resting_at_the_front_wakes_what_waits_for_it() {
    let mut world = World::default();
    let machine = world.spawn(Transform::IDENTITY);
    world.sleep(machine, None).expect("alive");
    let mut input = line(256, &[(200, 7)]);
    input.wakes = Some(machine);
    let input = world.spawn((Transform::IDENTITY, input));
    for _ in 0..6 {
        step_belts(&mut world);
    }
    assert_eq!(world.get::<Asleep>(machine), Some(&Asleep { until: None }));
    step_belts(&mut world);
    assert_eq!(belt(&world, input).front(), Some(7));
    assert_eq!(world.get::<Asleep>(machine), None, "woken as it arrived");
}

/// A world of lines in a ring, each fed by the one before, and a copy of it, step alike and keep
/// their hashes; a scene of them saves and loads to the same hash.
#[test]
fn rings_of_lines_step_alike_in_copies_and_scenes() {
    let mut world = World::default();
    let lines: Vec<Entity> = (0..12)
        .map(|n| {
            let items: Vec<(u32, u32)> = (0..n % 5).map(|i| (1024 - i * 100, n)).collect();
            let belt = Belt {
                speed: 3 + n % 4,
                ..line(1024, &items)
            };
            world.spawn((Transform::IDENTITY, belt))
        })
        .collect();
    for (n, &entity) in lines.iter().enumerate() {
        let next = lines[(n + 1) % lines.len()];
        world.get_mut::<Belt>(entity).expect("a line").feeds = Some(next);
    }
    let mut copy = world.clone();
    for tick in 0..400 {
        step_belts(&mut world);
        step_belts(&mut copy);
        assert_eq!(world.hash(), copy.hash(), "tick {tick}");
    }
    let held: usize = lines.iter().map(|&line| belt(&world, line).len()).sum();
    assert_eq!(
        held,
        (0..12).map(|n| n % 5).sum::<u32>() as usize,
        "none lost"
    );
    let roots = lines.clone();
    let scene = world.save_scene(&roots).expect("saved");
    let mut loaded = World::default();
    loaded.register::<Transform>().expect("registered");
    loaded.register::<Belt>().expect("registered");
    loaded.load_scene(&scene).expect("loaded");
    assert_eq!(loaded.hash().content, world.hash().content);
}

/// Inserting one item into a huge belt reserves a small initial capacity rather than gigabytes.
#[test]
fn inserting_into_a_huge_belt_caps_initial_reservation() {
    let mut belt = Belt {
        length: u32::MAX,
        spacing: 1,
        ..Belt::default()
    };
    assert!(belt.insert(0, 7));
    assert_eq!(belt.len(), 1);
    let capacity = belt.items.capacity();
    assert!(capacity <= 64, "capacity {capacity}");
}
