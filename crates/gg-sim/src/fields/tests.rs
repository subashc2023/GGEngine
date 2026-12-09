//! Tests of fields on tiles: what they keep, how they flow, sleep and wake, and that copies,
//! restores and joiners step alike.

use gg_core::math::DVec3;

use super::*;
use crate::reflect::Value;
use crate::tile_world::SIDE;
use crate::{Machine, Tile, TileGen, Transform, Walker, step_colony};

/// A tile world without a generator, open but where `rows` put walls `#` and doors `+`, from tile
/// `at`, with `fields` on its entity, and a path grid unless `rooms` is false.
fn world_at(rows: &[&str], at: [i64; 2], fields: TileFields, rooms: bool) -> (World, Entity) {
    let mut world = World::seeded(3);
    let mut tiles = TileWorld {
        legend: vec![Tile::new('#', 0).solid(), Tile::new('+', 1)],
        ..TileWorld::default()
    };
    for (row, text) in (0..).zip(rows) {
        for (column, symbol) in (0..).zip(text.chars()) {
            if symbol != '.' {
                tiles.set(None::<&TileGen>, [at[0] + column, at[1] + row], symbol);
            }
        }
    }
    let grid = world.spawn((Transform::IDENTITY, tiles, fields));
    if rooms {
        let path = PathGrid {
            doors: "+".into(),
            ..PathGrid::default()
        };
        world.insert(grid, path).expect("alive");
    }
    (world, grid)
}

/// [`world_at`] from tile (0, 0) with default fields and a path grid.
fn world_of(rows: &[&str]) -> (World, Entity) {
    world_at(rows, [0, 0], TileFields::default(), true)
}

/// Steps `world`'s colony and fields `count` times, from tick `from`.
fn run(world: &mut World, from: &mut u64, count: u64) {
    for _ in 0..count {
        step_colony(world, Tick { number: *from });
        step_fields(world, Tick { number: *from });
        *from += 1;
    }
}

/// The sum of field `field`'s values over every chunk of `grid`'s fields, in 256ths.
fn total(world: &World, grid: Entity, field: FieldKind) -> i64 {
    let cells = &world.get::<TileFields>(grid).expect("fields").cells;
    let values = cells.keys().filter_map(|key| cells.get(key));
    values
        .map(|values| {
            values.fields[field.index()]
                .iter()
                .map(|&it| i64::from(it))
                .sum::<i64>()
        })
        .sum()
}

/// `world`'s value of `field` at `tile` of `grid`.
fn at(world: &World, grid: Entity, field: FieldKind, tile: [i64; 2]) -> f64 {
    world.tile_field(grid, field, tile).expect("fields")
}

/// A room of 6 by 4 open tiles inside walls, a door in its right wall, and open ground round it.
const ROOM: [&str; 6] = [
    "########", "#......#", "#......+", "#......#", "#......#", "########",
];

/// A room as [`ROOM`], its door a wall.
const SEALED: [&str; 6] = [
    "########", "#......#", "#......#", "#......#", "#......#", "########",
];

#[test]
fn a_sealed_room_keeps_its_heat_and_gas_to_the_unit() {
    let sealed = TileFields {
        matter: vec![Matter::new("#", 0.0, 0.0, 4.0)],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&SEALED, [0, 0], sealed, true);
    assert!(world.add_tile_field(grid, FieldKind::Temperature, [2, 2], 37.3));
    assert!(world.add_tile_field(grid, FieldKind::Gas, [5, 3], 11.1));
    let heat = total(&world, grid, FieldKind::Temperature);
    let gas = total(&world, grid, FieldKind::Gas);
    assert_eq!((heat, gas), (9549, 2842), "rounded to a 256th");
    let mut tick = 0;
    for _ in 0..20 {
        run(&mut world, &mut tick, 50);
        assert_eq!(total(&world, grid, FieldKind::Temperature), heat);
        assert_eq!(total(&world, grid, FieldKind::Gas), gas);
    }
    // Without a path grid, walls that pass heat keep it too: nothing is outdoors.
    let (mut open, grid) = world_at(&SEALED, [0, 0], TileFields::default(), false);
    open.add_tile_field(grid, FieldKind::Temperature, [2, 2], 200.0);
    let mut tick = 0;
    run(&mut open, &mut tick, 2000);
    assert_eq!(total(&open, grid, FieldKind::Temperature), 51_200);
    assert!(
        at(&open, grid, FieldKind::Temperature, [-1, 2]) > 20.0,
        "through the wall"
    );
}

