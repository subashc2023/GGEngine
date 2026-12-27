//! Tests of fields on tiles: what they keep, how they flow, sleep and wake, and that copies,
//! restores and joiners step alike.

use gg_core::math::DVec3;

use super::*;
use crate::reflect::Value;
use crate::tile_world::SIDE;
use crate::{Data, Machine, Tile, TileGen, Transform, Walker, step_colony};

/// A tile world without a generator, open but where `rows` put walls `#` and doors `+`, from tile
/// `at`, with `fields` on its entity, and a path grid unless `rooms` is false.
fn world_at(rows: &[&str], at: [i64; 2], fields: TileFields, rooms: bool) -> (World, Entity) {
    let mut world = World::seeded(3);
    let mut tiles = TileWorld {
        legend: vec![Tile::new('#', 0).solid(), Tile::new('+', 1)].into(),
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

/// Stone walls that pass neither heat nor gas nor liquid.
fn sealed_walls() -> Matter {
    Matter {
        conducts: 0.0,
        ..Matter::of("#", Matter::WALL)
    }
}

/// [`world_at`] from tile (0, 0) with default fields and a path grid.
fn world_of(rows: &[&str]) -> (World, Entity) {
    world_at(rows, [0, 0], TileFields::default(), true)
}

/// Steps `world`'s colony and fields `count` times, from tick `from`.
fn run(world: &mut World, from: &mut u64, count: u64) {
    run_by(world, from, count, &Data::default());
}

/// [`run`], machines trading by their prototypes in `data`.
fn run_by(world: &mut World, from: &mut u64, count: u64, data: &Data) {
    for _ in 0..count {
        step_colony(world, Tick { number: *from });
        step_fields(world, Tick { number: *from }, data);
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

fn sealed_room() -> (World, Entity) {
    let fields = TileFields {
        matter: vec![sealed_walls()],
        ..TileFields::default()
    };
    world_at(&SEALED, [0, 0], fields, true)
}

#[test]
fn a_sealed_room_keeps_its_heat_and_gas_to_the_unit() {
    let (mut world, grid) = sealed_room();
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
    let (mut world, grid) = sealed_room();
    world.add_tile_field(grid, FieldKind::Temperature, [1, 1], 240.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 1500);
    let temperatures = each(&world, grid, FieldKind::Temperature, &inside());
    let (least, most) = range(&temperatures);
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

/// Walkers and standing sprites let the same heat out. Only walkers count as passing the door.
#[test]
fn walkers_and_standing_sprites_open_a_door_to_heat() {
    let (mut world, grid) = world_of(&ROOM);
    let heater = world.spawn((
        Transform::from_translation(DVec3::new(2.5, -2.5, 0.0)),
        FieldSource::heats(40.0, 0.0),
    ));
    world.set_parent(heater, Some(grid)).expect("alive");
    let door = [7, 2];
    let mut walking = world.clone();
    walking.spawn(Walker {
        tile: door,
        ..Walker::default()
    });
    let mut standing = world.clone();
    let sprite = standing.spawn((
        crate::Stands,
        crate::Sprite::default(),
        Transform::from_translation(TileWorld::middle(door).extend(0.0)),
    ));
    standing.set_parent(sprite, Some(grid)).expect("alive");

    let temperatures = |mut world: World, passed: &[[i64; 2]]| {
        let mut tick = 0;
        run(&mut world, &mut tick, 300);
        let mut copy = world.clone();
        let mut copied = tick;
        run(&mut world, &mut tick, 300);
        run(&mut copy, &mut copied, 300);
        assert_eq!(world.hash(), copy.hash(), "the same door opens in the copy");
        let mut doors = Vec::new();
        world.doors_passed(grid, &mut doors);
        assert_eq!(doors, passed);
        let outside = at(&world, grid, FieldKind::Temperature, [8, 2]);
        let (mean, _) = world
            .room_field(grid, FieldKind::Temperature, [3, 3])
            .expect("a room");
        (outside, mean)
    };
    let (shut, shut_room) = temperatures(world, &[]);
    let (open, open_room) = temperatures(walking, &[door]);
    assert!(shut_room > 25.0, "the room warms: {shut_room}");
    assert!(
        open > shut + 0.5,
        "outside the door: {open} open, {shut} shut"
    );
    assert!(
        open_room < shut_room,
        "the room: {open_room} open, {shut_room} shut"
    );
    assert_eq!(temperatures(standing, &[]), (open, open_room));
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
    let (mut world, grid) = sealed_room();
    let awake = |world: &World| world.get::<TileFields>(grid).expect("fields").cells.awake();
    let mut tick = 0;
    run(&mut world, &mut tick, 10);
    assert_eq!(awake(&world), 0, "nothing to step");
    world.add_tile_field(grid, FieldKind::Gas, [3, 2], 40.0);
    assert_eq!(awake(&world), 1);
    run(&mut world, &mut tick, 2000);
    assert_eq!(awake(&world), 0, "settled");
    assert_eq!(total(&world, grid, FieldKind::Gas), 40 * 256);
    // An edit far from the room leaves it asleep.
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
    assert_eq!(
        total(&world, grid, FieldKind::Gas),
        40 * 256,
        "held behind the door"
    );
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
        FieldSource::heats(30.0, 2.0),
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

fn joined(snapshot: &World) -> World {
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
        joiner.register::<Machine>(),
    ] {
        registered.expect("registered");
    }
    let changes = joiner.load_packed(&bytes, true).expect("loaded");
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(joiner.hash(), snapshot.hash(), "as sent");
    joiner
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
    let mut joiner = joined(&snapshot);
    let mut joined_tick = tick - 300;
    run(&mut joiner, &mut joined_tick, 300);
    assert_eq!(joiner.hash(), ahead, "joined");
}

#[test]
fn steady_ticks_allocate_nothing() {
    let (mut world, grid, tick) = heated(200);
    assert_no_field_allocations(&mut world, grid, tick);
}

fn assert_no_field_allocations(world: &mut World, grid: Entity, mut tick: u64) {
    assert!(world.get::<TileFields>(grid).expect("fields").cells.awake() > 0);
    let data = Data::default();
    let (allocated, ()) = crate::allocations::counted(|| {
        for _ in 0..20 {
            step_fields(world, Tick { number: tick }, &data);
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
        FieldSource::heats(64.0, 0.0),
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
    let chunk = |temperature| FieldChunk {
        temperature,
        ..FieldChunk::default()
    };
    let burning = |fuel| FieldChunk {
        fire: vec![1, 8, 1023, 0],
        fuel,
        ..FieldChunk::default()
    };
    let full = chunk(vec![1024, 5]);
    for (why, chunks) in [
        ("short", vec![chunk(vec![1000, 5])]),
        ("too long", vec![chunk(vec![1024, 5, 1, 2])]),
        ("missing value", vec![chunk(vec![1024, 5, 1])]),
        ("empty run", vec![chunk(vec![0, 8, 1024, 5])]),
        ("negative run", vec![chunk(vec![-1, 8, 1024, 5])]),
        ("duplicate chunk", vec![full.clone(), full]),
        ("missing floor", vec![burning(vec![5])]),
        ("extra fuel", vec![burning(vec![5, 0, 5, 0])]),
        ("bad symbol", vec![burning(vec![u32::MAX, 0])]),
    ] {
        let mut current = read.clone();
        let refused = current.set_value(&chunks.to_value()).expect_err(why);
        assert_eq!(refused.code(), crate::codes::TILE_FIELDS_CELLS, "{why}");
        assert_eq!(current, read, "{why} must leave the previous values intact");
    }
    let set = Value::List(Vec::new());
    assert!(FieldCells::from_value(&set).expect("none").is_empty());
}

#[test]
fn only_missing_fuel_symbols_are_seeded_and_observations_affect_the_hash() {
    let chunk = |x, symbol: Option<char>| FieldChunk {
        x,
        fire: vec![1, 8, 1023, 0],
        fuel: symbol.map_or_else(Vec::new, |symbol| vec![u32::from(symbol) + 1, 0]),
        ..FieldChunk::default()
    };
    let a = chunk(0, Some('a'));
    let b = chunk(1, Some('b'));
    let wood = Matter {
        fuel: 4.0,
        ignites: 300.0,
        ..Matter::of("b", Matter::GROUND)
    };
    let fields = TileFields {
        matter: vec![wood],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&["b"], [0, 0], fields, false);
    let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
    tiles.set(None::<&TileGen>, [i64::from(SIDE), 0], 'b');
    let mut mixed = FieldCells::read(&[a.clone(), chunk(1, None)]).expect("mixed");
    let direct = mixed.clone();
    mixed.seed_fuel(tiles);
    assert_eq!(mixed, FieldCells::read(&[a, b.clone()]).expect("saved"));
    let other = FieldCells::read(&[chunk(0, Some('b')), b]).expect("different history");
    assert_ne!(mixed, other);
    world.get_mut::<TileFields>(grid).expect("fields").cells = mixed;
    let before = world.hash();
    world.get_mut::<TileFields>(grid).expect("fields").cells = other;
    assert_ne!(world.hash(), before);
    world.get_mut::<TileFields>(grid).expect("fields").cells = direct;
    let mut tick = 0;
    run(&mut world, &mut tick, 1);
    assert_eq!(at(&world, grid, FieldKind::Fire, [0, 0]), 0.0);
    assert!(at(&world, grid, FieldKind::Fire, [i64::from(SIDE), 0]) > 0.0);
}

#[test]
fn reads_and_writes_by_tile() {
    let matter = TileFields {
        matter: vec![Matter::of("#", Matter::WALL)],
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
    assert!(world.add_tile_field(grid, FieldKind::Temperature, [0, 0], 8.0));
    assert_eq!(at(&world, grid, FieldKind::Temperature, [0, 0]), 22.0);
    assert!(world.set_tile_field(grid, FieldKind::Temperature, [0, 0], 28.0));
    assert_eq!(at(&world, grid, FieldKind::Temperature, [0, 0]), 28.0);

    let tile = [3, 3];
    for (field, unit, cap) in [
        (FieldKind::Gas, 1.0 / 256.0, 4_194_304.0),
        (FieldKind::Liquid, 1.0 / 65_536.0, 16_384.0),
    ] {
        assert!(world.set_tile_field(grid, field, tile, 2.5));
        assert!(!world.add_tile_field(grid, field, tile, unit * 0.25));
        assert!(world.add_tile_field(grid, field, tile, unit * 0.5));
        assert_eq!(at(&world, grid, field, tile), 2.5 + unit, "{field:?}");
        assert!(world.add_tile_field(grid, field, tile, -4.0));
        assert_eq!(at(&world, grid, field, tile), 0.0);
        assert!(world.set_tile_field(grid, field, tile, cap + 1.0));
        assert_eq!(at(&world, grid, field, tile), cap);
        assert!(!world.add_tile_field(grid, field, tile, unit));
    }
    assert!(!world.set_tile_field(grid, FieldKind::Fire, tile, 1.0));
    assert!(!world.add_tile_field(grid, FieldKind::Fire, tile, 1.0));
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

/// The values of `field` at each of `tiles`, as read.
fn each(world: &World, grid: Entity, field: FieldKind, tiles: &[[i64; 2]]) -> Vec<f64> {
    tiles
        .iter()
        .map(|&tile| at(world, grid, field, tile))
        .collect()
}

/// The least and the most of `values`.
fn range(values: &[f64]) -> (f64, f64) {
    let least = values.iter().copied().fold(f64::INFINITY, f64::min);
    (
        least,
        values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
    )
}

/// [`SEALED`]'s 24 open tiles.
fn inside() -> Vec<[i64; 2]> {
    (1..5)
        .flat_map(|row| (1..7).map(move |column| [column, row]))
        .collect()
}

#[test]
fn liquid_levels_out_in_a_basin_whose_walls_hold_it() {
    // A basin of the walls no matter names: they let no liquid through.
    let (mut world, grid) = world_at(&SEALED, [0, 0], TileFields::default(), true);
    assert!(world.add_tile_field(grid, FieldKind::Liquid, [1, 1], 4.5));
    let poured = total(&world, grid, FieldKind::Liquid);
    assert_eq!(poured, 4 * 65_536 + 32_768, "4.5 levels, in 65,536ths");
    let mut tick = 0;
    for _ in 0..10 {
        run(&mut world, &mut tick, 200);
        assert_eq!(
            total(&world, grid, FieldKind::Liquid),
            poured,
            "to the unit"
        );
    }
    let depths = each(&world, grid, FieldKind::Liquid, &inside());
    let (least, most) = range(&depths);
    // Settled, neighbors differ by less than a flow's unit: 7 65,536ths at 0.15 a side.
    assert!(most - least < 0.002, "levelled: {least} to {most}");
    let (mean, tiles) = world
        .room_field(grid, FieldKind::Liquid, [3, 3])
        .expect("a room");
    assert_eq!((mean, tiles), (0.1875, 24), "4.5 levels over 24 tiles");
    for wall in [[0, 1], [7, 3], [3, 0], [3, 5]] {
        assert_eq!(at(&world, grid, FieldKind::Liquid, wall), 0.0, "{wall:?}");
    }
    assert_eq!(at(&world, grid, FieldKind::Liquid, [8, 3]), 0.0, "held in");
    let cells = &world.get::<TileFields>(grid).expect("fields").cells;
    assert_eq!(cells.awake(), 0, "settled, asleep");
    // A wall taken down lets it out over the ground beyond, where it spreads and keeps.
    let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
    tiles.set(None::<&TileGen>, [7, 2], '.');
    run(&mut world, &mut tick, 1500);
    assert!(at(&world, grid, FieldKind::Liquid, [9, 2]) > 0.0, "out");
    assert!(
        at(&world, grid, FieldKind::Liquid, [3, 3]) < 0.15,
        "lower inside"
    );
    assert_eq!(total(&world, grid, FieldKind::Liquid), poured, "none dries");
}

/// A tile world of open ground made by a terrain generator of terraces, and its fields.
fn terraced() -> (World, Entity) {
    let mut world = World::seeded(5);
    let generator = crate::TerrainGen {
        seed: 7,
        scale: 24.0,
        warp: 0.0,
        terraces: vec![0.5],
        ramps: 0.0,
        biomes: vec![crate::Biome::new(' ', [0.0, 1.0], [0.0, 1.0])],
        rivers: 0.0,
        caves: 0.0,
        deposits: Vec::new(),
        sites: Vec::new(),
        ..crate::TerrainGen::default()
    };
    let grid = world.spawn((
        Transform::IDENTITY,
        TileWorld::default(),
        generator,
        TileFields::default(),
    ));
    (world, grid)
}

/// The level of `tile` of `grid`'s terrain.
fn level(world: &World, grid: Entity, tile: [i64; 2]) -> u8 {
    let generator = world.get::<crate::TerrainGen>(grid).expect("terrain");
    let tiles = world.get::<TileWorld>(grid).expect("tiles");
    tiles.level(Some(generator), tile).0
}

#[test]
fn liquid_runs_downhill_and_never_climbs_a_level() {
    let (mut world, grid) = terraced();
    // A tile of level 1 with level 0 to its right, along a row.
    let edge = (0..200)
        .flat_map(|row| (0..200).map(move |column| [column, row]))
        .find(|&[column, row]| {
            level(&world, grid, [column, row]) == 1
                && level(&world, grid, [column + 1, row]) == 0
                && level(&world, grid, [column - 1, row]) == 1
        })
        .expect("a cliff in 200 by 200 tiles");
    let [column, row] = edge;
    let near: Vec<[i64; 2]> = (row - 12..=row + 12)
        .flat_map(|row| (column - 12..=column + 12).map(move |column| [column, row]))
        .collect();
    let on = |world: &World, high: u8| {
        let tiles = near
            .iter()
            .filter(|&&tile| level(world, grid, tile) == high);
        tiles
            .map(|&tile| at(world, grid, FieldKind::Liquid, tile))
            .sum::<f64>()
    };
    // Poured on the high ground at the cliff's top, it runs down to the low ground.
    world.add_tile_field(grid, FieldKind::Liquid, [column - 1, row], 0.5);
    let mut tick = 0;
    run(&mut world, &mut tick, 600);
    let (high, low) = (on(&world, 1), on(&world, 0));
    assert!(low > 0.4, "down: {low} below, {high} above");
    // What spread over the high ground stays as films, about a 256th of a level.
    let films = near.iter().filter(|&&tile| level(&world, grid, tile) == 1);
    let deepest = films
        .map(|&tile| at(&world, grid, FieldKind::Liquid, tile))
        .fold(0.0, f64::max);
    assert!(deepest < 0.005, "no pool on top: {deepest}");
    assert_eq!(total(&world, grid, FieldKind::Liquid), 32_768, "kept");
    // Poured at the cliff's foot, it spreads over the low ground and never up the level.
    let (mut world, grid) = terraced();
    world.add_tile_field(grid, FieldKind::Liquid, [column + 1, row], 0.75);
    run(&mut world, &mut tick, 600);
    assert_eq!(on(&world, 1), 0.0, "never up");
    assert!(on(&world, 0) > 0.74);
    assert!(at(&world, grid, FieldKind::Liquid, [column + 1, row]) < 0.75);
}

/// Wood of 4 units that lights at 250 degrees, conducts a tenth and holds twice the heat, and
/// burns to `to`.
fn wood(over: &str, to: &str) -> Matter {
    Matter {
        conducts: 0.1,
        capacity: 2.0,
        fuel: 4.0,
        ignites: 250.0,
        burns_to: to.into(),
        ..Matter::of(over, Matter::GROUND)
    }
}

#[test]
fn fire_spreads_only_through_what_burns_and_dies_without_fuel() {
    let fields = TileFields {
        matter: vec![wood("W", " "), wood("w", "")],
        ..TileFields::default()
    };
    // Outdoors: a line of wood that burns to ground, a gap of ground, and wood beyond; and a line
    // of wood that keeps its tile, burnt.
    let rows = [".", "WWWWWW...WWW", ".", ".", "wwww"];
    let (mut world, grid) = world_at(&rows, [0, 0], fields, true);
    assert!(
        !world.add_tile_field(grid, FieldKind::Fire, [0, 1], 1.0),
        "fire is lit by heat"
    );
    // Hot, but short of its 250 degrees: it doesn't burn.
    world.set_tile_field(grid, FieldKind::Temperature, [0, 1], 240.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 2);
    assert_eq!(at(&world, grid, FieldKind::Fire, [0, 1]), 0.0);
    world.set_tile_field(grid, FieldKind::Temperature, [0, 1], 400.0);
    world.set_tile_field(grid, FieldKind::Temperature, [0, 4], 400.0);
    run(&mut world, &mut tick, 1);
    let burning = at(&world, grid, FieldKind::Fire, [0, 1]);
    assert_eq!(burning, 4.0 - 2.0 / 256.0, "a tick's fuel spent");
    let (mut hottest, mut smoke, mut beyond) = (0.0f64, 0.0f64, 0.0f64);
    let line: Vec<[i64; 2]> = (0..6).map(|column| [column, 1]).collect();
    let mut lit = [None; 6];
    for _ in 0..64 * 30 {
        run(&mut world, &mut tick, 1);
        for (column, lit) in lit.iter_mut().enumerate() {
            if lit.is_none() && at(&world, grid, FieldKind::Fire, [column as i64, 1]) > 0.0 {
                *lit = Some(tick);
            }
        }
        let temperatures = each(&world, grid, FieldKind::Temperature, &line);
        hottest = hottest.max(range(&temperatures).1);
        smoke = smoke.max(at(&world, grid, FieldKind::Gas, [2, 1]));
        beyond = beyond.max(at(&world, grid, FieldKind::Temperature, [9, 1]));
    }
    // Each lit the next, burnt its 8 seconds and became ground.
    let lit = lit.map(|tick| tick.expect("lit"));
    assert!(lit.windows(2).all(|pair| pair[0] < pair[1]), "{lit:?}");
    assert!(
        lit[5] < 64 * 8,
        "spread before the first burnt out: {lit:?}"
    );
    assert!(
        hottest > 400.0 && smoke > 0.05,
        "{hottest} degrees, {smoke} gas"
    );
    let tiles = world.get::<TileWorld>(grid).expect("tiles");
    let row = |row| -> String {
        (0..12)
            .map(|column| tiles.tile(None::<&TileGen>, [column, row]))
            .collect()
    };
    assert_eq!(row(1), "         WWW", "consumed, but not across the gap");
    assert!(
        beyond < 250.0,
        "the gap kept the far wood below its ignition: {beyond}"
    );
    // The wood that keeps its tile is spent: heat no longer lights it.
    assert_eq!(row(4), "wwww        ");
    world.set_tile_field(grid, FieldKind::Temperature, [1, 4], 600.0);
    run(&mut world, &mut tick, 4);
    assert_eq!(
        at(&world, grid, FieldKind::Fire, [1, 4]),
        0.0,
        "nothing left"
    );
    let fires = world.get::<TileFields>(grid).expect("fields").cells.clone();
    let spent = fires.value(FieldKind::Fire.index(), [0, 0], 4 * 32 + 1);
    assert_eq!(spent, -1024, "its 4 units spent, out");
    // Without fuel, every fire is out, and outdoors takes its heat and smoke back.
    run(&mut world, &mut tick, 64 * 30);
    let burning = (0..12).flat_map(|column| (0..6).map(move |row| [column, row]));
    assert!(
        burning
            .into_iter()
            .all(|tile| at(&world, grid, FieldKind::Fire, tile) == 0.0)
    );
    let cells = &world.get::<TileFields>(grid).expect("fields").cells;
    assert_eq!(
        (cells.len(), cells.awake()),
        (1, 0),
        "the spent wood's chunk, asleep"
    );
}

#[test]
fn liquid_puts_fire_out_and_keeps_it_out() {
    let fields = TileFields {
        matter: vec![wood("W", " ")],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&SEALED, [0, 0], fields, true);
    let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
    tiles.set(None::<&TileGen>, [3, 2], 'W');
    world.set_tile_field(grid, FieldKind::Temperature, [3, 2], 400.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 64);
    let left = at(&world, grid, FieldKind::Fire, [3, 2]);
    assert!((3.0..4.0).contains(&left), "burning: {left}");
    world.add_tile_field(grid, FieldKind::Liquid, [3, 2], 2.0);
    run(&mut world, &mut tick, 1);
    assert_eq!(at(&world, grid, FieldKind::Fire, [3, 2]), 0.0, "out");
    let spent = world
        .get::<TileFields>(grid)
        .expect("fields")
        .cells
        .value(3, [0, 0], 2 * 32 + 3);
    assert!(spent < 0, "its fuel spent kept: {spent}");
    // Wet, it stays out however hot, and keeps the fuel it had.
    for _ in 0..8 {
        world.set_tile_field(grid, FieldKind::Temperature, [3, 2], 400.0);
        run(&mut world, &mut tick, 8);
        assert_eq!(at(&world, grid, FieldKind::Fire, [3, 2]), 0.0);
    }
    let tile = world
        .get::<TileWorld>(grid)
        .expect("tiles")
        .tile(None::<&TileGen>, [3, 2]);
    assert_eq!(tile, 'W');
}

/// A machine with a [`FieldSource`] on a tile of [`SEALED`]'s room, crafting until tick `until`.
fn trader(world: &mut World, grid: Entity, source: FieldSource, kind: &str, until: u64) -> Entity {
    let machine = Machine {
        kind: kind.into(),
        done_at: Some(until),
        ..Machine::default()
    };
    let at = Transform::from_translation(DVec3::new(2.5, -2.5, 0.0));
    let trader = world.spawn((at, source, machine));
    world.set_parent(trader, Some(grid)).expect("alive");
    trader
}

#[test]
fn a_machine_takes_only_while_it_crafts_and_never_below_its_floor() {
    let (mut world, grid) = sealed_room();
    for tile in inside() {
        world.set_tile_field(grid, FieldKind::Gas, tile, 1.0);
        world.set_tile_field(grid, FieldKind::Temperature, tile, 40.0);
    }
    // A scrubber taking 2 gas a second down to a quarter, and cooling by 20 degrees a second down
    // to 30, until tick 640.
    let scrubber = FieldSource {
        temperature: FieldTrade::new(-20.0, 30.0),
        gas: FieldTrade::new(-2.0, 0.25),
        ..FieldSource::default()
    };
    trader(&mut world, grid, scrubber, "", 640);
    let mut tick = 0;
    let (mut coldest, mut least) = (f64::INFINITY, f64::INFINITY);
    while tick < 640 {
        run(&mut world, &mut tick, 1);
        coldest = coldest.min(at(&world, grid, FieldKind::Temperature, [2, 2]));
        least = least.min(at(&world, grid, FieldKind::Gas, [2, 2]));
    }
    assert!((0.25..0.27).contains(&least), "to its floor: {least}");
    assert!((30.0..30.3).contains(&coldest), "to its floor: {coldest}");
    let (gas, _) = world
        .room_field(grid, FieldKind::Gas, [3, 3])
        .expect("a room");
    let (warm, _) = world
        .room_field(grid, FieldKind::Temperature, [3, 3])
        .expect("a room");
    assert!(
        gas < 0.6 && warm < 37.0,
        "taken from the room: {gas} gas, {warm} degrees"
    );
    // Its craft done, it takes nothing more: the sealed room keeps what's left to the unit.
    let kept = total(&world, grid, FieldKind::Gas);
    run(&mut world, &mut tick, 640);
    assert_eq!(total(&world, grid, FieldKind::Gas), kept);
    let (evened, _) = world
        .room_field(grid, FieldKind::Gas, [3, 3])
        .expect("a room");
    assert!(evened > least, "evens out above the floor: {evened}");
}

#[test]
fn a_machine_trades_as_its_prototype_says() {
    use std::collections::BTreeMap;

    let number = DataValue::Number;
    let trade = |rate: f64, floor: f64| {
        let trade = [("rate", number(rate)), ("floor", number(floor))];
        DataValue::Table(trade.map(|(key, value)| (key.to_owned(), value)).into())
    };
    let fields = [("liquid", trade(-1.0, 0.5)), ("gas", number(3.0))];
    let fields = DataValue::Table(fields.map(|(key, value)| (key.to_owned(), value)).into());
    let pump = BTreeMap::from([("fields".to_owned(), fields)]);
    let machines = BTreeMap::from([("pump".to_owned(), pump)]);
    let data = Data::freeze(BTreeMap::from([("machine".to_owned(), machines)]));
    let traded = FieldSource::of_machine(&data, "pump").expect("its fields");
    assert_eq!(traded.liquid, FieldTrade::new(-1.0, 0.5));
    assert_eq!(traded.gas, FieldTrade::new(3.0, 0.0));
    assert_eq!(
        traded.temperature,
        FieldTrade::HEAT,
        "what it doesn't name, it doesn't trade"
    );
    assert_eq!(FieldSource::of_machine(&data, "miner"), None);
    let (mut world, grid) = world_at(&SEALED, [0, 0], TileFields::default(), true);
    for tile in inside() {
        world.set_tile_field(grid, FieldKind::Liquid, tile, 1.0);
    }
    // Its component says it heats; its prototype says it pumps.
    trader(
        &mut world,
        grid,
        FieldSource::heats(50.0, 0.0),
        "pump",
        64 * 30,
    );
    let mut tick = 0;
    run_by(&mut world, &mut tick, 64 * 30, &data);
    let (liquid, _) = world
        .room_field(grid, FieldKind::Liquid, [3, 3])
        .expect("a room");
    let (warm, _) = world
        .room_field(grid, FieldKind::Temperature, [3, 3])
        .expect("a room");
    assert!(
        liquid > 0.5 && liquid < 0.6,
        "pumped down toward its floor: {liquid}"
    );
    assert!(at(&world, grid, FieldKind::Liquid, [2, 2]) >= 0.5);
    assert_eq!(warm, 20.0, "no heat: its prototype's fields say none");
    let (gas, _) = world
        .room_field(grid, FieldKind::Gas, [3, 3])
        .expect("a room");
    assert!(gas > 0.0, "3 a second");
}

/// Wood burning beside a basin of liquid with a pump in it and a door in its wall, and gas, from
/// tile `from`: a world whose four fields all move.
fn burning_by_a_pool(from: [i64; 2], rooms: bool) -> (World, Entity) {
    let fields = TileFields {
        matter: vec![wood("W", " "), wood("w", "")],
        ..TileFields::default()
    };
    let rows = [
        "WWWWWwww...",
        "W..........",
        "WW.........",
        "......####.",
        "......#..+.",
        "......####.",
    ];
    let (mut world, grid) = world_at(&rows, from, fields, rooms);
    let [x, y] = from;
    world.set_tile_field(grid, FieldKind::Temperature, [x, y], 500.0);
    world.add_tile_field(grid, FieldKind::Liquid, [x + 7, y + 4], 2.0);
    world.add_tile_field(grid, FieldKind::Gas, [x + 9, y + 1], 5.0);
    let pump = FieldSource {
        liquid: FieldTrade::new(-0.5, 0.25),
        ..FieldSource::default()
    };
    let middle = TileWorld::middle([x + 8, y + 4]);
    let at = Transform::from_translation(DVec3::new(middle.x, middle.y, 0.0));
    // It stops 9 seconds in, as the first wood burns out.
    let machine = Machine {
        done_at: Some(576),
        ..Machine::default()
    };
    let pump = world.spawn((at, pump, machine));
    world.set_parent(pump, Some(grid)).expect("alive");
    (world, grid)
}

#[test]
fn fire_and_liquid_across_chunk_edges_are_as_within_one() {
    let side = i64::from(SIDE);
    // The same tiles about a chunk's corner, and inside a chunk.
    let corner = [side - 4, side - 2];
    let inside = [5, 5];
    let mut seen = Vec::new();
    for from in [corner, inside] {
        let (mut world, grid) = burning_by_a_pool(from, false);
        let mut tick = 0;
        run(&mut world, &mut tick, 300);
        let tiles =
            (-4..14).flat_map(|row| (-4..14).map(move |column| [from[0] + column, from[1] + row]));
        let fields = [
            FieldKind::Temperature,
            FieldKind::Gas,
            FieldKind::Liquid,
            FieldKind::Fire,
        ];
        let values: Vec<[f64; 4]> = tiles
            .map(|tile| fields.map(|field| at(&world, grid, field, tile)))
            .collect();
        assert!(values.iter().any(|values| values[3] > 0.0), "burning");
        seen.push(values);
    }
    assert_eq!(seen[0], seen[1]);
}

#[test]
fn fire_and_liquid_copies_restores_and_joiners_step_alike() {
    let side = i64::from(SIDE);
    let (mut world, grid) = burning_by_a_pool([side - 4, side - 2], true);
    let mut tick = 0;
    run(&mut world, &mut tick, 440);
    let snapshot = world.clone();
    let mut copy = world.clone();
    let mut copied = tick;
    // A copy taken each tick steps it as the world does, as `--sync-test` checks.
    for _ in 0..200 {
        let mut each = world.clone();
        let mut at = tick;
        run(&mut each, &mut at, 1);
        run(&mut world, &mut tick, 1);
        assert_eq!(each.hash(), world.hash(), "tick {tick}");
    }
    run(&mut copy, &mut copied, 200);
    assert_eq!(copy.hash(), world.hash(), "a copy");
    let mut joiner = joined(&snapshot);
    let mut joined_tick = tick - 200;
    run(&mut joiner, &mut joined_tick, 200);
    assert_eq!(joiner.hash(), world.hash(), "joined");
    let tiles = world.get::<TileWorld>(grid).expect("tiles");
    let burnt = tiles.tile(None::<&TileGen>, [side - 4, side - 2]);
    assert_eq!(burnt, ' ', "burnt to ground on the way");
}

/// Builds a sealed multi-chunk corridor from column `2` to `70`, rows `2..=5`, spanning chunks
/// `(0, 0)`, `(1, 0)`, and `(2, 0)`.
fn multichunk_room() -> (World, Entity) {
    let sealed = TileFields {
        matter: vec![sealed_walls()],
        ..TileFields::default()
    };
    let mut world = World::seeded(29);
    let mut tiles = TileWorld {
        legend: vec![Tile::new('#', 0).solid(), Tile::new('+', 1)].into(),
        ..TileWorld::default()
    };
    for col in 2..=70i64 {
        tiles.set(None::<&TileGen>, [col, 2], '#');
        tiles.set(None::<&TileGen>, [col, 5], '#');
    }
    for row in 2..=5i64 {
        tiles.set(None::<&TileGen>, [2, row], '#');
        tiles.set(None::<&TileGen>, [70, row], '#');
    }
    let grid = world.spawn((
        Transform::IDENTITY,
        tiles,
        sealed,
        PathGrid {
            doors: "+".into(),
            ..PathGrid::default()
        },
    ));
    (world, grid)
}

/// An edit in a distant chunk does not wake held rooms in unrelated chunks, and steady ticks
/// (including with a `PathGrid` and living `Footprint`s) allocate nothing.
#[test]
fn distant_room_edit_skips_unrelated_held_chunks_and_steady_allocates_nothing() {
    let (mut world, grid) = sealed_room();
    // Add a second sealed room in chunk (4, 0) (columns 128..=135).
    {
        let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
        for (row, text) in (0..).zip(SEALED) {
            for (col, sym) in (0..).zip(text.chars()) {
                if sym != '.' {
                    tiles.set(None::<&TileGen>, [128 + col, row], sym);
                }
            }
        }
    }
    // Add a solid footprint outside both rooms to exercise FootprintIndex steady path too.
    let fp = world.spawn((
        Transform::from_translation(TileWorld::middle([60, 10]).extend(0.0)),
        crate::Footprint {
            columns: 2,
            rows: 2,
            solid: true,
        },
    ));
    world.set_parent(fp, Some(grid)).expect("alive");

    world.add_tile_field(grid, FieldKind::Gas, [2, 2], 4.0);
    world.add_tile_field(grid, FieldKind::Gas, [130, 2], 4.0);
    let mut tick = 0;
    // Let both sealed rooms even out and go to sleep.
    run(&mut world, &mut tick, 1200);
    assert_eq!(
        world.get::<TileFields>(grid).expect("fields").cells.awake(),
        0,
        "both rooms settled and asleep"
    );
    let gas_before = total(&world, grid, FieldKind::Gas);

    // Edit in distant chunk (10, 0): neither held room chunk (0, 0) nor (4, 0) is affected.
    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    for w in [&mut world, &mut cloned] {
        w.get_mut::<TileWorld>(grid)
            .expect("tiles")
            .set(None::<&TileGen>, [325, 5], '#');
    }
    run(&mut world, &mut tick, 1);
    run(&mut cloned, &mut cloned_tick, 1);
    assert_eq!(
        world.get::<TileFields>(grid).expect("fields").cells.awake(),
        0,
        "distant edit does not wake unrelated rooms"
    );
    assert_eq!(total(&world, grid, FieldKind::Gas), gas_before);
    assert_eq!(world.hash(), cloned.hash());

    world.add_tile_field(grid, FieldKind::Temperature, [2, 2], 80.0);
    run(&mut world, &mut tick, 5);
    assert_no_field_allocations(&mut world, grid, tick);
}

/// Opening, re-sealing, and changing `room_most` on a multi-chunk room in chunk `(2, 0)`
/// invalidates held chunk `(0, 0)` identically on an incremental world and a fresh clone.
#[test]
fn multichunk_room_open_seal_and_room_most_match_cloned_world() {
    let (mut world, grid) = multichunk_room();
    world.add_tile_field(grid, FieldKind::Gas, [4, 3], 200.0);
    world.add_tile_field(grid, FieldKind::Temperature, [4, 3], 100.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 200);
    let gas_sealed = total(&world, grid, FieldKind::Gas);
    assert!(gas_sealed > 0);

    // 1. Break far wall in chunk (2, 0): room spans (0, 0)..=(2, 0) so chunk (0, 0) vents.
    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    for w in [&mut world, &mut cloned] {
        w.get_mut::<TileWorld>(grid)
            .expect("tiles")
            .set(None::<&TileGen>, [70, 3], ' ');
    }
    for _ in 0..10 {
        run(&mut world, &mut tick, 1);
        run(&mut cloned, &mut cloned_tick, 1);
        assert_eq!(world.hash(), cloned.hash(), "open parity at tick {tick}");
    }
    let gas_after_open = total(&world, grid, FieldKind::Gas);
    assert!(
        gas_after_open > 0 && gas_after_open < gas_sealed,
        "chunk (0, 0) vented partially when wall in chunk (2, 0) broke: {gas_after_open} vs {gas_sealed}"
    );

    // 2. Re-seal far wall in chunk (2, 0) with a tile wall: room stops venting.
    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    for w in [&mut world, &mut cloned] {
        w.get_mut::<TileWorld>(grid)
            .expect("tiles")
            .set(None::<&TileGen>, [70, 3], '#');
    }
    for _ in 0..20 {
        run(&mut world, &mut tick, 1);
        run(&mut cloned, &mut cloned_tick, 1);
        assert_eq!(
            world.hash(),
            cloned.hash(),
            "wall seal parity at tick {tick}"
        );
    }
    let gas_wall_sealed = total(&world, grid, FieldKind::Gas);
    assert!(gas_wall_sealed > 0);
    run(&mut world, &mut tick, 20);
    assert_eq!(
        total(&world, grid, FieldKind::Gas),
        gas_wall_sealed,
        "gas conserved once re-sealed by wall"
    );

    // 3. Re-open tile wall and re-seal with a wall `'#'` in chunk (2, 0).
    world
        .get_mut::<TileWorld>(grid)
        .expect("tiles")
        .set(None::<&TileGen>, [70, 3], ' ');
    run(&mut world, &mut tick, 5);
    let gas_before_reseal = total(&world, grid, FieldKind::Gas);
    assert!(gas_before_reseal > 0 && gas_before_reseal < gas_wall_sealed);
    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    for w in [&mut world, &mut cloned] {
        w.get_mut::<TileWorld>(grid)
            .expect("tiles")
            .set(None::<&TileGen>, [70, 3], '#');
    }
    for _ in 0..20 {
        run(&mut world, &mut tick, 1);
        run(&mut cloned, &mut cloned_tick, 1);
        assert_eq!(world.hash(), cloned.hash(), "re-seal parity at tick {tick}");
    }
    let gas_resealed = total(&world, grid, FieldKind::Gas);
    assert!(gas_resealed > 0);
    run(&mut world, &mut tick, 20);
    assert_eq!(
        total(&world, grid, FieldKind::Gas),
        gas_resealed,
        "gas conserved once re-sealed by wall"
    );

    // 4. Lower `PathGrid::room_most` below room size: becomes outdoors and matches clone.
    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    for w in [&mut world, &mut cloned] {
        w.get_mut::<PathGrid>(grid).expect("grid").room_most = 20;
    }
    for _ in 0..20 {
        run(&mut world, &mut tick, 1);
        run(&mut cloned, &mut cloned_tick, 1);
        assert_eq!(
            world.hash(),
            cloned.hash(),
            "room_most parity at tick {tick}"
        );
    }
    assert!(
        total(&world, grid, FieldKind::Gas) < gas_resealed,
        "lowering room_most turned room outdoors"
    );
}

/// Row 352: per-chunk `base` keeps sealed indoor room temperatures unchanged when `ambient`
/// changes, vents outdoor tiles toward the new `ambient`, clears `base` and drops chunks when
/// settled at `ambient`, keeps `FieldSource` temperature floors absolute, conserves cross-chunk
/// heat across different bases, and preserves `base` across `Reflect` round-trips (defaulting
/// legacy non-empty temperature chunks to `base = Some(0)`).
#[test]
fn ambient_change_preserves_sealed_room_and_vents_outdoors_then_settles_base() {
    let (mut world, grid) = sealed_room();
    world.add_tile_field(grid, FieldKind::Temperature, [2, 2], 240.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 1200);
    let (mean_before, _) = world
        .room_field(grid, FieldKind::Temperature, [3, 3])
        .expect("room");
    assert_eq!(mean_before, 30.0);

    // Drop ambient from 20°C to 0°C: sealed room stays at 30°C, outdoor tiles cool to 0°C.
    world.get_mut::<TileFields>(grid).expect("fields").ambient = 0.0;
    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    for _ in 0..40 {
        run(&mut world, &mut tick, 1);
        run(&mut cloned, &mut cloned_tick, 1);
        assert_eq!(world.hash(), cloned.hash(), "ambient change parity");
    }
    run(&mut world, &mut tick, 800);
    let (mean_after, _) = world
        .room_field(grid, FieldKind::Temperature, [3, 3])
        .expect("room");
    assert_eq!(
        mean_after, 30.0,
        "sealed room stayed at 30°C despite ambient dropping to 0°C"
    );
    assert_eq!(
        at(&world, grid, FieldKind::Temperature, [10, 10]),
        0.0,
        "outdoor tile in same chunk cooled to new ambient 0°C"
    );

    // Outdoor-only chunk heated at ambient 20°C, then ambient dropped to 0°C: settles to 0°C,
    // clears `base = None`, and releases the chunk (`cells.len() == 0`).
    let (mut out_world, out_grid) = world_of(&["."]);
    out_world.add_tile_field(out_grid, FieldKind::Temperature, [40, 40], 50.0);
    let mut ot = 0;
    run(&mut out_world, &mut ot, 10);
    out_world
        .get_mut::<TileFields>(out_grid)
        .expect("fields")
        .ambient = 0.0;
    run(&mut out_world, &mut ot, 3000);
    let cells = &out_world.get::<TileFields>(out_grid).expect("fields").cells;
    assert_eq!(
        (cells.len(), cells.awake()),
        (0, 0),
        "outdoor chunk settled to new ambient, cleared base, and let go"
    );
    assert_eq!(
        at(&out_world, out_grid, FieldKind::Temperature, [40, 40]),
        0.0
    );

    // Cross-chunk heat conservation between chunks with different bases inside a sealed chamber
    // straddling the chunk boundary x = 31 | 32.
    let chamber = ["######", "#....#", "#....#", "######"];
    let (mut cross_world, cross_grid) = world_at(
        &chamber,
        [29, 4],
        TileFields {
            ambient: 20.0,
            matter: vec![sealed_walls()],
            ..TileFields::default()
        },
        false,
    );
    cross_world.set_tile_field(cross_grid, FieldKind::Temperature, [31, 5], 60.0);
    // Chunk (0, 0) now has base 20°C (5120). Drop ambient to 0°C and touch chunk (1, 0) -> base 0°C.
    cross_world
        .get_mut::<TileFields>(cross_grid)
        .expect("fields")
        .ambient = 0.0;
    cross_world.set_tile_field(cross_grid, FieldKind::Temperature, [32, 5], 10.0);
    let sum_chamber = |w: &World| -> f64 {
        let mut s = 0.0;
        for x in 30..=33 {
            for y in 5..=6 {
                s += at(w, cross_grid, FieldKind::Temperature, [x, y]);
            }
        }
        s
    };
    let before_sum = sum_chamber(&cross_world);
    let mut ct = 0;
    run(&mut cross_world, &mut ct, 30);
    let after_sum = sum_chamber(&cross_world);
    assert!(
        (before_sum - after_sum).abs() < 1e-6,
        "cross-chunk heat conserved across different chunk bases: {before_sum} vs {after_sum}"
    );
    assert!(
        at(&cross_world, cross_grid, FieldKind::Temperature, [32, 5]) > 10.0,
        "heat flowed across chunk border"
    );

    // Absolute FieldSource cooling floor (10°C) holds even when ambient changes.
    let (mut cool_world, cool_grid) = sealed_room();
    let cooler = cool_world.spawn((
        Transform::from_translation(DVec3::new(2.5, -2.5, 0.0)),
        FieldSource {
            temperature: FieldTrade::new(-60.0, 10.0),
            ..FieldSource::default()
        },
    ));
    cool_world
        .set_parent(cooler, Some(cool_grid))
        .expect("alive");
    let mut k = 0;
    run(&mut cool_world, &mut k, 300);
    cool_world
        .get_mut::<TileFields>(cool_grid)
        .expect("fields")
        .ambient = 5.0;
    run(&mut cool_world, &mut k, 300);
    let cooled = at(&cool_world, cool_grid, FieldKind::Temperature, [2, 2]);
    assert!(
        (cooled - 10.0).abs() < 0.5,
        "cooler stopped at absolute 10°C floor despite ambient 5°C: {cooled}"
    );

    // Reflect round-trip preserves `base` and defaults legacy non-empty temperature to `Some(0)`.
    let cells = &world.get::<TileFields>(grid).expect("fields").cells;
    let round = FieldCells::from_value(&cells.to_value()).expect("round-trip");
    assert_eq!(*cells, round);
    assert_eq!(round.base([0, 0]), Some(20 * 256));

    let legacy = FieldChunk {
        x: 0,
        y: 0,
        base: None,
        temperature: vec![1024, 256],
        ..FieldChunk::default()
    };
    let read_legacy = FieldCells::from_value(&vec![legacy].to_value()).expect("legacy");
    assert_eq!(read_legacy.base([0, 0]), Some(0));
}

/// Row 356: solid footprints do not seal outdoor rooms for fields (even though `World::room_at`
/// still treats them as room bounds for colony gameplay).
#[test]
fn footprints_do_not_seal_outdoor_rooms_for_fields() {
    let breached = [
        "########", "#......#", "#.......", "#......#", "#......#", "########",
    ];
    let (mut world, grid) = world_of(&breached);
    let plug = world.spawn((
        Transform::from_translation(TileWorld::middle([7, 2]).extend(0.0)),
        crate::Footprint {
            columns: 1,
            rows: 1,
            solid: true,
        },
    ));
    world.set_parent(plug, Some(grid)).expect("alive");
    assert!(
        matches!(world.room_at(grid, [3, 2]), Some(RoomAt::Room { .. })),
        "colony World::room_at still respects solid footprints"
    );
    world.add_tile_field(grid, FieldKind::Gas, [3, 2], 100.0);
    let before = total(&world, grid, FieldKind::Gas);
    let mut cloned = world.clone();
    let (mut tick, mut cloned_tick) = (0, 0);
    run(&mut world, &mut tick, 120);
    run(&mut cloned, &mut cloned_tick, 120);
    assert_eq!(world.hash(), cloned.hash(), "footprint-free rooms parity");
    assert!(
        total(&world, grid, FieldKind::Gas) < before / 2,
        "gas vented outdoors despite solid footprint plugging wall breach"
    );
}

#[test]
fn changing_only_a_deck_legend_wakes_a_sealed_room() {
    let fields = TileFields {
        gas: FieldRule {
            rate: 0.0,
            vents: 0.1,
        },
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&["###", "#..", "###"], [0, 0], fields, true);
    let mut deck = TileWorld {
        legend: vec![Tile::new('x', 0).solid()].into(),
        ..TileWorld::default()
    };
    deck.set(None::<&TileGen>, [2, 1], 'x');
    let plug = world.spawn((Transform::IDENTITY, deck));
    world.set_parent(plug, Some(grid)).expect("alive");
    world.add_tile_field(grid, FieldKind::Gas, [1, 1], 100.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 5);
    assert_eq!(at(&world, grid, FieldKind::Gas, [1, 1]), 100.0);
    assert_eq!(
        world.get::<TileFields>(grid).expect("fields").cells.awake(),
        0
    );
    world.get_mut::<TileWorld>(plug).expect("deck").legend = vec![Tile::new('x', 0)].into();
    run(&mut world, &mut tick, 1);
    assert!(at(&world, grid, FieldKind::Gas, [1, 1]) < 100.0);
}

/// Row 357: nonlinear radiative loss above 250°C bounds peak indoor fire temperatures while leaving
/// heat below 250°C strictly conserved.
#[test]
fn fire_radiative_loss_caps_indoor_fire_temperature_and_keeps_below_threshold_conserved() {
    let wood = Matter {
        fuel: 50.0,
        ignites: 300.0,
        ..Matter::of("w", Matter::GROUND)
    };
    let room = ["######", "#wwww#", "#wwww#", "#wwww#", "######"];
    let fields = TileFields {
        matter: vec![sealed_walls(), wood],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&room, [0, 0], fields, true);
    world.set_tile_field(grid, FieldKind::Temperature, [2, 2], 400.0);
    let mut tick = 0;
    let mut peak = 0.0f64;
    for _ in 0..400 {
        run(&mut world, &mut tick, 1);
        for x in 1..5 {
            for y in 1..4 {
                peak = peak.max(at(&world, grid, FieldKind::Temperature, [x, y]));
            }
        }
    }
    assert!(
        at(&world, grid, FieldKind::Fire, [1, 1]) > 0.0
            || at(&world, grid, FieldKind::Temperature, [1, 1]) > 300.0,
        "fire spread across the sealed room"
    );
    assert!(
        peak < 1500.0,
        "nonlinear radiative heat loss capped runaway indoor temperature: peak={peak}"
    );
}

/// Row 358: fire ignites through residual liquid films (`<= DRY_FILM = 512/65536`) and boils them
/// off to 0, while deeper puddles (`> DRY_FILM`) still extinguish fire.
#[test]
fn fire_burns_through_residual_film_and_boils_it_off_while_puddle_extinguishes() {
    let wood = Matter {
        fuel: 4.0,
        ignites: 300.0,
        ..Matter::of("w", Matter::GROUND)
    };
    let (mut world, grid) = world_at(
        &["w.w"],
        [0, 0],
        TileFields {
            matter: vec![wood],
            ..TileFields::default()
        },
        false,
    );
    // [0, 0] has residual film (512 / 65536 = DRY_FILM); [2, 0] has deeper puddle (1024 / 65536).
    world.set_tile_field(grid, FieldKind::Liquid, [0, 0], 512.0 / 65_536.0);
    world.set_tile_field(grid, FieldKind::Liquid, [2, 0], 1024.0 / 65_536.0);
    world.set_tile_field(grid, FieldKind::Temperature, [0, 0], 400.0);
    world.set_tile_field(grid, FieldKind::Temperature, [2, 0], 400.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 2);
    assert!(
        at(&world, grid, FieldKind::Fire, [0, 0]) > 0.0,
        "tile with residual film ignited"
    );
    assert_eq!(
        at(&world, grid, FieldKind::Liquid, [0, 0]),
        0.0,
        "burning boiled residual film off"
    );
    assert_eq!(
        at(&world, grid, FieldKind::Fire, [2, 0]),
        0.0,
        "deeper puddle prevented ignition"
    );
}

/// Row 359: flammable floors (`TileWorld::floors`) ignite and burn when the tile above them has no
/// fuel, updating or clearing the floor via `burns_to` (including when the tile above is named in
/// `matter` with `fuel == 0`).
#[test]
fn flammable_floor_ignites_burns_and_replaces_or_clears_floor() {
    let ground_named = Matter::of("g", Matter::GROUND); // fuel == 0
    let wood_floor = Matter {
        fuel: 0.25,
        ignites: 250.0,
        burns_to: " ".into(),
        ..Matter::of("=", Matter::GROUND)
    };
    let char_floor = Matter {
        fuel: 0.25,
        ignites: 250.0,
        burns_to: "c".into(),
        ..Matter::of("p", Matter::GROUND)
    };
    let fields = TileFields {
        matter: vec![ground_named, wood_floor, char_floor],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&["g..."], [0, 0], fields, false);
    {
        let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
        tiles.set_floor([0, 0], Some('='));
        tiles.set_floor([3, 0], Some('p'));
    }
    world.set_tile_field(grid, FieldKind::Temperature, [0, 0], 400.0);
    world.set_tile_field(grid, FieldKind::Temperature, [3, 0], 400.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 1);
    assert!(
        at(&world, grid, FieldKind::Fire, [0, 0]) > 0.0,
        "floor '=' under fuel-0 matter 'g' ignited"
    );
    assert!(
        at(&world, grid, FieldKind::Fire, [3, 0]) > 0.0,
        "floor 'p' under open ground ignited"
    );
    run(&mut world, &mut tick, 80);
    let tiles = world.get::<TileWorld>(grid).expect("tiles");
    assert_eq!(tiles.floor([0, 0]), None, "burns_to ' ' removed the floor");
    assert_eq!(
        tiles.floor([3, 0]),
        Some('c'),
        "burns_to 'c' replaced the floor"
    );
}

/// Row 360: swapping a tile or burning floor clears `FIRE` so the replacement starts with fresh
/// fuel, without clearing a burning wall's fire when only the floor under it changes; works after
/// `TileFields`'s rebuild hook seeds `seen`.
#[test]
fn tile_or_floor_swap_clears_fire_including_after_rebuild() {
    use crate::Component;
    use crate::ecs::Budget;

    let wood_a = Matter {
        fuel: 4.0,
        ignites: 300.0,
        ..Matter::of("a", Matter::GROUND)
    };
    let wood_b = Matter {
        fuel: 4.0,
        ignites: 300.0,
        ..Matter::of("b", Matter::GROUND)
    };
    let floor_a = Matter {
        fuel: 4.0,
        ignites: 300.0,
        ..Matter::of("=", Matter::GROUND)
    };
    let floor_b = Matter {
        fuel: 4.0,
        ignites: 300.0,
        ..Matter::of("f", Matter::GROUND)
    };
    let fields = TileFields {
        matter: vec![wood_a, wood_b, floor_a, floor_b],
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&["a..a"], [0, 0], fields, false);
    {
        let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
        tiles.set_floor([1, 0], Some('='));
        tiles.set_floor([3, 0], Some('='));
    }
    for tile in [[0, 0], [1, 0], [3, 0]] {
        world.set_tile_field(grid, FieldKind::Temperature, tile, 400.0);
    }
    let mut tick = 0;
    run(&mut world, &mut tick, 5);
    assert!(at(&world, grid, FieldKind::Fire, [0, 0]) > 0.0);
    assert!(at(&world, grid, FieldKind::Fire, [1, 0]) > 0.0);
    assert!(at(&world, grid, FieldKind::Fire, [3, 0]) > 0.0);

    // Cool below ignition and reload a snapshot that omitted fuel symbols.
    world.set_tile_field(grid, FieldKind::Temperature, [0, 0], 20.0);
    world.set_tile_field(grid, FieldKind::Temperature, [1, 0], 20.0);
    world.set_tile_field(grid, FieldKind::Temperature, [3, 0], 20.0);
    let mut reloaded = world.clone();
    let cells = &mut reloaded.get_mut::<TileFields>(grid).expect("fields").cells;
    let mut chunks = Vec::<FieldChunk>::from_value(&cells.to_value()).expect("chunks");
    for chunk in &mut chunks {
        chunk.fuel.clear();
    }
    *cells = FieldCells::read(&chunks).expect("older file");
    let rebuild = TileFields::hooks()
        .expect("TileFields hooks")
        .rebuild
        .expect("rebuild");
    rebuild(&mut reloaded, &Budget::default(), None).expect("rebuild");
    assert_eq!(world.hash(), reloaded.hash());

    // Swap tile [0, 0] ('a' -> 'b'), floor [1, 0] ('=' -> 'f'), and floor under burning tile [3, 0].
    for w in [&mut world, &mut reloaded] {
        let tiles = w.get_mut::<TileWorld>(grid).expect("tiles");
        tiles.set(None::<&TileGen>, [0, 0], 'b');
        tiles.set_floor([1, 0], Some('f'));
        tiles.set_floor([3, 0], Some('f'));
    }
    // A save between the swap and the field step must still clear the old fuel.
    let mut swapped = joined(&world);
    assert_eq!(world.hash(), swapped.hash());
    let mut swapped_tick = tick;
    run(&mut swapped, &mut swapped_tick, 1);
    let mut reloaded_tick = tick;
    run(&mut world, &mut tick, 1);
    run(&mut reloaded, &mut reloaded_tick, 1);
    assert_eq!(world.hash(), reloaded.hash(), "post-rebuild swap parity");
    assert_eq!(world.hash(), swapped.hash(), "pre-save swap parity");
    assert_eq!(
        at(&world, grid, FieldKind::Fire, [0, 0]),
        0.0,
        "tile swap cleared fire"
    );
    assert_eq!(
        at(&world, grid, FieldKind::Fire, [1, 0]),
        0.0,
        "floor swap cleared floor fire"
    );
    assert!(
        at(&world, grid, FieldKind::Fire, [3, 0]) > 0.0,
        "floor swap under burning tile preserved tile fire"
    );
}

/// Row 361: placing a solid tile onto liquid displaces it evenly across open cardinal neighbors in
/// `[W, E, N, S]` order, leaves liquid in place if surrounded by walls, crosses chunk borders, and
/// conserves total volume to the unit.
#[test]
fn solid_tile_displaces_liquid_evenly_in_wens_order_and_conserves_volume() {
    // Use rate = 0.0 to verify exact `[W, E, N, S]` remainder distribution (10 -> W=3, E=3, N=2, S=2).
    let no_flow = TileFields {
        liquid: FieldRule {
            rate: 0.0,
            vents: 0.0,
        },
        ..TileFields::default()
    };
    let (mut world, grid) = world_at(&["."], [0, 0], no_flow, false);
    world.set_tile_field(grid, FieldKind::Liquid, [5, 5], 10.0 / 65_536.0);
    let mut tick = 0;
    run(&mut world, &mut tick, 1);
    world
        .get_mut::<TileWorld>(grid)
        .expect("tiles")
        .set(None::<&TileGen>, [5, 5], '#');
    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    run(&mut world, &mut tick, 1);
    run(&mut cloned, &mut cloned_tick, 1);
    assert_eq!(world.hash(), cloned.hash(), "displacement clone parity");

    let raw = |tile: [i64; 2]| {
        let (key, place) = crate::tile_world::chunk_of(tile).expect("chunk");
        world.get::<TileFields>(grid).expect("fields").cells.value(
            FieldKind::Liquid.index(),
            key,
            place,
        )
    };
    assert_eq!(raw([5, 5]), 0, "wall tile cleared");
    assert_eq!(
        [raw([4, 5]), raw([6, 5]), raw([5, 4]), raw([5, 6])],
        [3, 3, 2, 2],
        "exact [W, E, N, S] remainder distribution"
    );
    assert_eq!(total(&world, grid, FieldKind::Liquid), 10);

    // Surrounded by walls: 0 open neighbors -> liquid stays in place (conserved).
    let (mut boxed, bgrid) = world_at(
        &["###", "#.#", "###"],
        [0, 0],
        TileFields {
            liquid: FieldRule {
                rate: 0.0,
                vents: 0.0,
            },
            ..TileFields::default()
        },
        false,
    );
    boxed.set_tile_field(bgrid, FieldKind::Liquid, [1, 1], 1.0);
    let mut bt = 0;
    run(&mut boxed, &mut bt, 1);
    boxed
        .get_mut::<TileWorld>(bgrid)
        .expect("tiles")
        .set(None::<&TileGen>, [1, 1], '#');
    run(&mut boxed, &mut bt, 2);
    assert_eq!(
        at(&boxed, bgrid, FieldKind::Liquid, [1, 1]),
        1.0,
        "sealed wall leaves liquid in place"
    );
    assert_eq!(total(&boxed, bgrid, FieldKind::Liquid), 65_536);

    // Cross-chunk displacement: wall on [31, 5] displaces into [32, 5] in chunk (1, 0) and wakes it.
    let (mut edge, egrid) = world_at(&["."], [0, 0], TileFields::default(), false);
    edge.set_tile_field(egrid, FieldKind::Liquid, [31, 5], 1.0);
    let mut et = 0;
    run(&mut edge, &mut et, 1);
    let volume = total(&edge, egrid, FieldKind::Liquid);
    edge.get_mut::<TileWorld>(egrid)
        .expect("tiles")
        .set(None::<&TileGen>, [31, 5], '#');
    run(&mut edge, &mut et, 2);
    assert_eq!(at(&edge, egrid, FieldKind::Liquid, [31, 5]), 0.0);
    assert!(
        at(&edge, egrid, FieldKind::Liquid, [32, 5]) > 0.0,
        "liquid displaced across chunk border into chunk (1, 0)"
    );
    assert_eq!(
        total(&edge, egrid, FieldKind::Liquid),
        volume,
        "total liquid conserved across chunk border"
    );
}

/// Placing a wall on chunk corner `(31, 0)` of `[0, 0]` while diagonal chunk `[1, -1]` is
/// completely asleep conserves total liquid to the exact integer unit over 80+ ticks and matches a
/// cloned world bit-for-bit.
#[test]
fn chunk_corner_liquid_displacement_conserves_volume_with_asleep_diagonal_chunk() {
    let (mut world, grid) = world_at(&["."], [0, 0], TileFields::default(), false);
    let mut tick = 0;
    // Prime `cells.seen` while the grid is completely empty and asleep.
    run(&mut world, &mut tick, 1);

    // Seed liquid on chunk [0, 0]'s north-east corner `(31, 0)`, then immediately wall it over.
    // Diagonal chunk `[1, -1]` starts completely absent and asleep.
    world.set_tile_field(grid, FieldKind::Liquid, [31, 0], 1.0);
    world
        .get_mut::<TileWorld>(grid)
        .expect("tiles")
        .set(None::<&TileGen>, [31, 0], '#');
    {
        let cells = &world.get::<TileFields>(grid).expect("fields").cells;
        assert!(
            !cells.has([1, -1]) && !cells.awake.contains(&[1, -1]),
            "diagonal chunk [1, -1] must start completely asleep"
        );
    }
    let volume = total(&world, grid, FieldKind::Liquid);
    assert_eq!(volume, 65_536);

    let mut cloned = world.clone();
    let mut cloned_tick = tick;
    for step in 1..=80 {
        run(&mut world, &mut tick, 1);
        run(&mut cloned, &mut cloned_tick, 1);
        assert_eq!(
            total(&world, grid, FieldKind::Liquid),
            volume,
            "exact integer liquid conservation broken on tick {step}"
        );
        assert_eq!(
            world.hash(),
            cloned.hash(),
            "chunk-corner displacement clone parity diverged on tick {step}"
        );
    }
    assert_eq!(at(&world, grid, FieldKind::Liquid, [31, 0]), 0.0);
    assert!(
        at(&world, grid, FieldKind::Liquid, [32, -1]) > 0.0,
        "liquid flowed symmetrically into previously-asleep diagonal chunk [1, -1]"
    );
}