#[test]
fn a_room_evens_out_and_sleeps() {
    let sealed = TileFields {
        matter: vec![Matter::new("#", 0.0, 0.0, 4.0)],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&SEALED, [0, 0], sealed, true);
    world.add_tile_field(grid, FieldKind::Temperature, [1, 1], 240.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 1500);
    let inside = (1..5).flat_map(|row| (1..7).map(move |column| [column, row]));
    let temperatures: Vec<f64> = inside
        .map(|tile| at(&world, grid, FieldKind::Temperature, tile))
        .collect();
    let [least, most] =
        [f64::min, f64::max].map(|pick| temperatures.iter().copied().reduce(pick).unwrap());
    // Settled, neighbors differ by less than a flow's unit: a tenth of a 256th's ten.
    assert!(most - least < 0.4, "evened: {least} to {most}");
    let (mean, tiles) = world
        .room_field(grid, FieldKind::Temperature, [3, 3])
        .expect("a room");
    assert_eq!(tiles, 24);
    assert_eq!(mean, 30.0, "240 degrees of heat over 24 tiles");
    assert_eq!(
        world.room_field(grid, FieldKind::Temperature, [0, 0]),
        None,
        "a wall"
    );
    // Settled, it sleeps.
    run(&mut world, &mut tick, 1000);
    let cells = &world.get::<TileFields>(grid).expect("fields").cells;
    assert_eq!(cells.awake(), 0, "asleep");
}

#[test]
fn walls_insulate() {
    // Heat beside a long wall's left, and the same beside open ground.
    let walled = ["....#...."; 41];
    let open = ["........."; 41];
    let mut across = [0.0; 2];
    for (rows, across) in [walled, open].iter().zip(&mut across) {
        let (mut world, grid) = world_at(rows, [0, 0], TileFields::default(), false);
        world.add_tile_field(grid, FieldKind::Temperature, [3, 20], 500.0);
        let mut tick = 0;
        run(&mut world, &mut tick, 60);
        *across = at(&world, grid, FieldKind::Temperature, [5, 20]);
    }
    let [past_wall, past_ground] = across;
    assert!(past_wall > 20.0, "some crosses: {past_wall}");
    assert!(
        past_ground - 20.0 > 10.0 * (past_wall - 20.0),
        "{past_wall} against {past_ground}"
    );
    // Gas doesn't cross a wall at all.
    let (mut world, grid) = world_at(&walled, [0, 0], TileFields::default(), false);
    world.add_tile_field(grid, FieldKind::Gas, [3, 20], 500.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 200);
    assert_eq!(at(&world, grid, FieldKind::Gas, [5, 20]), 0.0);
    assert!(at(&world, grid, FieldKind::Gas, [0, 20]) > 1.0);
}

/// The temperature outside [`ROOM`]'s door after a heater warms the room for `ticks`, its door
/// passed by a walker standing on it or not, and the room's mean.
fn leaked(open: bool, ticks: u64) -> (f64, f64) {
    let (mut world, grid) = world_of(&ROOM);
    let heater = world.spawn((
        Transform::from_translation(DVec3::new(2.5, -2.5, 0.0)),
        FieldSource {
            heat: 40.0,
            gas: 0.0,
        },
    ));
    world.set_parent(heater, Some(grid)).expect("alive");
    if open {
        world.spawn(Walker {
            tile: [7, 2],
            ..Walker::default()
        });
    }
    let mut tick = 0;
    run(&mut world, &mut tick, ticks);
    let mut doors = Vec::new();
    world.doors_passed(grid, &mut doors);
    assert_eq!(doors.len(), usize::from(open));
    let outside = at(&world, grid, FieldKind::Temperature, [8, 2]);
    let (mean, _) = world
        .room_field(grid, FieldKind::Temperature, [3, 3])
        .expect("a room");
    (outside, mean)
}

#[test]
fn a_door_passes_far_more_open_than_shut() {
    let (shut, shut_room) = leaked(false, 600);
    let (open, open_room) = leaked(true, 600);
    assert!(shut_room > 25.0, "the room warms: {shut_room}");
    assert!(
        open > shut + 0.5,
        "outside the door: {open} open, {shut} shut"
    );
    assert!(
        open_room < shut_room,
        "the room: {open_room} open, {shut_room} shut"
    );
}

#[test]
fn outdoors_relaxes_to_ambient_and_vents_gas_then_lets_go() {
    let (mut world, grid) = world_of(&["."]);
    world.add_tile_field(grid, FieldKind::Temperature, [40, 40], 300.0);
    world.add_tile_field(grid, FieldKind::Gas, [40, 40], 50.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 30);
    assert!(
        at(&world, grid, FieldKind::Temperature, [41, 40]) > 20.0,
        "spread"
    );
    run(&mut world, &mut tick, 3000);
    let cells = &world.get::<TileFields>(grid).expect("fields").cells;
    assert_eq!((cells.len(), cells.awake()), (0, 0), "back to untouched");
    assert_eq!(at(&world, grid, FieldKind::Temperature, [40, 40]), 20.0);
    assert_eq!(at(&world, grid, FieldKind::Gas, [41, 40]), 0.0);
    // Taking a wall down opens a sealed room to the outdoors, which then cools it.
    let (mut world, grid) = world_of(&SEALED);
    world.add_tile_field(grid, FieldKind::Temperature, [3, 2], 400.0);
    world.add_tile_field(grid, FieldKind::Gas, [3, 2], 40.0);
    run(&mut world, &mut tick, 600);
    let held = world
        .room_field(grid, FieldKind::Gas, [3, 2])
        .expect("a room")
        .0;
    assert!(held > 1.0, "{held}");
    let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
    tiles.set(None::<&TileGen>, [7, 2], '.');
    run(&mut world, &mut tick, 1200);
    assert_eq!(world.room_at(grid, [3, 2]), Some(RoomAt::Outdoors));
    let vented = at(&world, grid, FieldKind::Gas, [3, 2]);
    assert!(vented < held / 10.0, "{vented} of {held}");
}

#[test]
fn chunks_sleep_once_settled_and_wake_as_touched() {
    let sealed = TileFields {
        matter: vec![Matter::new("#", 0.0, 0.0, 4.0)],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&SEALED, [0, 0], sealed, true);
    let awake = |world: &World| world.get::<TileFields>(grid).expect("fields").cells.awake();
    let mut tick = 0;
    run(&mut world, &mut tick, 10);
    assert_eq!(awake(&world), 0, "nothing to step");
    world.add_tile_field(grid, FieldKind::Gas, [3, 2], 40.0);
    assert_eq!(awake(&world), 1);
    run(&mut world, &mut tick, 2000);
    assert_eq!(awake(&world), 0, "settled");
    let settled = world.hash();
    // A walker passing nothing, and a tile changed in a chunk with no field near, wake nothing.
    let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
    tiles.set(None::<&TileGen>, [200, 200], '#');
    run(&mut world, &mut tick, 1);
    assert_eq!(awake(&world), 0);
    // A door built into the room's wall wakes its chunk, and a walker opening it too.
    let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
    tiles.set(None::<&TileGen>, [7, 2], '+');
    run(&mut world, &mut tick, 1);
    assert!(awake(&world) > 0, "the tiles changed");
    run(&mut world, &mut tick, 10_000);
    assert_eq!(awake(&world), 0, "settled behind its door");
    assert_ne!(world.hash(), settled);
    world.spawn(Walker {
        tile: [7, 2],
        ..Walker::default()
    });
    run(&mut world, &mut tick, 1);
    assert!(awake(&world) > 0, "the door opened");
}

#[test]
fn flow_across_chunk_edges_is_flow_within_one() {
    let side = i64::from(SIDE);
    let rows = ["....#.....", ".....#....", "..........", "...+......"];
    // The same tiles about a chunk's corner, and inside a chunk.
    let corner = [side - 5, side - 2];
    let inside = [5, 5];
    let mut seen = Vec::new();
    for from in [corner, inside] {
        let (mut world, grid) = world_at(&rows, from, TileFields::default(), false);
        let middle = [from[0] + 4, from[1] + 2];
        world.add_tile_field(grid, FieldKind::Temperature, middle, 300.0);
        world.add_tile_field(grid, FieldKind::Gas, middle, 30.0);
        let mut tick = 0;
        run(&mut world, &mut tick, 40);
        let values: Vec<[f64; 2]> = (-4..14)
            .flat_map(|row| (-4..14).map(move |column| [from[0] + column, from[1] + row]))
            .map(|tile| {
                [FieldKind::Temperature, FieldKind::Gas].map(|field| at(&world, grid, field, tile))
            })
            .collect();
        seen.push(values);
    }
    assert_eq!(seen[0], seen[1]);
}

/// A room with a heater that also gives off gas, and a walker standing in its door, stepped
/// `ticks` from 0.
fn heated(ticks: u64) -> (World, Entity, u64) {
    let (mut world, grid) = world_of(&ROOM);
    let heater = world.spawn((
        Transform::from_translation(DVec3::new(2.5, -2.5, 0.0)),
        FieldSource {
            heat: 30.0,
            gas: 2.0,
        },
    ));
    world.set_parent(heater, Some(grid)).expect("alive");
    world.spawn(Walker {
        tile: [7, 2],
        ..Walker::default()
    });
    let mut tick = 0;
    run(&mut world, &mut tick, ticks);
    (world, grid, tick)
}

#[test]
fn copies_restores_and_joiners_step_alike() {
    let (mut world, grid, mut tick) = heated(300);
    assert!(world.get::<TileFields>(grid).expect("fields").cells.awake() > 0);
    let mut copy = world.clone();
    let snapshot = world.clone();
    let mut copied_tick = tick;
    run(&mut world, &mut tick, 300);
    run(&mut copy, &mut copied_tick, 300);
    assert_eq!(copy.hash(), world.hash(), "a copy");
    // Restored to the snapshot, it steps to the same hash again.
    let ahead = world.hash();
    world.clone_from(&snapshot);
    let mut restored_tick = tick - 300;
    run(&mut world, &mut restored_tick, 300);
    assert_eq!(world.hash(), ahead, "restored");
    // A joiner's world comes as bytes: its chunks all awake, it steps as the host's.
    let mut bytes = Vec::new();
    snapshot
        .save_packed(&mut bytes, None, false)
        .expect("saved");
    let mut joiner = World::seeded(1);
    for registered in [
        joiner.register::<Transform>(),
        joiner.register::<TileWorld>(),
        joiner.register::<PathGrid>(),
        joiner.register::<TileFields>(),
        joiner.register::<FieldSource>(),
        joiner.register::<Walker>(),
    ] {
        registered.expect("registered");
    }
    let changes = joiner.load_packed(&bytes, true).expect("loaded");
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(joiner.hash(), snapshot.hash(), "as sent");
    let mut joined_tick = tick - 300;
    run(&mut joiner, &mut joined_tick, 300);
    assert_eq!(joiner.hash(), ahead, "joined");
}

#[test]
fn steady_ticks_allocate_nothing() {
    let (mut world, grid, mut tick) = heated(200);
    assert!(world.get::<TileFields>(grid).expect("fields").cells.awake() > 0);
    let (allocated, ()) = crate::allocations::counted(|| {
        for _ in 0..20 {
            step_fields(&mut world, Tick { number: tick });
            tick += 1;
        }
    });
    assert_eq!(allocated, 0);
}

#[test]
fn a_source_on_a_machine_adds_only_while_it_crafts() {
    let (mut world, grid) = world_at(&SEALED, [0, 0], TileFields::default(), false);
    let machine = Machine {
        done_at: Some(10),
        ..Machine::default()
    };
    let source = world.spawn((
        Transform::from_translation(DVec3::new(2.5, -2.5, 0.0)),
        FieldSource {
            heat: 64.0,
            gas: 0.0,
        },
        machine,
    ));
    world.set_parent(source, Some(grid)).expect("alive");
    let mut tick = 0;
    run(&mut world, &mut tick, 20);
    // 64 degrees a second is 256 a tick, for the ten ticks before its craft is done.
    assert_eq!(total(&world, grid, FieldKind::Temperature), 10 * 256);
}

#[test]
fn values_read_back_from_text_and_bad_runs_are_refused() {
    let (world, grid, _) = heated(120);
    let cells = &world.get::<TileFields>(grid).expect("fields").cells;
    assert!(!cells.is_empty());
    let read = FieldCells::from_value(&cells.to_value()).expect("read");
    assert_eq!(&read, cells);
    assert_eq!(read.awake(), 0, "woken as it next steps");
    let bad = FieldChunk {
        x: 0,
        y: 0,
        temperature: vec![1000, 5],
        gas: Vec::new(),
    };
    let refused = FieldCells::from_value(&vec![bad].to_value()).expect_err("short");
    assert_eq!(refused.code(), crate::codes::TILE_FIELDS_CELLS);
    let set = Value::List(Vec::new());
    assert!(FieldCells::from_value(&set).expect("none").is_empty());
}

#[test]
fn reads_and_writes_by_tile() {
    let matter = TileFields {
        matter: vec![Matter::new("#", 0.05, 0.0, 4.0)],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&SEALED, [0, 0], matter, true);
    assert_eq!(at(&world, grid, FieldKind::Temperature, [3, 3]), 20.0);
    assert!(world.set_tile_field(grid, FieldKind::Temperature, [3, 3], 30.0));
    assert!(
        !world.set_tile_field(grid, FieldKind::Temperature, [3, 3], 30.0),
        "as it was"
    );
    assert_eq!(at(&world, grid, FieldKind::Temperature, [3, 3]), 30.0);
    // A wall holds four times the heat: the same heat warms it a quarter as much.
    world.add_tile_field(grid, FieldKind::Temperature, [0, 0], 8.0);
    assert_eq!(at(&world, grid, FieldKind::Temperature, [0, 0]), 22.0);
    world.set_tile_field(grid, FieldKind::Gas, [3, 3], 2.5);
    world.add_tile_field(grid, FieldKind::Gas, [3, 3], -4.0);
    assert_eq!(
        at(&world, grid, FieldKind::Gas, [3, 3]),
        0.0,
        "no less than none"
    );
    assert_eq!(FieldKind::named("gas"), Some(FieldKind::Gas));
    assert_eq!(FieldKind::named("heat"), None);
}

/// As `--sync-test` checks: a copy taken as each tick starts, its kept matter and rooms empty,
/// steps the tick as the world does, through a wall taken down and a door opened and shut.
#[test]
fn a_copy_taken_each_tick_steps_it_as_the_world_does() {
    let (mut world, grid, mut tick) = heated(60);
    let walker = world
        .query::<(Entity, &Walker)>()
        .next()
        .expect("a walker")
        .0;
    world.despawn(walker).expect("alive");
    for _ in 0..300 {
        match tick {
            100 => {
                let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
                tiles.set(None::<&TileGen>, [0, 3], '.');
            }
            150 => {
                _ = world.spawn(Walker {
                    tile: [7, 2],
                    ..Walker::default()
                })
            }
            _ => {}
        }
        if tick == 250 {
            let walker = world
                .query::<(Entity, &Walker)>()
                .next()
                .expect("a walker")
                .0;
            world.despawn(walker).expect("alive");
        }
        let mut copy = world.clone();
        let mut copied = tick;
        run(&mut copy, &mut copied, 1);
        run(&mut world, &mut tick, 1);
        assert_eq!(copy.hash(), world.hash(), "tick {tick}");
    }
}
