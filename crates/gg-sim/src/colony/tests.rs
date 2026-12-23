//! Tests of colonies: regions, rooms, paths in tiers, jobs with claims and needs.

use super::search::{STEPS, steps};
use super::*;
use crate::{Tile, TileGen, jobs};

/// A grid of `rows`, `#` solid and `+` a door, on a new world.
fn grid(rows: &[&str]) -> (World, Entity) {
    let mut world = World::default();
    let map = TileMap {
        tiles: rows.iter().map(|row| (*row).to_owned()).collect(),
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileMap::default()
    };
    let grid = PathGrid {
        doors: "+".into(),
        ..PathGrid::default()
    };
    let entity = world.spawn((Transform::IDENTITY, map, grid));
    (world, entity)
}

/// Ticks `world`'s colony `count` times from tick `from`.
fn tick(world: &mut World, from: &mut u64, count: u64) {
    for _ in 0..count {
        step_colony(world, Tick { number: *from });
        *from += 1;
    }
}

/// Two rooms of 3 by 3 and 4 by 3, a door between them, and a corridor below.
const ROOMS: [&str; 7] = [
    "#########",
    "#...#....",
    "#...+...#",
    "#...#...#",
    "#########",
    ".........",
    "#########",
];

#[test]
fn rooms_are_bounded_by_walls_and_doors() {
    let (mut world, grid) = grid(&ROOMS);
    let left = world.room_at(grid, [1, 1]).expect("a grid");
    let RoomAt::Room { id, tiles } = left else {
        panic!("a room: {left:?}");
    };
    assert_eq!(tiles, 9);
    assert_eq!(world.room_at(grid, [3, 3]), Some(left), "the same room");
    // The right room's top row runs to the map's last column, whose right is off the map.
    let right = world.room_at(grid, [6, 2]).expect("a grid");
    assert!(matches!(right, RoomAt::Room { tiles: 10, .. }), "{right:?}");
    assert_ne!(right, left);
    assert_eq!(world.room_at(grid, [4, 2]), Some(RoomAt::Door));
    assert_eq!(world.room_at(grid, [0, 0]), Some(RoomAt::Wall));
    assert_eq!(
        world.room_at(grid, [-5, 0]),
        Some(RoomAt::Wall),
        "off the map"
    );
    assert_eq!(
        world.connected(grid, [1, 1], [7, 3]),
        Some(true),
        "through the door"
    );
    assert_eq!(world.connected(grid, [1, 1], [4, 5]), Some(false));
    // Shutting the door, a solid tile, parts them; opening a wall joins the corridor.
    world
        .get_mut::<TileMap>(grid)
        .expect("a map")
        .set(4, 2, '#');
    assert_eq!(world.connected(grid, [1, 1], [7, 3]), Some(false));
    world
        .get_mut::<TileMap>(grid)
        .expect("a map")
        .set(2, 4, '.');
    let joined = world.room_at(grid, [1, 1]).expect("a grid");
    assert!(
        matches!(joined, RoomAt::Room { tiles: 19, .. }),
        "{joined:?}"
    );
    let RoomAt::Room { id: joined_id, .. } = joined else {
        unreachable!()
    };
    assert_eq!(joined_id, id, "named by its least region, which stayed");
    assert_eq!(world.room_at(grid, [4, 5]), Some(joined));
    // A grid whose rooms hold at most 10 tiles has that area outdoors.
    world.get_mut::<PathGrid>(grid).expect("a grid").room_most = 10;
    assert_eq!(world.room_at(grid, [1, 1]), Some(RoomAt::Outdoors));
}

/// Outdoors follows from the tiles alone, whatever was asked first: a flood that meets the regions
/// of one stopped outdoors is outdoors too.
#[test]
fn outdoors_is_outdoors_whatever_was_asked_first() {
    // 9 chunks of 1,024 open tiles, more than the 4,096 a room holds.
    let open = vec![".".repeat(96); 96];
    let open: Vec<&str> = open.iter().map(String::as_str).collect();
    let (mut fresh, map) = grid(&open);
    assert_eq!(fresh.room_at(map, [80, 80]), Some(RoomAt::Outdoors));
    let (mut world, map) = grid(&open);
    // A flood from the far corner stops at 5 chunks, leaving 4 to the next.
    assert_eq!(world.room_at(map, [0, 0]), Some(RoomAt::Outdoors));
    assert_eq!(world.room_at(map, [80, 80]), Some(RoomAt::Outdoors));
}

/// A flood that met an outdoors one is forgotten with it: a wall that later parts their open area
/// gives the answers a fresh world gives.
#[test]
fn a_wall_parts_floods_that_met_outdoors() {
    // 7 chunks in a row, 1,024 open tiles each.
    let open = vec![".".repeat(224); 32];
    let open: Vec<&str> = open.iter().map(String::as_str).collect();
    // A wall down column 96, the first of the fourth chunk.
    let wall = |world: &mut World, map: Entity| {
        let tiles = world.get_mut::<TileMap>(map).expect("a map");
        for row in 0..32 {
            tiles.set(96, row, '#');
        }
    };
    let (mut world, map) = grid(&open);
    // From the east end, a flood stops at 5 chunks. From the west end, one meets it after 2.
    assert_eq!(world.room_at(map, [200, 5]), Some(RoomAt::Outdoors));
    assert_eq!(world.room_at(map, [5, 5]), Some(RoomAt::Outdoors));
    wall(&mut world, map);
    let (mut fresh, fresh_map) = grid(&open);
    wall(&mut fresh, fresh_map);
    let west = fresh.room_at(fresh_map, [5, 5]);
    assert!(
        matches!(west, Some(RoomAt::Room { tiles: 3072, .. })),
        "{west:?}"
    );
    assert_eq!(world.room_at(map, [5, 5]), west, "the west's 3 chunks");
    let east = fresh.room_at(fresh_map, [200, 5]);
    assert!(
        matches!(east, Some(RoomAt::Room { tiles: 4064, .. })),
        "{east:?}"
    );
    assert_eq!(
        world.room_at(map, [200, 5]),
        east,
        "the east's 4, less the wall"
    );
}

/// A tile world without a generator, open but where `rows` put walls `#` and doors `+`, from tile
/// (0, 0), with a path grid on its entity.
fn tile_world(rows: &[&str]) -> (World, Entity) {
    let mut world = World::default();
    let mut tiles = TileWorld {
        legend: vec![Tile::new('#', 0).solid(), Tile::new('+', 1)].into(),
        ..TileWorld::default()
    };
    for (row, text) in (0..).zip(rows) {
        for (column, symbol) in (0..).zip(text.chars()) {
            if symbol != '.' {
                tiles.set(None::<&TileGen>, [column, row], symbol);
            }
        }
    }
    let grid = PathGrid {
        doors: "+".into(),
        ..PathGrid::default()
    };
    let entity = world.spawn((Transform::IDENTITY, tiles, grid));
    (world, entity)
}

/// Sets the tile at `at` of `grid`'s tile world to `symbol`.
fn set_tile(world: &mut World, grid: Entity, at: [i64; 2], symbol: char) {
    let tiles = world.get_mut::<TileWorld>(grid).expect("a tile world");
    tiles.set(None::<&TileGen>, at, symbol);
}

/// Two houses of 3 by 3 tiles with a door between, and a door out of the left one's front.
const HOUSES: [&str; 6] = [
    "#########",
    "#...#...#",
    "#...+...#",
    "#...#...#",
    "##+######",
    ".........",
];

/// The tiles of the room `tile` is in, and what `tile` is in.
fn tiles_of(world: &mut World, grid: Entity, tile: [i64; 2]) -> (Option<RoomAt>, Vec<[i64; 2]>) {
    let mut out = Vec::new();
    let at = world.room_tiles(grid, tile, &mut out);
    (at, out)
}

/// A tile world's rooms are its tiles that walls and doors enclose: its open space, which has no
/// edge, floods past `room_most` and is outdoors. A wall taken down joins two rooms, one opened to
/// the outside is outdoors, and a wall built splits one.
#[test]
fn a_tile_world_s_rooms_are_what_its_walls_enclose() {
    let (mut world, grid) = tile_world(&HOUSES);
    let (left, tiles) = tiles_of(&mut world, grid, [2, 2]);
    assert!(
        matches!(left, Some(RoomAt::Room { tiles: 9, .. })),
        "{left:?}"
    );
    let rows = [1, 2, 3].map(|row| [1, 2, 3].map(|column| [column, row]));
    assert_eq!(tiles, rows.concat(), "row by row");
    let (right, _) = tiles_of(&mut world, grid, [6, 3]);
    assert!(matches!(right, Some(RoomAt::Room { tiles: 9, .. })));
    assert_ne!(left, right);
    assert_eq!(world.room_at(grid, [4, 2]), Some(RoomAt::Door));
    assert_eq!(world.room_at(grid, [2, 4]), Some(RoomAt::Door));
    assert_eq!(world.room_at(grid, [0, 0]), Some(RoomAt::Wall));
    assert_eq!(world.room_at(grid, [4, 5]), Some(RoomAt::Outdoors));
    assert_eq!(world.room_at(grid, [-300, 900]), Some(RoomAt::Outdoors));
    assert!(
        tiles_of(&mut world, grid, [4, 5]).1.is_empty(),
        "no room's tiles"
    );
    // The wall between them down: one room, the two and the tile opened.
    set_tile(&mut world, grid, [4, 1], ' ');
    let joined = world.room_at(grid, [2, 2]);
    assert!(
        matches!(joined, Some(RoomAt::Room { tiles: 19, .. })),
        "{joined:?}"
    );
    assert_eq!(world.room_at(grid, [6, 3]), joined);
    // Built again, and a wall down column 2 of the left: two rooms of 3.
    set_tile(&mut world, grid, [4, 1], '#');
    for row in 1..=3 {
        set_tile(&mut world, grid, [2, row], '#');
    }
    let (west, tiles) = tiles_of(&mut world, grid, [1, 2]);
    assert!(
        matches!(west, Some(RoomAt::Room { tiles: 3, .. })),
        "{west:?}"
    );
    assert_eq!(tiles, [[1, 1], [1, 2], [1, 3]]);
    let east = world.room_at(grid, [3, 2]);
    assert!(matches!(east, Some(RoomAt::Room { tiles: 3, .. })));
    assert_ne!(east, west);
    // The right house's back wall down: outdoors.
    set_tile(&mut world, grid, [6, 0], ' ');
    assert_eq!(world.room_at(grid, [6, 2]), Some(RoomAt::Outdoors));
    assert_eq!(world.room_at(grid, [6, 0]), Some(RoomAt::Outdoors));
}

/// Rooms and the doors walkers pass follow from the tiles and the walkers alone: a copy, whose
/// colony is empty, and a world restored from a snapshot answer as the world does.
///
/// A door is passed from when a walker steps onto it until it has stepped off.
#[test]
fn rooms_and_passed_doors_hold_in_copies_and_restores() {
    let (mut world, grid) = tile_world(&HOUSES);
    let walker = Walker {
        goal: Some([6, 2]),
        speed: 64,
        ..Walker::on(Some(grid), [2, 2])
    };
    let walker = world.spawn((Transform::IDENTITY, walker));
    let rooms =
        |world: &mut World| [[2, 2], [6, 2], [4, 2], [2, 5]].map(|at| tiles_of(world, grid, at));
    let before = rooms(&mut world);
    let mut passed = Vec::new();
    let mut opened = None;
    let mut number = 0;
    let mut snapshot = None;
    for _ in 0..60 {
        tick(&mut world, &mut number, 1);
        world.doors_passed(grid, &mut passed);
        let found = world.get::<Walker>(walker).expect("alive").clone();
        let on = [found.tile, found.next_tile()].contains(&[4, 2]);
        assert_eq!(
            passed == [[4, 2]],
            on,
            "passed while on or onto it: {found:?}"
        );
        if on && opened.is_none() {
            assert_ne!(found.tile, [4, 2], "opened a step ahead");
            opened = Some(number);
            snapshot = Some(world.clone());
        }
        let mut copied = Vec::new();
        world.clone().doors_passed(grid, &mut copied);
        assert_eq!(copied, passed, "a copy's walkers pass alike");
    }
    let arrived = world.get::<Walker>(walker).expect("alive");
    assert!(arrived.arrived && arrived.tile == [6, 2], "{arrived:?}");
    assert!(passed.is_empty(), "shut once passed");
    assert!(opened.is_some());
    assert_eq!(rooms(&mut world.clone()), before, "a copy floods alike");
    // A wall down, then the snapshot taken as the door opened restored.
    set_tile(&mut world, grid, [4, 1], ' ');
    assert_ne!(rooms(&mut world), before);
    world.clone_from(&snapshot.expect("taken"));
    assert_eq!(rooms(&mut world), before, "restored");
    world.doors_passed(grid, &mut passed);
    assert_eq!(passed, [[4, 2]], "its walker passing again");
}

/// Each tile's cost from `from`, by Dijkstra over every tile, 8 ways with no corner cut: the
/// truth the tiered search is held to.
fn costs(rows: &[&str], from: [i64; 2]) -> Vec<Vec<u32>> {
    let class = |[x, y]: [i64; 2]| {
        let row = usize::try_from(y).ok().and_then(|y| rows.get(y));
        let symbol = row.and_then(|row| row.as_bytes().get(usize::try_from(x).ok()?));
        u8::from(symbol.is_some_and(|&symbol| symbol != b'#'))
    };
    let mut cost = vec![vec![u32::MAX; rows[0].len()]; rows.len()];
    let mut open = std::collections::BinaryHeap::new();
    cost[from[1] as usize][from[0] as usize] = 0;
    open.push(std::cmp::Reverse((0, from)));
    while let Some(std::cmp::Reverse((at_cost, at))) = open.pop() {
        if at_cost > cost[at[1] as usize][at[0] as usize] {
            continue;
        }
        for dir in 0..8u8 {
            if !steps(at, dir, class) {
                continue;
            }
            let [dx, dy] = STEPS[usize::from(dir)];
            let next = [at[0] + dx, at[1] + dy];
            let step = if dir % 2 == 0 { 10 } else { 14 };
            let slot = &mut cost[next[1] as usize][next[0] as usize];
            if at_cost + step < *slot {
                *slot = at_cost + step;
                open.push(std::cmp::Reverse((at_cost + step, next)));
            }
        }
    }
    cost
}

/// A maze of `size` by `size` tiles from `seed`: walls in rows and columns every 6 tiles, with
/// gaps, and scattered rocks.
fn maze(size: usize, seed: u32) -> Vec<String> {
    let mut state = seed.wrapping_mul(0x9e37_79b9) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    (0..size)
        .map(|y| {
            (0..size)
                .map(|x| {
                    let wall = (x % 6 == 0 || y % 6 == 0) && next() % 5 != 0;
                    let rock = next() % 9 == 0;
                    if x == 0 || y == 0 || x == size - 1 || y == size - 1 || wall || rock {
                        '#'
                    } else {
                        '.'
                    }
                })
                .collect()
        })
        .collect()
}

#[test]
fn paths_reach_what_tiles_reach_without_cutting_corners() {
    for seed in 1..6 {
        let rows = maze(80, seed);
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (mut world, grid) = grid(&rows);
        let open: Vec<[i64; 2]> = (0..80)
            .flat_map(|y| (0..80).map(move |x| [x, y]))
            .filter(|&[x, y]| rows[y as usize].as_bytes()[x as usize] == b'.')
            .collect();
        let from = open[open.len() / 7];
        let truth = costs(&rows, from);
        let walkers: Vec<(Entity, [i64; 2])> = (0..40)
            .map(|n| {
                let to = open[(n * 97 + 13) % open.len()];
                let walker = Walker {
                    goal: Some(to),
                    speed: 0,
                    ..Walker::on(Some(grid), from)
                };
                (world.spawn((Transform::IDENTITY, walker)), to)
            })
            .collect();
        let mut number = 0;
        tick(&mut world, &mut number, 2);
        let class = |[x, y]: [i64; 2]| {
            let row = usize::try_from(y).ok().and_then(|y| rows.get(y));
            let symbol = row.and_then(|row| row.as_bytes().get(usize::try_from(x).ok()?));
            u8::from(symbol.is_some_and(|&symbol| symbol != b'#'))
        };
        let mut worse = 0;
        for &(entity, to) in &walkers {
            let walker = world.get::<Walker>(entity).expect("alive");
            let best = truth[to[1] as usize][to[0] as usize];
            assert_eq!(walker.stuck, best == u32::MAX, "seed {seed}, to {to:?}");
            if best == u32::MAX {
                continue;
            }
            let mut at = from;
            let mut cost = 0;
            for (tile, dir) in walker.steps() {
                assert_eq!(tile, at);
                assert!(
                    steps(at, dir, class),
                    "seed {seed}: a step into a wall at {at:?}"
                );
                let [dx, dy] = STEPS[usize::from(dir)];
                at = [at[0] + dx, at[1] + dy];
                cost += if dir % 2 == 0 { 10 } else { 14 };
            }
            if walker.path.len() < search::RUNS_MOST {
                assert_eq!(at, to, "seed {seed}: the path ends at the goal");
                assert!(cost >= best);
                // Corridors of regions cost a little over the best, rarely much.
                worse += u32::from(cost * 10 > best * 13);
            }
        }
        assert!(
            worse <= 4,
            "seed {seed}: {worse} paths a third worse than the best"
        );
    }
}

#[test]
fn walkers_walk_round_a_wall_built_in_their_way() {
    let rows = [
        "############",
        "#..........#",
        "#..........#",
        "#..........#",
        "#..........#",
        "############",
    ];
    let (mut world, grid) = grid(&rows);
    let walker = Walker {
        goal: Some([10, 2]),
        speed: 64,
        ..Walker::on(Some(grid), [1, 2])
    };
    let walker = world.spawn((Transform::IDENTITY, walker));
    let mut number = 0;
    tick(&mut world, &mut number, 10);
    let along = world.get::<Walker>(walker).expect("alive").tile;
    assert!(along[0] > 1 && along[0] < 6, "walking: {along:?}");
    // A wall across rows 1 to 3 at column 7: the way left is row 4.
    let map = world.get_mut::<TileMap>(grid).expect("a map");
    for row in 1..4 {
        map.set(7, row, '#');
    }
    tick(&mut world, &mut number, 2);
    let rerouted = world.get::<Walker>(walker).expect("alive");
    assert!(
        rerouted.steps().any(|(tile, _)| tile[1] == 4),
        "round the wall's end"
    );
    tick(&mut world, &mut number, 80);
    let arrived = world.get::<Walker>(walker).expect("alive");
    assert!(arrived.arrived, "{arrived:?}");
    assert_eq!(arrived.tile, [10, 2]);
    let at = world.get::<Transform>(walker).expect("placed").translation;
    assert_eq!(
        [at.x, at.y],
        [10.5, -2.5],
        "its transform in the tile's middle"
    );
    // Walling the goal off leaves it stuck.
    let map = world.get_mut::<TileMap>(grid).expect("a map");
    map.set(7, 4, '#');
    world.get_mut::<Walker>(walker).expect("alive").goal = Some([1, 1]);
    tick(&mut world, &mut number, 3);
    assert!(world.get::<Walker>(walker).expect("alive").stuck);
}

/// A world of `workers` workers and `count` jobs over a field of rooms, each tick checked for two
/// workers holding one job.
fn crowd(workers: usize, count: usize) -> (World, Vec<Entity>, Vec<Entity>) {
    let rows: Vec<String> = (0..48)
        .map(|y| {
            (0..96)
                .map(|x| match (x % 12, y % 12) {
                    (0, 6) | (6, 0) => '+',
                    (0, _) | (_, 0) => '#',
                    _ => '.',
                })
                .collect()
        })
        .collect();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let (mut world, grid) = grid(&rows);
    world.get_mut::<PathGrid>(grid).expect("a grid").picks = 8;
    let tile = |n: usize| [(1 + n * 7 % 94) as i64, (1 + n * 5 % 46) as i64];
    let open = |at: [i64; 2]| at[0] % 12 != 0 && at[1] % 12 != 0;
    let mut spots = (0..).map(tile).filter(|&at| open(at));
    let workers = (0..workers)
        .map(|n| {
            let walker = Walker {
                speed: 128,
                ..Walker::on(Some(grid), spots.next().expect("a spot"))
            };
            let worker = Worker::of(0b11 << (n % 2));
            world.spawn((Transform::IDENTITY, walker, worker))
        })
        .collect();
    let jobs = (0..count)
        .map(|n| {
            let job = Job {
                grid: Some(grid),
                kind: (n % 3) as u32,
                priority: (n % 4 == 0) as i32,
                at: spots.next().expect("a spot"),
                work: 8,
                ..Job::default()
            };
            world.spawn(job)
        })
        .collect();
    (world, workers, jobs)
}

/// Fails if two workers hold one job, or a job's claimant doesn't name it back.
fn claims_hold(world: &World, workers: &[Entity]) {
    let mut held: Vec<Entity> = workers
        .iter()
        .filter_map(|&worker| world.get::<Worker>(worker)?.job)
        .collect();
    let count = held.len();
    held.sort_unstable();
    held.dedup();
    assert_eq!(held.len(), count, "two workers hold a job");
}

/// Workers claim jobs one each and do them all. Each job done is heard once, naming its worker.
#[test]
fn workers_claim_jobs_one_each_and_do_them() {
    let (mut world, workers, jobs) = crowd(60, 40);
    world.listen();
    let mut heard = Vec::new();
    let mut number = 0;
    for _ in 0..600 {
        tick(&mut world, &mut number, 1);
        claims_hold(&world, &workers);
        world.turn_happenings();
        let happened = (0..).map_while(|at| world.happening(at));
        heard.extend(happened.map(|happening| match happening {
            Happening::JobDone { job, worker } => (job, worker),
            other => panic!("{other:?}"),
        }));
    }
    heard.sort_unstable();
    assert_eq!(heard.len(), jobs.len(), "each job heard done once");
    assert!(
        heard.windows(2).all(|pair| pair[0].0 != pair[1].0),
        "a job heard twice"
    );
    assert!(heard.iter().all(|(_, worker)| workers.contains(worker)));
    let done = jobs
        .iter()
        .filter(|&&job| world.get::<Job>(job).expect("a job").done)
        .count();
    // Kind 2's jobs are for workers of the second kind set only: all are done in the end.
    assert_eq!(done, jobs.len(), "every job done");
    let by: u32 = workers
        .iter()
        .map(|&w| world.get::<Worker>(w).expect("a worker").done)
        .sum();
    assert_eq!(by as usize, jobs.len());
    for &job in &jobs {
        assert_eq!(world.get::<Job>(job).expect("a job").claimant, None);
    }
    // With no jobs left, idle workers sleep.
    assert!(world.query::<(&Worker, &Asleep)>().count() > 50);
}

#[test]
fn claims_hold_on_threads_and_copies_go_alike() {
    let (mut world, workers, _) = crowd(80, 50);
    let mut number = 0;
    tick(&mut world, &mut number, 40);
    // A copy, its colony empty, goes on as its source does, on 4 threads against one.
    let mut copy = world.clone();
    let mut copy_number = number;
    jobs::on_threads(4, || {
        for _ in 0..200 {
            tick(&mut copy, &mut copy_number, 1);
            claims_hold(&copy, &workers);
        }
    });
    for _ in 0..200 {
        tick(&mut world, &mut number, 1);
    }
    assert_eq!(world.hash(), copy.hash());
    let done = |world: &World| -> Vec<u32> {
        workers
            .iter()
            .map(|&w| world.get::<Worker>(w).expect("a worker").done)
            .collect()
    };
    assert_eq!(done(&world), done(&copy));
    assert!(done(&world).iter().sum::<u32>() > 20);
}

#[test]
fn claims_go_on_despawn_cancel_and_contest() {
    let (mut world, workers, jobs) = crowd(2, 1);
    world.get_mut::<Job>(jobs[0]).expect("a job").work = 10_000;
    world.get_mut::<Job>(jobs[0]).expect("a job").kind = 1;
    let mut number = 0;
    tick(&mut world, &mut number, 4);
    let claimant = world.get::<Job>(jobs[0]).expect("a job").claimant;
    let first = claimant.expect("claimed");
    let other = workers.iter().copied().find(|&w| w != first).expect("two");
    // A despawned worker's claim is let go: the other picks the job up once it wakes.
    world.despawn(first).expect("alive");
    tick(&mut world, &mut number, 70);
    assert_eq!(
        world.get::<Job>(jobs[0]).expect("a job").claimant,
        Some(other)
    );
    assert_eq!(
        world.get::<Worker>(other).expect("a worker").job,
        Some(jobs[0])
    );
    // An edit giving another worker the same job is settled: the lesser ID keeps it.
    let third = world.spawn((
        Transform::IDENTITY,
        Walker::on(world.get::<Walker>(other).expect("a walker").grid, [1, 1]),
        Worker {
            job: Some(jobs[0]),
            ..Worker::of(1)
        },
    ));
    tick(&mut world, &mut number, 1);
    let keeper = [other, third]
        .into_iter()
        .min_by_key(|&w| world.id(w))
        .expect("two");
    let held = |world: &World, w| world.get::<Worker>(w).expect("a worker").job;
    assert_eq!(
        world.get::<Job>(jobs[0]).expect("a job").claimant,
        Some(keeper)
    );
    assert_eq!(held(&world, keeper), Some(jobs[0]));
    assert_eq!(
        held(&world, if keeper == other { third } else { other }),
        None
    );
    // A cancelled job, despawned, is let go.
    world.despawn(jobs[0]).expect("alive");
    tick(&mut world, &mut number, 1);
    assert_eq!(held(&world, keeper), None);
}

#[test]
fn a_job_out_of_reach_is_let_go_and_left() {
    let (mut world, grid) = grid(&ROOMS);
    // The corridor below is walled off from the rooms.
    let walker = Walker::on(Some(grid), [1, 1]);
    let worker = world.spawn((Transform::IDENTITY, walker, Worker::of(1)));
    let job = Job {
        at: [4, 5],
        ..Job::default()
    };
    let job = world.spawn(job);
    let mut number = 0;
    tick(&mut world, &mut number, 6);
    let held = world.get::<Worker>(worker).expect("a worker");
    assert_eq!(held.job, None, "let go");
    assert_eq!(held.skip, Some(job));
    assert_eq!(world.get::<Job>(job).expect("a job").claimant, None);
}

#[test]
fn low_needs_pick_their_jobs_first_and_are_filled() {
    let (mut world, grid) = grid(&ROOMS);
    let hunger = Need {
        name: "hunger".into(),
        level: 100,
        decay: 2,
        low: 60,
        job: 5,
        fill: 1000,
        ..Need::default()
    };
    let needs = Needs {
        needs: vec![hunger],
    };
    let walker = Walker {
        speed: 128,
        ..Walker::on(Some(grid), [1, 1])
    };
    let worker = world.spawn((Transform::IDENTITY, walker, Worker::of(1), needs));
    let work = world.spawn(Job {
        at: [2, 2],
        work: 20,
        ..Job::default()
    });
    let table = world.spawn(Job {
        kind: 5,
        at: [6, 3],
        work: 4,
        repeat: true,
        ..Job::default()
    });
    // Placed late in a game, it's as hungry as it says, not starved.
    let mut number = 5000;
    tick(&mut world, &mut number, 3);
    assert_eq!(
        world.get::<Worker>(worker).expect("a worker").job,
        Some(work)
    );
    // Hunger falls low 21 ticks on, while it works: once done, it goes to the table, not idle.
    tick(&mut world, &mut number, 60);
    assert!(world.get::<Job>(work).expect("a job").done);
    let eaten = world.get::<Job>(table).expect("a table");
    assert!(eaten.times >= 1, "it ate");
    assert!(!eaten.done, "a table stays open");
    let need = &world.get::<Needs>(worker).expect("needs").needs[0];
    assert!(!need.is_low(number), "{need:?}");
}

/// Idle workers that find no job wait behind those that asked after them. So a crowd with nothing
/// to do, more than sleep through a pick a tick, still leaves a worker with a job open its turns.
#[test]
fn workers_that_find_no_job_wait_their_turn() {
    let (mut world, grid) = grid(&ROOMS);
    world.get_mut::<PathGrid>(grid).expect("a grid").picks = 1;
    let walker = Walker {
        speed: 128,
        ..Walker::on(Some(grid), [1, 1])
    };
    let busy = world.spawn((Transform::IDENTITY, walker, Worker::of(0b10)));
    world.spawn(Job {
        kind: 1,
        at: [2, 2],
        work: 2,
        repeat: true,
        ..Job::default()
    });
    // 80 workers of kind 0, which has no job: each finds none and sleeps 64 ticks.
    for _ in 0..80 {
        let walker = Walker::on(Some(grid), [6, 2]);
        world.spawn((Transform::IDENTITY, walker, Worker::of(0b1)));
    }
    let mut number = 0;
    tick(&mut world, &mut number, 400);
    // A turn about every 81 ticks: one each for the crowd and the busy worker.
    let done = world.get::<Worker>(busy).expect("a worker").done;
    assert!(done >= 4, "done {done} times");
}

#[test]
fn searches_wait_their_turn_in_the_order_asked() {
    let (mut world, grid) = grid(&ROOMS);
    world.get_mut::<PathGrid>(grid).expect("a grid").searches = 3;
    let walkers: Vec<Entity> = (0..9)
        .map(|_| {
            let walker = Walker {
                goal: Some([7, 3]),
                speed: 0,
                ..Walker::on(Some(grid), [1, 1])
            };
            world.spawn((Transform::IDENTITY, walker))
        })
        .collect();
    let mut number = 0;
    let waiting = |world: &World| -> Vec<bool> {
        let asked = |w| world.get::<Walker>(w).expect("alive").asked.is_some();
        walkers.iter().map(|&w| asked(w)).collect()
    };
    tick(&mut world, &mut number, 1);
    assert_eq!(waiting(&world).iter().filter(|&&w| w).count(), 6);
    let mut by_id = walkers.clone();
    by_id.sort_by_key(|&w| world.id(w));
    assert!(
        by_id[..3]
            .iter()
            .all(|&w| world.get::<Walker>(w).expect("a").asked.is_none())
    );
    tick(&mut world, &mut number, 2);
    assert!(waiting(&world).iter().all(|&w| !w));
}

#[test]
fn paths_cross_a_tile_world_and_follow_its_digs() {
    let mut world = World::default();
    let tiles = TileWorld {
        legend: ['g', 'd', '#', 'o']
            .map(|s| Tile::new(s, 0).solid())
            .into_iter()
            .collect(),
        ..TileWorld::default()
    };
    let generator = TileGen {
        seed: 7,
        height: 400,
        surface: 40,
        ..TileGen::default()
    };
    let grid = world.spawn((Transform::IDENTITY, tiles, generator, PathGrid::default()));
    // Along the air above the hills, from far left to far right.
    let walker = Walker {
        goal: Some([400, 0]),
        speed: 0,
        ..Walker::on(Some(grid), [-400, 0])
    };
    let walker = world.spawn((Transform::IDENTITY, walker));
    let mut number = 0;
    tick(&mut world, &mut number, 2);
    let found = world.get::<Walker>(walker).expect("alive");
    let end = |walker: &Walker| {
        walker.steps().last().map(|(tile, dir)| {
            let [dx, dy] = STEPS[usize::from(dir)];
            [tile[0] + dx, tile[1] + dy]
        })
    };
    assert!(!found.stuck, "{found:?}");
    assert_eq!(found.steps().count(), 800);
    assert_eq!(end(found), Some([400, 0]));
    // Into the ground: stuck until dug.
    world.get_mut::<Walker>(walker).expect("alive").goal = Some([-400, 80]);
    tick(&mut world, &mut number, 2);
    assert!(world.get::<Walker>(walker).expect("alive").stuck);
    let made = world.get::<TileGen>(grid).cloned();
    let tiles = world.get_mut::<TileWorld>(grid).expect("tiles");
    for row in 0..=80 {
        tiles.set(made.as_ref(), [-400, row], ' ');
    }
    world.get_mut::<Walker>(walker).expect("alive").goal = Some([-400, 79]);
    tick(&mut world, &mut number, 2);
    let dug = world.get::<Walker>(walker).expect("alive");
    assert!(!dug.stuck, "down the shaft");
    assert_eq!(end(dug), Some([-400, 79]));
    assert_eq!(world.room_at(grid, [-400, 60]), Some(RoomAt::Outdoors));
}

/// A moat walkers can't cross until a deck, a child tile world, bridges it.
#[test]
fn walkers_cross_a_moat_by_its_bridge() {
    let mut world = World::default();
    let mut tiles = TileWorld {
        legend: vec![Tile::new('~', 0).solid()].into(),
        ..TileWorld::default()
    };
    for at in -10..=10 {
        for tile in [[10, at], [30, at], [20 + at, -10], [20 + at, 10]] {
            tiles.set(None::<&TileGen>, tile, '~');
        }
    }
    let grid = world.spawn((Transform::IDENTITY, tiles, PathGrid::default()));
    let walker = Walker {
        goal: Some([20, 0]),
        speed: 0,
        ..Walker::on(Some(grid), [0, 0])
    };
    let walker = world.spawn((Transform::IDENTITY, walker));
    let mut number = 0;
    tick(&mut world, &mut number, 2);
    assert!(world.get::<Walker>(walker).expect("alive").stuck);
    let mut decks = TileWorld {
        legend: vec![Tile::new('=', 1)].into(),
        ..TileWorld::default()
    };
    decks.set(None::<&TileGen>, [10, 3], '=');
    let bridge = world.spawn((Transform::IDENTITY, decks));
    world.set_parent(bridge, Some(grid)).expect("parents");
    world.get_mut::<Walker>(walker).expect("alive").goal = Some([20, 1]);
    tick(&mut world, &mut number, 2);
    let crossing = world.get::<Walker>(walker).expect("alive");
    assert!(!crossing.stuck, "{crossing:?}");
    let over = crossing.steps().any(|(tile, dir)| {
        let [dx, dy] = STEPS[usize::from(dir)];
        [tile[0] + dx, tile[1] + dy] == [10, 3]
    });
    assert!(over, "over the bridge");
}

/// The jobs' board moves in its index only the jobs that changed, and picks as a board that
/// indexes every job afresh does.
#[test]
fn the_board_moves_only_the_jobs_that_changed_and_picks_as_one_made_afresh() {
    let mut world = World::default();
    let grid = world.spawn(PathGrid::default());
    let mut jobs: Vec<Entity> = (0..200i64)
        .map(|n| {
            let job = Job {
                kind: (n % 3) as u32,
                priority: (n % 4 == 0).into(),
                at: [(n * 37) % 300, (n * 53) % 300],
                ..Job::default()
            };
            world.spawn(job)
        })
        .collect();
    let mut board = work::Board::default();
    board.scan(&world, grid);
    let mut moved = board.moved;
    assert_eq!(moved, 200);
    board.scan(&world, grid);
    assert_eq!(board.moved, moved, "a still board moves nothing");
    let mut bits = 7u64;
    for round in 0..40 {
        bits = crate::tile_gen::mix(bits);
        let at = (bits % jobs.len() as u64) as usize;
        let changes = match round % 4 {
            0 => {
                world.get_mut::<Job>(jobs[at]).expect("alive").priority += 1;
                2
            }
            1 => {
                world.get_mut::<Job>(jobs[at]).expect("alive").at = [bits as i64 % 300, 7];
                2
            }
            2 => {
                world.despawn(jobs.swap_remove(at)).expect("alive");
                1
            }
            _ => {
                jobs.push(world.spawn(Job {
                    at: [5, bits as i64 % 300],
                    ..Job::default()
                }));
                1
            }
        };
        board.scan(&world, grid);
        assert!(board.moved - moved <= changes, "round {round}");
        moved = board.moved;
        let mut afresh = work::Board::default();
        afresh.scan(&world, grid);
        for tile in [[0, 0], [150, 150], [299, 10], [40, 260]] {
            for kinds in [1, 2, 4, 7] {
                let open = |_| true;
                assert_eq!(
                    board.best(grid, tile, kinds, None, open),
                    afresh.best(grid, tile, kinds, None, open),
                    "round {round}, {tile:?}, {kinds}"
                );
            }
        }
    }
}

/// A footprint standing on `grid` from front left tile `at`, `size` tiles across and up.
fn footprint(world: &mut World, grid: Entity, at: [i64; 2], size: [u32; 2]) -> Entity {
    let middle = crate::TileWorld::middle(at);
    let placed = Transform::from_translation(middle.extend(0.0));
    let entity = world.spawn((
        placed,
        crate::Footprint {
            columns: size[0],
            rows: size[1],
            solid: true,
        },
    ));
    world.set_parent(entity, Some(grid)).expect("parented");
    entity
}

/// A solid footprint blocks its tiles: walkers go round one placed in their way, and rooms flood
/// round it. Moving or taking it away opens its tiles again.
#[test]
fn walkers_and_rooms_go_round_footprints() {
    let rows = [
        "############",
        "#..........#",
        "#..........#",
        "#..........#",
        "#..........#",
        "############",
    ];
    let (mut world, grid) = grid(&rows);
    let room = |world: &mut World| match world.room_at(grid, [1, 1]) {
        Some(RoomAt::Room { tiles, .. }) => tiles,
        other => panic!("a room: {other:?}"),
    };
    assert_eq!(room(&mut world), 40);
    let walker = Walker {
        goal: Some([10, 2]),
        speed: 64,
        ..Walker::on(Some(grid), [1, 2])
    };
    let walker = world.spawn((Transform::IDENTITY, walker));
    let mut number = 0;
    tick(&mut world, &mut number, 10);
    // A footprint 2 across and 3 up, standing on row 3 at column 7: rows 1 to 3 blocked.
    let barn = footprint(&mut world, grid, [7, 3], [2, 3]);
    assert_eq!(world.room_at(grid, [7, 2]), Some(RoomAt::Wall));
    assert_eq!(room(&mut world), 34, "the room round it");
    tick(&mut world, &mut number, 2);
    let rerouted = world.get::<Walker>(walker).expect("alive");
    assert!(
        rerouted.steps().any(|(tile, _)| tile[1] == 4),
        "round the footprint's end"
    );
    tick(&mut world, &mut number, 80);
    let arrived = world.get::<Walker>(walker).expect("alive");
    assert!(arrived.arrived && arrived.tile == [10, 2], "{arrived:?}");
    // One that isn't solid blocks nothing; the barn moved a column frees column 7.
    world
        .get_mut::<crate::Footprint>(barn)
        .expect("alive")
        .solid = false;
    assert_eq!(room(&mut world), 40);
    world
        .get_mut::<crate::Footprint>(barn)
        .expect("alive")
        .solid = true;
    world
        .get_mut::<Transform>(barn)
        .expect("alive")
        .translation
        .x += 1.0;
    assert_eq!(world.room_at(grid, [7, 2]), world.room_at(grid, [1, 1]));
    assert_eq!(room(&mut world), 34);
    assert_eq!(world.room_at(grid, [9, 2]), Some(RoomAt::Wall));
    world.despawn(barn).expect("despawned");
    assert_eq!(room(&mut world), 40, "taken away");
}

/// A footprint fits where its tiles are open, on the map and under no other footprint.
#[test]
fn footprints_fit_open_tiles_alone() {
    let rows = ["######", "#....#", "#....#", "#..#.#", "######"];
    let (mut world, grid) = grid(&rows);
    let fits = |world: &World, at, size| crate::fits(world, grid, at, size, None);
    assert!(fits(&world, [1, 2], [2, 2]));
    assert!(!fits(&world, [0, 2], [2, 2]), "on a wall");
    assert!(!fits(&world, [2, 3], [2, 2]), "over the pillar");
    assert!(!fits(&world, [4, 2], [3, 1]), "off the open tiles");
    assert!(!fits(&world, [1, -1], [1, 1]), "off the map");
    let bed = footprint(&mut world, grid, [1, 2], [2, 2]);
    assert!(!fits(&world, [2, 1], [1, 1]), "under the bed");
    assert!(
        crate::fits(&world, grid, [2, 1], [1, 1], Some(bed)),
        "but the bed itself"
    );
    assert!(fits(&world, [3, 2], [2, 2]), "beside it");
    assert!(!fits(&world, [3, 2], [2, 3]), "but too tall");
}

/// A stock of `count` items of `kind` standing at `at`, a child of `grid`.
fn stock(world: &mut World, grid: Entity, at: [i64; 2], kind: u32, count: u32) -> Entity {
    let middle = crate::TileWorld::middle(at).extend(0.0);
    let entity = world.spawn((
        Transform::from_translation(middle),
        Stock {
            kind,
            count,
            reserved: 0,
        },
    ));
    world.set_parent(entity, Some(grid)).expect("parented");
    entity
}

/// A haul of `count` from `from`, at tile `at`, into `into`, at tile `to`: kind 0, worked from
/// beside both ends, 4 ticks to put down.
fn haul(world: &mut World, ends: [(Entity, [i64; 2]); 2], count: u32) -> Entity {
    let [(from, at), (into, to)] = ends;
    let job = Job {
        at,
        touch: true,
        work: 4,
        ..Job::default()
    };
    let haul = Haul {
        from: Some(from),
        into: Some(into),
        to,
        count,
    };
    world.spawn((job, haul))
}

/// Items of `kind` in the world: in stocks and carried.
fn items(world: &World, kind: u32) -> u64 {
    let stocks = world.query::<&Stock>().filter(|stock| stock.kind == kind);
    let stocked: u64 = stocks.map(|stock| u64::from(stock.count)).sum();
    let loads = world
        .query::<&Worker>()
        .filter(|worker| worker.load_kind == kind);
    stocked + loads.map(|worker| u64::from(worker.load)).sum::<u64>()
}

/// The open field of rooms [`crowd`] works on, with 10 workers of kind 0, 4 stocks of 40 items of
/// kind 1 and 6 empty ones, and 24 hauls of 5, each source's 6 hauls into 6 destinations. A 25th
/// haul goes into a stock of kind 2, which its items never go into.
struct Yard {
    world: World,
    workers: Vec<Entity>,
    sources: Vec<Entity>,
    destinations: Vec<Entity>,
    hauls: Vec<Entity>,
    mismatched: Entity,
}

fn yard(seed: u64) -> Yard {
    let (built, _, _) = crowd(0, 0);
    let mut world = World::seeded(seed);
    let map = built.query::<&TileMap>().next().expect("a map").clone();
    let grid = world.spawn((Transform::IDENTITY, map, PathGrid::default()));
    world.get_mut::<PathGrid>(grid).expect("a grid").picks = 8;
    world.get_mut::<PathGrid>(grid).expect("a grid").doors = "+".into();
    let workers = (0..10)
        .map(|n| {
            let walker = Walker {
                speed: 96,
                ..Walker::on(Some(grid), [1 + n * 9, 3 + n * 4 % 40])
            };
            world.spawn((Transform::IDENTITY, walker, Worker::of(1)))
        })
        .collect();
    let at = |n: i64, row: i64| [2 + n * 15, row];
    let sources: Vec<Entity> = (0..4)
        .map(|n| stock(&mut world, grid, at(n, 9), 1, 40))
        .collect();
    let destinations: Vec<Entity> = (0..6)
        .map(|n| stock(&mut world, grid, at(n, 40), 1, 0))
        .collect();
    let hauls = (0..24)
        .map(|n| {
            let (s, d) = (n % 4, n % 6);
            let ends = [
                (sources[s], at(s as i64, 9)),
                (destinations[d], at(d as i64, 40)),
            ];
            haul(&mut world, ends, 5)
        })
        .collect();
    let other = stock(&mut world, grid, [50, 20], 2, 0);
    let mismatched = haul(&mut world, [(sources[0], at(0, 9)), (other, [50, 20])], 5);
    Yard {
        world,
        workers,
        sources,
        destinations,
        hauls,
        mismatched,
    }
}

/// Workers carry items between stocks, one worker a haul, and no item is lost or doubled on the
/// way. Each haul done is heard once. A haul between stocks of two kinds is never claimed.
#[test]
fn workers_haul_between_stocks_one_each_and_lose_nothing() {
    let Yard {
        mut world,
        workers,
        sources,
        destinations,
        hauls,
        mismatched,
        ..
    } = yard(1);
    world.listen();
    let stocks = world.query::<&Stock>().count();
    let mut heard = 0;
    let mut number = 0;
    let mut carried = false;
    for _ in 0..1500 {
        tick(&mut world, &mut number, 1);
        claims_hold(&world, &workers);
        assert_eq!(items(&world, 1), 160, "tick {number}");
        carried |= workers
            .iter()
            .any(|&w| world.get::<Worker>(w).expect("a worker").load > 0);
        world.turn_happenings();
        heard += (0..).map_while(|at| world.happening(at)).count();
    }
    assert!(carried, "loads were carried");
    assert_eq!(heard, hauls.len(), "each haul heard done once");
    for &job in &hauls {
        let found = world.get::<Job>(job).expect("a haul");
        assert!(found.done && found.times == 1, "{found:?}");
    }
    let count = |stock| world.get::<Stock>(stock).expect("a stock").count;
    assert!(sources.iter().all(|&s| count(s) == 10));
    assert!(destinations.iter().all(|&d| count(d) == 20));
    let left = world.get::<Job>(mismatched).expect("a haul");
    assert_eq!((left.done, left.times, left.claimant), (false, 0, None));
    assert_eq!(world.query::<&Stock>().count(), stocks, "nothing put down");
    assert!(
        workers
            .iter()
            .all(|&w| world.get::<Worker>(w).expect("a worker").load == 0)
    );
}

/// Ticks `world` from `number` until `until` holds, at most `most` ticks. Returns whether it held.
fn tick_until(
    world: &mut World,
    number: &mut u64,
    most: u64,
    until: impl Fn(&World) -> bool,
) -> bool {
    for _ in 0..most {
        tick(world, number, 1);
        if until(world) {
            return true;
        }
    }
    false
}

/// A haul whose end goes frees its worker. Its load isn't lost: the worker puts it down where it
/// stands, as a stock on its grid. A worker that finds its source empty lets the haul go, and the
/// haul isn't picked again until the source holds items.
#[test]
fn a_haul_whose_end_goes_frees_its_worker_and_puts_its_load_down() {
    let (mut world, grid) = grid(&ROOMS);
    let worker = |world: &mut World, at| {
        let walker = Walker {
            speed: 128,
            ..Walker::on(Some(grid), at)
        };
        world.spawn((Transform::IDENTITY, walker, Worker::of(1)))
    };
    let first = worker(&mut world, [1, 1]);
    let source = stock(&mut world, grid, [2, 1], 1, 10);
    let into = stock(&mut world, grid, [7, 3], 1, 0);
    let carrying = |world: &World, w: Entity| world.get::<Worker>(w).expect("a worker").load;
    let mut number = 0;
    // Its destination goes while it carries: the load is put down where it stands.
    let job = haul(&mut world, [(source, [2, 1]), (into, [7, 3])], 4);
    assert!(tick_until(&mut world, &mut number, 40, |w| carrying(
        w, first
    ) > 0));
    world.despawn(into).expect("alive");
    tick(&mut world, &mut number, 1);
    let held = world.get::<Worker>(first).expect("a worker");
    assert_eq!((held.job, held.load), (None, 0), "freed, its hands empty");
    let put: Vec<(Entity, Stock)> = (world.query::<(Entity, &Stock)>())
        .filter(|&(entity, _)| entity != source)
        .map(|(entity, stock)| (entity, *stock))
        .collect();
    let [
        (
            pile,
            Stock {
                kind: 1,
                count: 4,
                reserved: 0,
            },
        ),
    ] = put[..]
    else {
        panic!("{put:?}");
    };
    assert_eq!(world.parent(pile).expect("alive"), Some(grid));
    let tile = world.get::<Walker>(first).expect("a walker").tile;
    let placed = world.get::<Transform>(pile).expect("placed").translation;
    assert_eq!(TileWorld::tile_at(placed.truncate()), Some(tile));
    assert_eq!(items(&world, 1), 10, "6 left and 4 put down");
    let left = world.get::<Job>(job).expect("a haul");
    assert_eq!((left.claimant, left.done), (None, false));
    tick(&mut world, &mut number, 80);
    assert_eq!(
        world.get::<Worker>(first).expect("a worker").job,
        None,
        "never picked again"
    );
    world.despawn(job).expect("alive");
    // Its source goes before it's reached: the worker lets go, carrying nothing.
    let far = stock(&mut world, grid, [8, 2], 1, 5);
    let near = stock(&mut world, grid, [1, 3], 1, 0);
    let job = haul(&mut world, [(far, [8, 2]), (near, [1, 3])], 5);
    let holds =
        |world: &World, w: Entity, job| world.get::<Worker>(w).expect("a worker").job == Some(job);
    assert!(tick_until(&mut world, &mut number, 80, |w| holds(
        w, first, job
    )));
    world.despawn(far).expect("alive");
    tick(&mut world, &mut number, 1);
    assert_eq!(world.get::<Worker>(first).expect("a worker").job, None);
    assert_eq!(items(&world, 1), 10, "the source's 5 went with it");
    world.despawn(job).expect("alive");
    // Its job is cancelled while it carries: the load is put down.
    let job = haul(&mut world, [(source, [2, 1]), (near, [1, 3])], 2);
    assert!(tick_until(&mut world, &mut number, 120, |w| carrying(
        w, first
    ) > 0));
    world.despawn(job).expect("cancelled");
    tick(&mut world, &mut number, 1);
    assert_eq!(carrying(&world, first), 0);
    assert_eq!(
        world.query::<&Stock>().count(),
        3,
        "merged into existing pile on the same tile"
    );
    assert_eq!(world.get::<Stock>(pile).expect("pile").count, 6);
    assert_eq!(items(&world, 1), 10);
    // Two hauls of 3 from a stock of 3: the second worker there finds none, and lets go.
    let second = worker(&mut world, [6, 2]);
    let three = stock(&mut world, grid, [3, 2], 1, 3);
    let jobs = [[5, 1], [6, 3]].map(|to| {
        let into = stock(&mut world, grid, to, 1, 0);
        haul(&mut world, [(three, [3, 2]), (into, to)], 3)
    });
    let done = |world: &World| {
        world.get::<Job>(jobs[0]).expect("a haul").done
            || world.get::<Job>(jobs[1]).expect("a haul").done
    };
    assert!(tick_until(&mut world, &mut number, 200, done));
    tick(&mut world, &mut number, 40);
    let found = jobs.map(|job| world.get::<Job>(job).expect("a haul").clone());
    assert_eq!(found.iter().filter(|job| job.done).count(), 1, "{found:?}");
    assert!(found.iter().all(|job| job.claimant.is_none()));
    for w in [first, second] {
        let held = world.get::<Worker>(w).expect("a worker");
        assert_eq!((held.job, held.load), (None, 0));
    }
    assert_eq!(items(&world, 1), 13);
    // Once its source holds items again, the haul left open is done.
    world.get_mut::<Stock>(three).expect("a stock").count = 3;
    tick(&mut world, &mut number, 200);
    assert!(
        jobs.iter()
            .all(|&job| world.get::<Job>(job).expect("a haul").done)
    );
}

/// A world built from one seed hauls alike, each tick's hash the same, and a copy goes on as its
/// source does, on 4 threads against one. Loads put down where a destination went are alike too.
#[test]
fn hauls_go_alike_from_one_seed_and_on_copies() {
    // The third destination goes while a load is being carried to it away from its source.
    let carried_to = |world: &World, into: Entity| {
        world.query::<(&Worker, &Walker)>().any(|(worker, walker)| {
            let job = worker.job.and_then(|job| world.get::<Job>(job));
            let haul = worker.job.and_then(|job| world.get::<Haul>(job));
            worker.load > 0
                && haul.is_some_and(|haul| haul.into == Some(into))
                && job.is_some_and(|job| walker.tile != job.at)
        })
    };
    let run = |world: &mut World,
               destinations: &[Entity],
               number: &mut u64,
               hashes: &mut Vec<_>| {
        for _ in 0..900 {
            if world.get::<Stock>(destinations[2]).is_some() && carried_to(world, destinations[2]) {
                world.despawn(destinations[2]).expect("alive");
            }
            tick(world, number, 1);
            hashes.push(world.hash());
        }
    };
    let Yard {
        mut world,
        destinations,
        ..
    } = yard(7);
    let mut again = yard(7);
    let (mut number, mut hashes) = (0, Vec::new());
    let (mut again_number, mut again_hashes) = (0, Vec::new());
    run(&mut world, &destinations, &mut number, &mut hashes);
    run(
        &mut again.world,
        &again.destinations,
        &mut again_number,
        &mut again_hashes,
    );
    assert_eq!(hashes, again_hashes, "one seed, one run");
    assert!(world.get::<Stock>(destinations[2]).is_none());
    assert_eq!(
        world.query::<&Stock>().count(),
        11,
        "a load put down in its place"
    );
    // A copy, its colony empty, goes on as its source does.
    let mut copy = world.clone();
    let mut copy_number = number;
    let (mut copied, mut kept) = (Vec::new(), Vec::new());
    jobs::on_threads(4, || {
        for _ in 0..300 {
            tick(&mut copy, &mut copy_number, 1);
            copied.push(copy.hash());
        }
    });
    for _ in 0..300 {
        tick(&mut world, &mut number, 1);
        kept.push(world.hash());
    }
    assert_eq!(copied, kept);
    assert_eq!(
        items(&copy, 1),
        items(&world, 1),
        "nothing lost on the copy"
    );
}

/// A walker standing still on a tile a wall is built on steps off it, to the first walkable tile
/// beside it along an edge: east, south, west, then north. One standing beside the wall stays.
#[test]
fn a_walker_on_a_tile_walled_over_steps_off() {
    let (mut world, grid) = grid(&ROOMS);
    let walker = |world: &mut World, at| {
        let walker = Walker {
            speed: 64,
            ..Walker::on(Some(grid), at)
        };
        world.spawn((Transform::IDENTITY, walker))
    };
    // East of [3, 3] is a wall and south the corridor's: it steps west. [2, 2] stays.
    let on = walker(&mut world, [3, 3]);
    let beside = walker(&mut world, [2, 2]);
    let mut number = 0;
    tick(&mut world, &mut number, 2);
    world
        .get_mut::<TileMap>(grid)
        .expect("a map")
        .set(3, 3, '#');
    tick(&mut world, &mut number, 8);
    let stepped = world.get::<Walker>(on).expect("alive");
    assert_eq!(
        (stepped.tile, stepped.moving),
        ([2, 3], None),
        "{stepped:?}"
    );
    assert_eq!(world.get::<Walker>(beside).expect("alive").tile, [2, 2]);
    // A worker on its job's tile steps off as it's walled over, and works on from beside it.
    let worker = world.spawn((
        Transform::IDENTITY,
        Walker::on(Some(grid), [6, 2]),
        Worker::of(1),
    ));
    let job = world.spawn(Job {
        at: [6, 2],
        touch: true,
        work: 40,
        ..Job::default()
    });
    tick(&mut world, &mut number, 4);
    assert!(world.get::<Walker>(worker).expect("alive").arrived);
    world
        .get_mut::<TileMap>(grid)
        .expect("a map")
        .set(6, 2, '#');
    tick(&mut world, &mut number, 60);
    assert_ne!(world.get::<Walker>(worker).expect("alive").tile, [6, 2]);
    assert!(
        world.get::<Job>(job).expect("a job").done,
        "worked from beside"
    );
    // An idle worker, asleep, wakes to step off, and sleeps again beside the wall.
    let idle = world.get::<Walker>(worker).expect("alive").tile;
    tick(&mut world, &mut number, 2);
    assert!(world.get::<Asleep>(worker).is_some());
    world
        .get_mut::<TileMap>(grid)
        .expect("a map")
        .set(idle[0] as u32, idle[1] as u32, '#');
    // A tile's step at 16 steps a tick.
    tick(&mut world, &mut number, 17);
    assert_ne!(world.get::<Walker>(worker).expect("alive").tile, idle);
    assert_eq!(world.get::<Walker>(worker).expect("alive").moving, None);
}

/// Untrusted `Writable` fields on `Walker`, `Footprint`, `Job` and `Need` neither panic nor freeze
/// the board's search.
#[test]
fn untrusted_writable_colony_and_footprint_fields_stay_bounded() {
    let (mut world, grid) = grid(&ROOMS);
    let walker_entity = world.spawn((
        Transform::IDENTITY,
        Walker {
            grid: Some(grid),
            speed: u32::MAX,
            tile: [i64::MAX, i64::MIN],
            moving: Some(99),
            progress: u32::MAX,
            path: vec![super::search::run(0, 10), super::search::run(6, 10)],
            ..Walker::default()
        },
    ));
    let mut number = 0;
    tick(&mut world, &mut number, 2);
    let stepped = world.get::<Walker>(walker_entity).expect("alive");
    assert_eq!((stepped.moving, stepped.progress), (None, 0));
    assert_eq!(stepped.tile, [i64::MAX, i64::MIN]);
    assert!(stepped.place().into_iter().all(f64::is_finite));

    let extreme_footprint = crate::Footprint {
        columns: u32::MAX,
        rows: u32::MAX,
        solid: true,
    };
    let rect = extreme_footprint.tiles([i64::MAX, i64::MIN]);
    assert_eq!(rect, [i64::MAX, i64::MIN, i64::MAX, i64::MIN]);
    assert!(!crate::fits(
        &world,
        grid,
        [i64::MAX, i64::MIN],
        [u32::MAX, u32::MAX],
        None
    ));

    let need = Need {
        level: 500,
        since: Some(u64::MAX - 2),
        low: 100,
        decay: 1,
        ..Need::default()
    };
    assert_eq!(need.low_from(u64::MAX - 2), Some(u64::MAX));

    // `Job::priority == i32::MIN` ranks below every higher priority, not above `i32::MAX`.
    let mut world = World::default();
    let grid = world.spawn((
        Transform::IDENTITY,
        TileWorld::default(),
        PathGrid::default(),
    ));
    let lowest = world.spawn(Job {
        grid: Some(grid),
        priority: i32::MIN,
        at: [1, 0],
        ..Job::default()
    });
    let highest = world.spawn(Job {
        grid: Some(grid),
        priority: i32::MAX,
        at: [5, 0],
        ..Job::default()
    });
    let mut board = super::work::Board::default();
    board.scan(&world, grid);
    assert_eq!(board.best(grid, [0, 0], 1, None, |_| true), Some(highest));
    assert_eq!(
        board.best(grid, [0, 0], 1, None, |job| job != highest),
        Some(lowest)
    );
    world.despawn(lowest).expect("alive");
    world.despawn(highest).expect("alive");
    board.scan(&world, grid);

    // The worker lies inside the level's bounds, with millions of empty rings to either job.
    let distant = [-1_000_000_000, 1_000_000_000].map(|n| {
        world.spawn(Job {
            grid: Some(grid),
            priority: 10,
            at: [n, n],
            ..Job::default()
        })
    });
    let fallback = world.spawn(Job {
        grid: Some(grid),
        priority: 5,
        at: [2, 2],
        ..Job::default()
    });
    board.scan(&world, grid);
    let probed = std::cell::RefCell::new(Vec::new());
    let picked = board.best(grid, [0, 0], 1, None, |job| {
        probed.borrow_mut().push(job);
        job == fallback
    });
    assert_eq!(picked, Some(fallback));
    let probed = probed.into_inner();
    assert!(distant.iter().all(|job| probed.contains(job)));
    assert_eq!(probed.len(), 3);
}

/// A worker without a `Walker` displaced from a contested job doesn't panic, and extreme tile
/// coordinates don't overflow `octile`, `at_goal`, or `regions_round`.
#[test]
fn displaced_walkerless_worker_and_extreme_search_coords_do_not_panic() {
    let (mut world, grid) = grid(&ROOMS);
    let first = world.spawn(Transform::IDENTITY);
    let second = world.spawn(Transform::IDENTITY);
    let (challenger, holder) = if world.id(first) < world.id(second) {
        (first, second)
    } else {
        (second, first)
    };
    let job = world.spawn(Job {
        grid: Some(grid),
        at: [2, 2],
        claimant: Some(holder),
        ..Job::default()
    });
    world
        .insert(
            holder,
            Worker {
                kinds: 1,
                job: Some(job),
                load: 5,
                load_kind: 1,
                ..Worker::default()
            },
        )
        .expect("alive");
    world
        .insert(challenger, Walker::on(Some(grid), [1, 1]))
        .expect("alive");
    world
        .insert(
            challenger,
            Worker {
                kinds: 1,
                job: Some(job),
                ..Worker::default()
            },
        )
        .expect("alive");
    let mut number = 0;
    tick(&mut world, &mut number, 1);
    let claimant = world.get::<Job>(job).expect("a job").claimant;
    assert_eq!(claimant, Some(challenger));
    let displaced = world.get::<Worker>(holder).expect("a worker");
    assert_eq!(displaced.job, None);
    assert_eq!(displaced.load, 5);

    assert_eq!(search::octile([i64::MIN, 0], [i64::MAX, 1]), u32::MAX / 2);
    assert!(!search::at_goal([i64::MIN, 0], [i64::MAX, 1], true));
    let walker = world.spawn((
        Transform::IDENTITY,
        Walker {
            grid: Some(grid),
            tile: [i64::MIN, 0],
            goal: Some([i64::MAX, 1]),
            touch: true,
            ..Walker::default()
        },
    ));
    tick(&mut world, &mut number, 2);
    assert!(world.get::<Walker>(walker).expect("alive").stuck);
}

/// Per-level open-job counts stay exact across scans, claims, releases, contests, done/repeat,
/// priority/kind/despawn edits, and let idle workers skip levels with no open jobs of their kinds.
#[test]
fn board_open_counts_stay_exact_and_skip_empty_levels() {
    use std::cell::Cell;

    let (mut world, grid) = grid(&ROOMS);
    let open_job = world.spawn(Job {
        grid: Some(grid),
        kind: 0,
        priority: 1,
        at: [1, 1],
        work: 1,
        ..Job::default()
    });
    let repeat_job = world.spawn(Job {
        grid: Some(grid),
        kind: 1,
        priority: 2,
        at: [2, 2],
        work: 1,
        repeat: true,
        ..Job::default()
    });
    // Priority 5 level full of non-open jobs (done, claimed, unready haul) across several chunks.
    let done_job = world.spawn(Job {
        grid: Some(grid),
        kind: 0,
        priority: 5,
        at: [3, 1],
        done: true,
        ..Job::default()
    });
    let empty_stock = stock(&mut world, grid, [6, 1], 1, 0);
    let dest_stock = stock(&mut world, grid, [7, 1], 1, 0);
    let unready_haul = world.spawn((
        Job {
            grid: Some(grid),
            kind: 0,
            priority: 5,
            at: [6, 1],
            ..Job::default()
        },
        Haul {
            from: Some(empty_stock),
            into: Some(dest_stock),
            to: [7, 1],
            count: 3,
        },
    ));
    let mut board = work::Board::default();
    board.scan(&world, grid);
    board.assert_open_counts(&world, grid);

    // Idle worker of kind 2 has zero open jobs anywhere: zero `open` probes across all levels.
    let probes = Cell::new(0usize);
    let none = board.best(grid, [1, 1], 1 << 2, None, |job| {
        probes.set(probes.get() + 1);
        work::open(&world, job)
    });
    assert_eq!(none, None);
    assert_eq!(probes.get(), 0, "skipped every level without probing jobs");

    // Worker of kind 0 skips priority 5 (0 open kind-0 jobs) and picks priority 1 directly.
    probes.set(0);
    let picked = board.best(grid, [1, 1], 1 << 0, None, |job| {
        probes.set(probes.get() + 1);
        work::open(&world, job)
    });
    assert_eq!(picked, Some(open_job));
    assert_eq!(probes.get(), 1, "probed only the open job in priority 1");

    // Edits to priority, kind, done, and despawn preserve exact open counts without moving
    // unchanged jobs.
    let moved_before = board.moved;
    board.scan(&world, grid);
    assert_eq!(board.moved, moved_before);
    board.assert_open_counts(&world, grid);

    world.get_mut::<Job>(open_job).expect("alive").priority = 5;
    world.get_mut::<Job>(repeat_job).expect("alive").kind = 3;
    world.despawn(done_job).expect("alive");
    world.despawn(unready_haul).expect("alive");
    board.scan(&world, grid);
    board.assert_open_counts(&world, grid);

    // Full colony tick lifecycle: claim -> release (stuck) -> contest -> done/repeat.
    let (mut world, grid) = self::grid(&ROOMS);
    let worker_a = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 128,
            ..Walker::on(Some(grid), [1, 1])
        },
        Worker::of(0b11),
    ));
    let job_done = world.spawn(Job {
        grid: Some(grid),
        kind: 0,
        priority: 2,
        at: [1, 1],
        work: 1,
        repeat: false,
        ..Job::default()
    });
    let job_repeat = world.spawn(Job {
        grid: Some(grid),
        kind: 1,
        priority: 1,
        at: [2, 1],
        work: 1,
        repeat: true,
        ..Job::default()
    });
    // Out-of-reach job in the walled-off corridor below: claimed then released on stuck.
    let job_unreachable = world.spawn(Job {
        grid: Some(grid),
        kind: 0,
        priority: 0,
        at: [4, 5],
        work: 2,
        ..Job::default()
    });
    let mut number = 0;
    for _ in 0..20 {
        tick(&mut world, &mut number, 1);
        world
            .resource::<Colony>()
            .expect("colony")
            .board
            .assert_open_counts(&world, grid);
    }
    assert!(world.get::<Job>(job_done).expect("alive").done);
    assert!(!world.get::<Job>(job_repeat).expect("alive").done);
    assert!(world.get::<Job>(job_repeat).expect("alive").times >= 1);

    // Contest: another worker claims `job_repeat` via edit while `worker_a` or nobody holds it.
    let worker_b = world.spawn((
        Transform::IDENTITY,
        Walker::on(Some(grid), [2, 1]),
        Worker {
            kinds: 0b11,
            job: Some(job_repeat),
            ..Worker::default()
        },
    ));
    let _ = (worker_a, worker_b, job_unreachable);
    for _ in 0..8 {
        tick(&mut world, &mut number, 1);
        world
            .resource::<Colony>()
            .expect("colony")
            .board
            .assert_open_counts(&world, grid);
    }
}

/// Mid-tick haul stock empty and refill immediately refresh open-job counts before `Colony::pick`
/// runs on the same tick.
#[test]
fn mid_tick_haul_stock_empty_and_refill_refresh_open_counts() {
    // Part 1: mid-tick refill of an empty intermediate stock makes a downstream haul claimable
    // by an idle worker on the exact same tick.
    let (mut world, grid) = grid(&ROOMS);
    let src = stock(&mut world, grid, [1, 1], 1, 0);
    let mid = stock(&mut world, grid, [2, 1], 1, 0);
    let dest = stock(&mut world, grid, [3, 1], 1, 0);
    let h1 = world.spawn((
        Job {
            grid: Some(grid),
            kind: 0,
            priority: 1,
            at: [1, 1],
            touch: true,
            work: 1,
            ..Job::default()
        },
        Haul {
            from: Some(src),
            into: Some(mid),
            to: [2, 1],
            count: 5,
        },
    ));
    let h2 = world.spawn((
        Job {
            grid: Some(grid),
            kind: 0,
            priority: 1,
            at: [2, 1],
            touch: true,
            work: 1,
            ..Job::default()
        },
        Haul {
            from: Some(mid),
            into: Some(dest),
            to: [3, 1],
            count: 5,
        },
    ));
    let carrier = world.spawn((
        Transform::IDENTITY,
        Walker {
            goal: Some([2, 1]),
            touch: true,
            arrived: true,
            ..Walker::on(Some(grid), [2, 1])
        },
        Worker {
            kinds: 1,
            job: Some(h1),
            load: 5,
            load_kind: 1,
            ..Worker::default()
        },
    ));
    world.get_mut::<Job>(h1).expect("alive").claimant = Some(carrier);
    let idle = world.spawn((
        Transform::IDENTITY,
        Walker::on(Some(grid), [2, 2]),
        Worker::of(1),
    ));

    let mut number = 0;
    tick(&mut world, &mut number, 1);
    assert_eq!(world.get::<Stock>(mid).expect("alive").count, 5);
    assert!(world.get::<Job>(h1).expect("alive").done);
    assert_eq!(
        world.get::<Worker>(idle).expect("alive").job,
        Some(h2),
        "idle worker claimed downstream haul on the exact tick its source stock refilled"
    );
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, grid);

    // Part 2: mid-tick emptying of a shared source stock removes another haul from open counts
    // before an idle worker picks on the same tick.
    let (mut world, grid) = self::grid(&ROOMS);
    let shared = stock(&mut world, grid, [1, 1], 1, 5);
    let d1 = stock(&mut world, grid, [2, 1], 1, 0);
    let d2 = stock(&mut world, grid, [3, 1], 1, 0);
    let first = world.spawn((
        Job {
            grid: Some(grid),
            kind: 0,
            priority: 1,
            at: [1, 1],
            touch: true,
            work: 4,
            ..Job::default()
        },
        Haul {
            from: Some(shared),
            into: Some(d1),
            to: [2, 1],
            count: 5,
        },
    ));
    let second = world.spawn((
        Job {
            grid: Some(grid),
            kind: 0,
            priority: 1,
            at: [1, 1],
            touch: true,
            work: 4,
            ..Job::default()
        },
        Haul {
            from: Some(shared),
            into: Some(d2),
            to: [3, 1],
            count: 5,
        },
    ));
    let picker = world.spawn((
        Transform::IDENTITY,
        Walker {
            goal: Some([1, 1]),
            touch: true,
            arrived: true,
            ..Walker::on(Some(grid), [1, 1])
        },
        Worker {
            kinds: 1,
            job: Some(first),
            ..Worker::default()
        },
    ));
    world.get_mut::<Job>(first).expect("alive").claimant = Some(picker);
    let bystander = world.spawn((
        Transform::IDENTITY,
        Walker::on(Some(grid), [2, 2]),
        Worker::of(1),
    ));

    let mut number = 0;
    tick(&mut world, &mut number, 1);
    assert_eq!(world.get::<Stock>(shared).expect("alive").count, 0);
    assert_eq!(world.get::<Worker>(picker).expect("alive").load, 5);
    assert_eq!(
        world.get::<Worker>(bystander).expect("alive").job,
        None,
        "emptied source stock invalidated sibling haul before pick"
    );
    assert_eq!(world.get::<Job>(second).expect("alive").claimant, None);
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, grid);
}

/// `BlockPool` retains only the peak block count across `LOWS` searches, reuses blocks across
/// distinct `Low` instances, and handles `current_stamp` `u32::MAX -> 0 -> 1` wraparound.
#[test]
fn block_pool_shares_peak_across_lows_and_handles_stamp_wraparound() {
    let (world, grid) = tile_world(&[]);
    let source = grid::Source::of(&world, grid, None, TileEdits::default()).expect("source");
    let mut regions = regions::Regions::default();
    let mut high = search::High::default();
    let mut corridor = Vec::new();
    // 40 chunks east (1,280 tiles): exceeds `POOL_ROOM` (32) so pool grows to corridor peak.
    let ends = [[0, 0], [1279, 0]];
    assert!(high.corridor(&mut regions, &source, ends, false, &mut corridor));
    let mut unique_chunks: Vec<ChunkKey> = corridor.iter().map(|r| r.chunk).collect();
    unique_chunks.sort_unstable();
    unique_chunks.dedup();
    let peak = unique_chunks.len();
    assert!(peak >= 40, "expected >= 40 chunks, got {peak}");

    let mut pool = search::BlockPool::default();
    pool.warm(search::POOL_ROOM);
    assert_eq!(pool.len(), search::POOL_ROOM);

    let mut lows: Vec<search::Low> = (0..LOWS).map(|_| search::Low::default()).collect();
    let mut baseline = Vec::new();
    for (i, low) in lows.iter_mut().enumerate() {
        let mut runs = Vec::new();
        assert!(low.path(&pool, &regions, &source, ends, false, &corridor, &mut runs));
        if i == 0 {
            baseline = runs;
        } else {
            assert_eq!(runs, baseline, "low {i} found identical path");
        }
        assert_eq!(
            pool.len(),
            peak,
            "pool holds peak of one search ({peak}), not LOWS * peak"
        );
    }
    assert!(pool.len() < LOWS * peak);

    // Cross-`Low` reuse of a single block in the same chunk produces exact paths without
    // allocating a second block or leaking stale stamps.
    let mut tiny_pool = search::BlockPool::default();
    tiny_pool.warm(1);
    let mut low_a = search::Low::default();
    let mut low_b = search::Low::default();
    let mut short_corridor = Vec::new();
    let mut runs_a = Vec::new();
    let mut runs_b = Vec::new();
    assert!(high.corridor(
        &mut regions,
        &source,
        [[1, 1], [10, 5]],
        false,
        &mut short_corridor,
    ));
    assert!(low_a.path(
        &tiny_pool,
        &regions,
        &source,
        [[1, 1], [10, 5]],
        false,
        &short_corridor,
        &mut runs_a,
    ));
    assert_eq!(tiny_pool.len(), 1);
    assert!(high.corridor(
        &mut regions,
        &source,
        [[10, 5], [2, 12]],
        false,
        &mut short_corridor,
    ));
    assert!(low_b.path(
        &tiny_pool,
        &regions,
        &source,
        [[10, 5], [2, 12]],
        false,
        &short_corridor,
        &mut runs_b,
    ));
    assert_eq!(
        tiny_pool.len(),
        1,
        "reused the single block across Low instances"
    );
    assert!(!runs_b.is_empty());

    // `current_stamp` wraparound (`u32::MAX -> 0 -> 1`) clears tile stamps and finds the exact
    // same path as a fresh search.
    pool.prime_stamp_wrap();
    let mut wrapped = Vec::new();
    assert!(lows[0].path(
        &pool,
        &regions,
        &source,
        ends,
        false,
        &corridor,
        &mut wrapped,
    ));
    assert_eq!(wrapped, baseline, "post-wraparound path matches baseline");
    assert_eq!(pool.len(), peak);

    let mut after_wrap = Vec::new();
    assert!(lows[1].path(
        &pool,
        &regions,
        &source,
        ends,
        false,
        &corridor,
        &mut after_wrap,
    ));
    assert_eq!(after_wrap, baseline);
    assert_eq!(pool.len(), peak);

    // End-to-end colony step warms and reuses `Colony::pool` and accounts for it in `bytes()`.
    let (mut world, grid) = tile_world(&[]);
    let walker = Walker {
        goal: Some([1279, 0]),
        speed: 0,
        ..Walker::on(Some(grid), [0, 0])
    };
    world.spawn((Transform::IDENTITY, walker));
    let mut number = 0;
    tick(&mut world, &mut number, 2);
    let colony = world.resource::<Colony>().expect("colony");
    assert!(colony.pool.len() >= 40, "pool grew to serve long corridor");
    assert!(colony.pool.len() < LOWS * 40);
    assert!(colony.bytes() >= colony.pool.bytes());
}

/// Claimed hauls reserve `haul.count` on `from.reserved` so idle workers don't over-claim,
/// mid-tick pickup/release/contest/deliver keep reservations and open counts exact, and external
/// despawns or corrupt reservations reconcile cleanly at tick start with zero steady allocations.
#[test]
fn haul_reservations_prevent_overclaiming_and_reconcile_leaks() {
    let make_worker = |world: &mut World, g: Entity, at| {
        let walker = Walker {
            speed: 64,
            ..Walker::on(Some(g), at)
        };
        world.spawn((Transform::IDENTITY, walker, Worker::of(1)))
    };
    let (mut world, g) = grid(&ROOMS);
    let w1 = make_worker(&mut world, g, [1, 1]);
    let w2 = make_worker(&mut world, g, [6, 1]);
    let w3 = make_worker(&mut world, g, [6, 3]);
    let from = stock(&mut world, g, [3, 2], 1, 5);
    let into1 = stock(&mut world, g, [1, 3], 1, 0);
    let into2 = stock(&mut world, g, [7, 2], 1, 0);
    let into3 = stock(&mut world, g, [8, 3], 1, 0);
    let h1 = haul(&mut world, [(from, [3, 2]), (into1, [1, 3])], 3);
    let h2 = haul(&mut world, [(from, [3, 2]), (into2, [7, 2])], 3);
    let h3 = haul(&mut world, [(from, [3, 2]), (into3, [8, 3])], 3);
    let mut number = 0;

    // 5 items available with hauls of 3: 1st claims (reserved 3 < 5), 2nd claims (reserved 6 >= 5),
    // 3rd is blocked by reservation. Both claimants keep holding while walking (`count > 0`).
    tick(&mut world, &mut number, 1);
    assert_eq!(world.get::<Stock>(from).expect("stock").reserved, 6);
    let claimed = [h1, h2, h3]
        .into_iter()
        .filter(|&h| world.get::<Job>(h).expect("job").claimant.is_some())
        .count();
    assert_eq!(claimed, 2, "only 2 hauls claimed; 3rd blocked by reserved");
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);

    // Clone parity while reservations are active.
    let mut cloned = world.clone();
    let mut cloned_number = number;
    tick(&mut world, &mut number, 2);
    tick(&mut cloned, &mut cloned_number, 2);
    assert_eq!(world.hash(), cloned.hash(), "reservation clone parity");
    assert_eq!(world.get::<Stock>(from).expect("stock").reserved, 6);

    // External leak scenarios: despawn one claimant and corrupt `reserved`, plus mark a live
    // haul `done = true` while another live claim stays active -> reconciles accurately.
    let active: Vec<(Entity, Entity)> = [h1, h2, h3]
        .into_iter()
        .filter_map(|h| Some((h, world.get::<Job>(h).expect("job").claimant?)))
        .collect();
    assert_eq!(active.len(), 2);
    let (dropped_job, dropped_worker) = active[0];
    let (kept_job, kept_worker) = active[1];
    world.despawn(dropped_worker).expect("alive");
    world.get_mut::<Stock>(from).expect("stock").reserved = 999;
    // Also mark a fresh haul done with claimant to ensure Ask::LetGo doesn't double-subtract.
    world.get_mut::<Job>(dropped_job).expect("job").done = true;
    // Wake the third worker so we also verify board refresh opens the third haul once reconciled.
    let idle = [w1, w2, w3]
        .into_iter()
        .find(|&w| w != dropped_worker && w != kept_worker)
        .expect("third worker");
    world.wake(idle).expect("alive");
    tick(&mut world, &mut number, 1);
    let _ = kept_job;
    let expected_reserved: u32 = [h1, h2, h3]
        .into_iter()
        .filter(|&h| {
            let j = world.get::<Job>(h).expect("job");
            !j.done
                && j.claimant
                    .and_then(|w| world.get::<Worker>(w))
                    .is_some_and(|w| w.job == Some(h) && w.load == 0)
        })
        .count() as u32
        * 3;
    assert_eq!(
        world.get::<Stock>(from).expect("stock").reserved,
        expected_reserved,
        "reconciled against live claims"
    );
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);

    // Mid-tick Ask::LetGo (destination despawned while walking unpicked) frees `from.reserved`
    // in the same tick so a waiting idle worker can claim another haul from `from`.
    let (mut world, g) = grid(&ROOMS);
    let a = make_worker(&mut world, g, [1, 1]);
    let b = make_worker(&mut world, g, [6, 3]);
    let s = stock(&mut world, g, [3, 2], 1, 3);
    let d1 = stock(&mut world, g, [1, 3], 1, 0);
    let d2 = stock(&mut world, g, [8, 3], 1, 0);
    let j1 = haul(&mut world, [(s, [3, 2]), (d1, [1, 3])], 3);
    let j2 = haul(&mut world, [(s, [3, 2]), (d2, [8, 3])], 3);
    let mut n = 0;
    tick(&mut world, &mut n, 1);
    assert_eq!(world.get::<Stock>(s).expect("s").reserved, 3);
    let (first_job, first_dest, other_job) = if world.get::<Job>(j1).expect("j1").claimant.is_some()
    {
        (j1, d1, j2)
    } else {
        (j2, d2, j1)
    };
    let idle_w = if world.get::<Job>(first_job).expect("j").claimant == Some(a) {
        b
    } else {
        a
    };
    world.despawn(first_dest).expect("alive");
    world.wake(idle_w).expect("alive");
    tick(&mut world, &mut n, 1);
    assert_eq!(
        world.get::<Job>(other_job).expect("other").claimant,
        Some(idle_w),
        "idle worker claimed other haul in the same tick after LetGo freed reserved"
    );
    assert_eq!(world.get::<Stock>(s).expect("s").reserved, 3);
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);

    // Mid-tick deliver into a stock with `count == reserved > 0` refreshes board so a haul from
    // that stock becomes claimable in the same tick.
    let (mut world, g) = grid(&ROOMS);
    let courier = make_worker(&mut world, g, [2, 2]);
    let holder = make_worker(&mut world, g, [8, 3]);
    let taker = make_worker(&mut world, g, [6, 1]);
    let hub = stock(&mut world, g, [3, 2], 1, 3);
    let dst1 = stock(&mut world, g, [7, 3], 1, 0);
    let dst2 = stock(&mut world, g, [7, 1], 1, 0);
    let src = stock(&mut world, g, [1, 2], 1, 3);
    let deliver_job = Job {
        at: [1, 2],
        touch: true,
        work: 1,
        claimant: Some(courier),
        ..Job::default()
    };
    let deliver_haul = Haul {
        from: Some(src),
        into: Some(hub),
        to: [3, 2],
        count: 3,
    };
    let dj = world.spawn((deliver_job, deliver_haul));
    {
        let w = world.get_mut::<Worker>(courier).expect("courier");
        (w.job, w.load, w.load_kind) = (Some(dj), 3, 1);
        let wk = world.get_mut::<Walker>(courier).expect("courier");
        (wk.goal, wk.touch, wk.planned, wk.planned_touch, wk.arrived) =
            (Some([3, 2]), true, Some([3, 2]), true, true);
    }
    let out1 = haul(&mut world, [(hub, [3, 2]), (dst1, [7, 3])], 3);
    world.get_mut::<Job>(out1).expect("out1").claimant = Some(holder);
    world.get_mut::<Worker>(holder).expect("holder").job = Some(out1);
    let out2 = haul(&mut world, [(hub, [3, 2]), (dst2, [7, 1])], 3);
    let mut n = 0;
    tick(&mut world, &mut n, 1);
    assert!(world.get::<Job>(dj).expect("dj").done);
    assert_eq!(world.get::<Stock>(hub).expect("hub").count, 6);
    assert_eq!(
        world.get::<Job>(out2).expect("out2").claimant,
        Some(taker),
        "deliver into non-empty fully-reserved stock opened out2 in the same tick"
    );
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);

    // Mid-tick Contest: contester carrying load displaces unpicked holder -> releases reserved.
    let (mut world, g) = grid(&ROOMS);
    let mut workers = [
        make_worker(&mut world, g, [1, 1]),
        make_worker(&mut world, g, [2, 1]),
    ];
    workers.sort_by_key(|&w| world.id(w).expect("alive"));
    let [low_id, high_id] = workers;
    let s = stock(&mut world, g, [3, 2], 1, 3);
    let d = stock(&mut world, g, [7, 3], 1, 0);
    let j = haul(&mut world, [(s, [3, 2]), (d, [7, 3])], 3);
    world.get_mut::<Job>(j).expect("j").claimant = Some(high_id);
    world.get_mut::<Worker>(high_id).expect("high").job = Some(j);
    let low_w = world.get_mut::<Worker>(low_id).expect("low");
    (low_w.job, low_w.load, low_w.load_kind) = (Some(j), 3, 1);
    let mut n = 0;
    tick(&mut world, &mut n, 1);
    assert_eq!(world.get::<Job>(j).expect("j").claimant, Some(low_id));
    assert_eq!(
        world.get::<Stock>(s).expect("s").reserved,
        0,
        "carrying contester displaced unpicked holder and released reserved"
    );
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);

    // Steady ticks with active reservations allocate nothing.
    let (mut world, g) = grid(&ROOMS);
    let _w = make_worker(&mut world, g, [1, 1]);
    let s = stock(&mut world, g, [8, 3], 1, 6);
    let d = stock(&mut world, g, [1, 3], 1, 0);
    let _j = haul(&mut world, [(s, [8, 3]), (d, [1, 3])], 3);
    let mut n = 0;
    tick(&mut world, &mut n, 3);
    let (allocated, ()) = crate::allocations::counted(|| tick(&mut world, &mut n, 5));
    assert_eq!(allocated, 0, "steady reservation ticks allocate nothing");
}

/// `Job::worked` lives on `Job`, persists when another worker takes over a dropped job, resets to
/// 0 on completion (including repeating jobs), and matches clones mid-work.
#[test]
fn job_worked_persists_across_worker_handoff_and_resets_on_done() {
    let (mut world, grid) = grid(&ROOMS);
    let w1 = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 256,
            ..Walker::on(Some(grid), [2, 2])
        },
        Worker::of(1),
    ));
    let job = world.spawn(Job {
        at: [2, 2],
        work: 10,
        ..Job::default()
    });
    let mut number = 0;
    // Tick 1: w1 claims job; walk arrives immediately at [2, 2].
    tick(&mut world, &mut number, 1);
    // 4 ticks of work -> job.worked == 4.
    tick(&mut world, &mut number, 4);
    assert_eq!(world.get::<Job>(job).expect("job").worked, 4);
    assert!(!world.get::<Job>(job).expect("job").done);

    // Despawn w1 and spawn w2 on [2, 2]: w2 resumes from worked == 4 and finishes in 6 more ticks.
    world.despawn(w1).expect("alive");
    let _w2 = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 256,
            ..Walker::on(Some(grid), [2, 2])
        },
        Worker::of(1),
    ));
    // 1 tick to claim + arrive, 5 ticks -> worked == 9 (not done), 1 more tick -> done + worked == 0.
    tick(&mut world, &mut number, 6);
    assert_eq!(world.get::<Job>(job).expect("job").worked, 9);
    assert!(!world.get::<Job>(job).expect("job").done);
    let mut cloned = world.clone();
    let mut cloned_number = number;
    tick(&mut world, &mut number, 1);
    tick(&mut cloned, &mut cloned_number, 1);
    assert_eq!(world.hash(), cloned.hash(), "completion parity");
    let done = world.get::<Job>(job).expect("job");
    assert!(done.done && done.times == 1 && done.worked == 0);

    // Repeating job resets `worked` to 0 after each completion.
    let rep = world.spawn(Job {
        at: [2, 2],
        work: 4,
        repeat: true,
        ..Job::default()
    });
    tick(&mut world, &mut number, 12);
    let found = world.get::<Job>(rep).expect("rep");
    assert!(!found.done && found.times >= 2 && found.worked < found.work);
}

/// `haul::put_down` merges into the lowest-ID eligible pile of the same kind on the walker's tile,
/// skips ineligible stocks, and refreshes the board when merging into a haul source.
#[test]
fn put_down_merges_into_eligible_pile_and_skips_ineligible() {
    let (mut world, grid) = grid(&ROOMS);
    let spawn_carrier = |world: &mut World, tile: [i64; 2], kind: u32, load: u32| {
        let mut worker = Worker::of(1);
        (worker.load, worker.load_kind) = (load, kind);
        world.spawn((Transform::IDENTITY, Walker::on(Some(grid), tile), worker))
    };

    // Two eligible piles on [2, 2]: merges into the one with least EntityId.
    let p_a = stock(&mut world, grid, [2, 2], 1, 5);
    let p_b = stock(&mut world, grid, [2, 2], 1, 7);
    let (first_pile, second_pile) = if world.id(p_a) < world.id(p_b) {
        (p_a, p_b)
    } else {
        (p_b, p_a)
    };
    let carrier = spawn_carrier(&mut world, [2, 2], 1, 4);
    let merged = haul::put_down(&mut world, carrier, grid);
    assert_eq!(merged, Some(first_pile), "merged into least-ID pile");
    assert_eq!(
        world.get::<Stock>(first_pile).expect("first").count,
        if first_pile == p_a { 9 } else { 11 }
    );
    assert_eq!(
        world.get::<Stock>(second_pile).expect("second").count,
        if second_pile == p_b { 7 } else { 5 }
    );
    assert_eq!(world.query::<&Stock>().count(), 2, "no new pile spawned");

    // Ineligible stocks on [3, 2]: wrong kind, empty, overflow, Footprint, Machine, Job, live Haul::into.
    let tile = [3, 2];
    let wrong_kind = stock(&mut world, grid, tile, 2, 5);
    let empty = stock(&mut world, grid, tile, 1, 0);
    let full = stock(&mut world, grid, tile, 1, u32::MAX - 1);
    let with_fp = stock(&mut world, grid, tile, 1, 5);
    world
        .insert(with_fp, crate::Footprint::default())
        .expect("alive");
    let with_machine = stock(&mut world, grid, tile, 1, 5);
    world
        .insert(with_machine, crate::Machine::default())
        .expect("alive");
    let with_job = stock(&mut world, grid, tile, 1, 5);
    world.insert(with_job, Job::default()).expect("alive");
    let live_into = stock(&mut world, grid, tile, 1, 5);
    let _live_haul = haul(&mut world, [(p_a, [2, 2]), (live_into, tile)], 2);
    let stocks_before = world.query::<&Stock>().count();
    let carrier2 = spawn_carrier(&mut world, tile, 1, 3);
    assert_eq!(haul::put_down(&mut world, carrier2, grid), None);
    assert_eq!(
        world.query::<&Stock>().count(),
        stocks_before + 1,
        "none eligible -> spawned a fresh pile"
    );
    for (e, want) in [
        (wrong_kind, 5),
        (empty, 0),
        (full, u32::MAX - 1),
        (with_fp, 5),
        (with_machine, 5),
        (with_job, 5),
        (live_into, 5),
    ] {
        assert_eq!(world.get::<Stock>(e).expect("s").count, want);
    }

    // A done haul targeting `done_into` does NOT disqualify it from merging.
    let tile2 = [4, 2];
    let done_into = stock(&mut world, grid, tile2, 1, 5);
    let done_haul = haul(&mut world, [(p_a, [2, 2]), (done_into, tile2)], 2);
    world.get_mut::<Job>(done_haul).expect("job").done = true;
    let carrier3 = spawn_carrier(&mut world, tile2, 1, 2);
    assert_eq!(haul::put_down(&mut world, carrier3, grid), Some(done_into));
    assert_eq!(world.get::<Stock>(done_into).expect("s").count, 7);

    // Merging into a fully-reserved haul source during `Ask::Pick` refreshes the board so an idle
    // worker claims a waiting haul in the same tick.
    let (mut world, g) = self::grid(&ROOMS);
    let pile = stock(&mut world, g, [2, 2], 1, 3);
    let dst1 = stock(&mut world, g, [7, 2], 1, 0);
    let dst2 = stock(&mut world, g, [7, 3], 1, 0);
    let holder = world.spawn((
        Transform::IDENTITY,
        Walker::on(Some(g), [8, 3]),
        Worker::of(1),
    ));
    let j1 = haul(&mut world, [(pile, [2, 2]), (dst1, [7, 2])], 3);
    world.get_mut::<Job>(j1).expect("j1").claimant = Some(holder);
    world.get_mut::<Worker>(holder).expect("holder").job = Some(j1);
    let j2 = haul(&mut world, [(pile, [2, 2]), (dst2, [7, 3])], 3);
    let mut dropper_w = Worker::of(1);
    (dropper_w.load, dropper_w.load_kind) = (3, 1);
    let dropper = world.spawn((Transform::IDENTITY, Walker::on(Some(g), [2, 2]), dropper_w));
    let mut n = 0;
    tick(&mut world, &mut n, 1);
    assert_eq!(world.get::<Stock>(pile).expect("pile").count, 6);
    assert_eq!(
        world.get::<Job>(j2).expect("j2").claimant,
        Some(dropper),
        "merged load opened j2 for claiming in the same tick"
    );
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);
}

/// Walkers spawned or externally teleported onto blocked tiles escape even when the grid has no
/// tile changes, and externally teleported walkers whose paths hit walls reroute.
#[test]
fn external_walker_spawn_and_teleport_onto_blocked_tile_escapes() {
    let rows = ["#######", "#.....#", "#..#..#", "#.....#", "#######"];
    let (mut world, grid) = grid(&rows);
    let mut number = 0;
    // Step once with 0 walkers so `state.all` becomes false while `walker_seen == 0`.
    tick(&mut world, &mut number, 1);

    // Spawn the very first walker directly onto the blocked tile [3, 2].
    let first = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 128,
            ..Walker::on(Some(grid), [3, 2])
        },
    ));
    tick(&mut world, &mut number, 4);
    let tile = world.get::<Walker>(first).expect("alive").tile;
    assert_ne!(tile, [3, 2], "first spawned walker escaped blocked tile");
    assert_eq!(tile, [4, 2], "east tie-break without goal");

    // Grid is now idle (`walker_seen != 0`, `state.changed` empty): externally teleport onto [3, 2].
    world.get_mut::<Walker>(first).expect("alive").tile = [3, 2];
    tick(&mut world, &mut number, 4);
    assert_eq!(
        world.get::<Walker>(first).expect("alive").tile,
        [4, 2],
        "externally teleported walker escaped blocked tile"
    );

    // Spawn a second walker directly onto [3, 2] while grid is idle.
    let second = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 128,
            ..Walker::on(Some(grid), [3, 2])
        },
    ));
    tick(&mut world, &mut number, 4);
    assert_eq!(
        world.get::<Walker>(second).expect("alive").tile,
        [4, 2],
        "newly spawned walker escaped blocked tile on idle grid"
    );
}

/// Blocked-tile escape prefers the neighbor minimizing octile distance to `goal`, uses bounded
/// cardinal BFS when all four neighbors are blocked, matches clones mid-escape, and returns `None`
/// cleanly when sealed in more than 256 solid tiles.
#[test]
fn blocked_tile_escape_is_goal_directed_and_bfs_escapes_deep_walls_with_clone_parity() {
    // 1. Goal-directed 1-step escape: west goal picks west [2, 2], not east [4, 2].
    let rows = ["#######", "#.....#", "#..#..#", "#.....#", "#######"];
    let (mut world, grid) = grid(&rows);
    let w = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 128,
            goal: Some([1, 2]),
            ..Walker::on(Some(grid), [3, 2])
        },
    ));
    let mut number = 0;
    tick(&mut world, &mut number, 1);
    assert_eq!(
        world.get::<Walker>(w).expect("alive").moving,
        Some(4),
        "stepped west toward goal [1, 2]"
    );
    tick(&mut world, &mut number, 4);
    assert_eq!(world.get::<Walker>(w).expect("alive").tile, [1, 2]);
    assert!(world.get::<Walker>(w).expect("alive").arrived);

    // 2. Deep 5x5 solid block: walker at center [5, 5] with south goal [5, 9] escapes south
    // step-by-step and matches a world cloned mid-escape on every tick.
    let deep_rows = [
        "###########",
        "#.........#",
        "#.........#",
        "#..#####..#",
        "#..#####..#",
        "#..#####..#",
        "#..#####..#",
        "#..#####..#",
        "#.........#",
        "#.........#",
        "###########",
    ];
    let (mut world, g) = self::grid(&deep_rows);
    let trapped = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 128,
            goal: Some([5, 9]),
            ..Walker::on(Some(g), [5, 5])
        },
    ));
    let mut number = 0;
    // Tick 1: starts stepping south (dir = 2) onto blocked [5, 6], progress = 128.
    tick(&mut world, &mut number, 1);
    let mid = world.get::<Walker>(trapped).expect("alive");
    assert_eq!(mid.tile, [5, 5]);
    assert_eq!(mid.moving, Some(2), "BFS chose south toward goal [5, 9]");
    assert!(mid.path.is_empty(), "path stays empty during deep escape");

    // Clone right in the middle of the blocked-to-blocked escape step!
    let mut cloned = world.clone();
    let mut cloned_number = number;
    for _ in 0..20 {
        tick(&mut world, &mut number, 1);
        tick(&mut cloned, &mut cloned_number, 1);
        assert_eq!(
            world.hash(),
            cloned.hash(),
            "mid-escape clone parity at tick {number}"
        );
    }
    let arrived = world.get::<Walker>(trapped).expect("alive");
    assert_eq!(arrived.tile, [5, 9], "escaped 5x5 block and reached goal");
    assert!(arrived.arrived);
    assert!(
        world
            .resource::<Colony>()
            .expect("colony")
            .escaping
            .is_empty(),
        "dropped from escaping once on walkable tile"
    );

    // 3. Sealed in a >256-tile solid square (19x19 = 361 solid tiles): bounded BFS stops cleanly.
    let wall_row = "#".repeat(19);
    let sealed_rows: Vec<&str> = (0..19).map(|_| wall_row.as_str()).collect();
    let (mut world, g) = self::grid(&sealed_rows);
    let entombed = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 128,
            goal: Some([0, 0]),
            ..Walker::on(Some(g), [9, 9])
        },
    ));
    let mut number = 0;
    tick(&mut world, &mut number, 4);
    let left = world.get::<Walker>(entombed).expect("alive");
    assert_eq!((left.tile, left.moving), ([9, 9], None));
}

/// `PathGrid`'s rebuild hook charges solid footprints against the load `Budget`, skipping only
/// root tile worlds that 2D physics (`TileWorld + RigidBody2D + Transform` at root) already charges.
#[test]
fn path_grid_rebuild_charges_footprint_budget_unless_physics_charges_it() {
    use crate::ecs::Budget;
    use crate::{Component, RigidBody2D};

    let rebuild = PathGrid::hooks()
        .expect("PathGrid hooks")
        .rebuild
        .expect("rebuild hook");

    let add_fp = |world: &mut World, grid: Entity| {
        let fp = world.spawn((
            Transform::from_translation(crate::TileWorld::middle([2, 2]).extend(0.0)),
            crate::Footprint {
                columns: 4,
                rows: 4,
                solid: true,
            },
        ));
        world.set_parent(fp, Some(grid)).expect("alive");
    };

    // 1. TileMap + PathGrid with solid footprint: charges budget and rejects tiny budget.
    let (mut map_world, map_grid) = grid(&ROOMS);
    add_fp(&mut map_world, map_grid);
    let tiny = Budget::new(10);
    assert!(
        rebuild(&mut map_world, &tiny, None).is_err(),
        "TileMap PathGrid charges footprint bytes"
    );
    assert!(rebuild(&mut map_world, &Budget::new(1 << 20), None).is_ok());

    // 2. TileWorld + PathGrid without RigidBody2D: charges budget.
    let (mut tw_world, tw_grid) = tile_world(&ROOMS);
    add_fp(&mut tw_world, tw_grid);
    assert!(
        rebuild(&mut tw_world, &Budget::new(10), None).is_err(),
        "TileWorld without RigidBody2D charges footprint bytes"
    );

    // 3. Root TileWorld + PathGrid + RigidBody2D + Transform: skipped (physics charges it).
    tw_world
        .insert(tw_grid, RigidBody2D::default())
        .expect("alive");
    assert!(
        rebuild(&mut tw_world, &Budget::new(0), None).is_ok(),
        "root TileWorld with RigidBody2D skipped because 2D physics charges it"
    );

    // 4. Child TileWorld + PathGrid + RigidBody2D + Transform (non-root): NOT skipped.
    let parent = tw_world.spawn(Transform::IDENTITY);
    tw_world.set_parent(tw_grid, Some(parent)).expect("alive");
    assert!(
        rebuild(&mut tw_world, &Budget::new(10), None).is_err(),
        "child TileWorld with RigidBody2D is not charged by physics, so colony charges it"
    );
}

/// Untrusted root `(TileWorld, PathGrid, RigidBody2D, Transform)` entities that 2D physics skips
/// linking or streaming (zero scale, non-finite transform/body/colliders) are still charged by
/// `PathGrid`'s rebuild hook and refused with `snapshot.too_large` under a tight `Budget`.
#[test]
fn path_grid_rebuild_charges_when_physics_skips_body_or_streaming() {
    use crate::ecs::Budget;
    use crate::{BoxCollider2D, CircleCollider2D, Component, RigidBody2D};
    use gg_core::math::Vec3;

    let rebuild = PathGrid::hooks()
        .expect("PathGrid hooks")
        .rebuild
        .expect("rebuild hook");

    let make_case = || {
        let (mut world, grid) = tile_world(&ROOMS);
        world.insert(grid, RigidBody2D::default()).expect("alive");
        let huge_fp = world.spawn((
            Transform::from_translation(crate::TileWorld::middle([2, 2]).extend(0.0)),
            crate::Footprint {
                columns: 64,
                rows: 64,
                solid: true,
            },
        ));
        world.set_parent(huge_fp, Some(grid)).expect("alive");
        (world, grid)
    };

    let assert_refused = |world: &mut World, label: &str| {
        let err = rebuild(world, &Budget::new(1024), None)
            .expect_err(&format!("{label} must be charged and refused"));
        assert_eq!(
            err.code(),
            gg_world::codes::SNAPSHOT_TOO_LARGE,
            "{label}: {err}"
        );
    };

    // Zero scale (`Vec3::ZERO`) is skipped by `world_tiles::stream_with`.
    let (mut world, grid) = make_case();
    world.get_mut::<Transform>(grid).expect("transform").scale = Vec3::ZERO;
    assert_refused(&mut world, "zero scale");

    // Zero on a single XY axis (`side == 0.0`) is also skipped by `world_tiles::stream_with`.
    let (mut world, grid) = make_case();
    world.get_mut::<Transform>(grid).expect("transform").scale = Vec3::new(0.0, 1.0, 1.0);
    assert_refused(&mut world, "zero X scale");

    // Non-finite Transform is refused by `physics::dim2::take_in`.
    let (mut world, grid) = make_case();
    world
        .get_mut::<Transform>(grid)
        .expect("transform")
        .translation
        .x = f64::NAN;
    assert_refused(&mut world, "non-finite Transform");

    // Non-finite RigidBody2D is refused by `physics::dim2::take_in`.
    let (mut world, grid) = make_case();
    world.get_mut::<RigidBody2D>(grid).expect("body").velocity.x = f32::INFINITY;
    assert_refused(&mut world, "non-finite RigidBody2D");

    // Non-finite BoxCollider2D is refused by `physics::dim2::take_in`.
    let (mut world, grid) = make_case();
    world
        .insert(
            grid,
            BoxCollider2D {
                density: f32::NAN,
                ..BoxCollider2D::default()
            },
        )
        .expect("alive");
    assert_refused(&mut world, "non-finite BoxCollider2D");

    // Non-finite CircleCollider2D is refused by `physics::dim2::take_in`.
    let (mut world, grid) = make_case();
    world
        .insert(
            grid,
            CircleCollider2D {
                radius: f32::NAN,
                ..CircleCollider2D::default()
            },
        )
        .expect("alive");
    assert_refused(&mut world, "non-finite CircleCollider2D");

    // Valid finite root entity with positive XY scale is charged by physics, so colony skips it.
    let (mut world, grid) = make_case();
    world.insert(grid, BoxCollider2D::default()).expect("alive");
    world
        .insert(grid, CircleCollider2D::default())
        .expect("alive");
    assert!(
        rebuild(&mut world, &Budget::new(0), None).is_ok(),
        "valid root TileWorld + RigidBody2D + finite colliders skipped for physics to charge"
    );
}

/// When a lower-ID worker contests a haul on the same tick its higher-ID claimant emits
/// `Ask::LetGo`, the source stock's `reserved` transfers or releases cleanly without double
/// reservation so sibling hauls stay claimable in `Colony::pick` on that same tick.
#[test]
fn contest_against_same_tick_let_go_does_not_double_reserve() {
    let make_worker = |world: &mut World, g: Entity, at| {
        world.spawn((Transform::IDENTITY, Walker::on(Some(g), at), Worker::of(1)))
    };

    // Case 1: unpicked lower-ID W1 contests unpicked higher-ID W2 on the tick W2 lets go (stuck).
    let (mut world, g) = grid(&ROOMS);
    let mut pair = [
        make_worker(&mut world, g, [1, 1]),
        make_worker(&mut world, g, [2, 1]),
    ];
    pair.sort_by_key(|&w| world.id(w).expect("alive"));
    let [w1, w2] = pair;
    let w3 = make_worker(&mut world, g, [6, 1]);
    let s = stock(&mut world, g, [3, 2], 1, 6);
    let d1 = stock(&mut world, g, [7, 2], 1, 0);
    let d2 = stock(&mut world, g, [7, 3], 1, 0);
    let j1 = haul(&mut world, [(s, [3, 2]), (d1, [7, 2])], 3);
    let j2 = haul(&mut world, [(s, [3, 2]), (d2, [7, 3])], 3);
    world.get_mut::<Job>(j1).expect("j1").claimant = Some(w2);
    world.get_mut::<Worker>(w2).expect("w2").job = Some(j1);
    {
        let wk2 = world.get_mut::<Walker>(w2).expect("wk2");
        (
            wk2.goal,
            wk2.touch,
            wk2.planned,
            wk2.planned_touch,
            wk2.stuck,
        ) = (Some([3, 2]), true, Some([3, 2]), true, true);
    }
    world.get_mut::<Worker>(w1).expect("w1").job = Some(j1);

    let mut cloned = world.clone();
    let (mut n, mut cn) = (0, 0);
    tick(&mut world, &mut n, 1);
    tick(&mut cloned, &mut cn, 1);
    assert_eq!(
        world.hash(),
        cloned.hash(),
        "same-tick contest/let-go parity"
    );
    assert_eq!(world.get::<Job>(j1).expect("j1").claimant, Some(w1));
    assert_eq!(world.get::<Worker>(w1).expect("w1").job, Some(j1));
    assert_eq!(world.get::<Worker>(w2).expect("w2").job, None);
    assert_eq!(
        world.get::<Job>(j2).expect("j2").claimant,
        Some(w3),
        "idle worker w3 must not be blocked by double reservation on the same tick"
    );
    assert_eq!(
        world.get::<Stock>(s).expect("s").reserved,
        6,
        "exact reservation: 3 for w1 on j1 + 3 for w3 on j2"
    );
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);

    // Case 2: carrying lower-ID W1 contests unpicked higher-ID W2 on the tick W2 lets go -> W2's
    // reservation is released so idle W3 claims j2 from a 3-item stock on the same tick.
    let (mut world, g) = grid(&ROOMS);
    let mut pair = [
        make_worker(&mut world, g, [1, 1]),
        make_worker(&mut world, g, [2, 1]),
    ];
    pair.sort_by_key(|&w| world.id(w).expect("alive"));
    let [w1, w2] = pair;
    let w3 = make_worker(&mut world, g, [6, 1]);
    let s = stock(&mut world, g, [3, 2], 1, 3);
    let d1 = stock(&mut world, g, [7, 2], 1, 0);
    let d2 = stock(&mut world, g, [7, 3], 1, 0);
    let j1 = haul(&mut world, [(s, [3, 2]), (d1, [7, 2])], 3);
    let j2 = haul(&mut world, [(s, [3, 2]), (d2, [7, 3])], 3);
    world.get_mut::<Job>(j1).expect("j1").claimant = Some(w2);
    world.get_mut::<Worker>(w2).expect("w2").job = Some(j1);
    {
        let wk2 = world.get_mut::<Walker>(w2).expect("wk2");
        (
            wk2.goal,
            wk2.touch,
            wk2.planned,
            wk2.planned_touch,
            wk2.stuck,
        ) = (Some([3, 2]), true, Some([3, 2]), true, true);
    }
    {
        let wrk1 = world.get_mut::<Worker>(w1).expect("w1");
        (wrk1.job, wrk1.load, wrk1.load_kind) = (Some(j1), 3, 1);
    }

    let mut n = 0;
    tick(&mut world, &mut n, 1);
    assert_eq!(world.get::<Job>(j1).expect("j1").claimant, Some(w1));
    assert_eq!(
        world.get::<Job>(j2).expect("j2").claimant,
        Some(w3),
        "releasing W2's reservation opened j2 on the exact same tick"
    );
    assert_eq!(world.get::<Stock>(s).expect("s").reserved, 3);
    world
        .resource::<Colony>()
        .expect("colony")
        .board
        .assert_open_counts(&world, g);
}

/// A walker performing multi-step BFS escape out of a 3x3 thick wall never sets `walker.stuck` on
/// intermediate blocked hops and consumes 0 path search budget while escaping.
#[test]
fn multi_step_bfs_escape_never_marks_stuck_or_spends_search_budget() {
    let thick_wall = [
        "#########",
        "#.......#",
        "#..###..#",
        "#..###..#",
        "#..###..#",
        "#.......#",
        "#.......#",
        "#########",
    ];
    for speed in [256u32, 128u32] {
        let (mut world, g) = grid(&thick_wall);
        world.get_mut::<PathGrid>(g).expect("grid").searches = 1;
        let trapped = world.spawn((
            Transform::IDENTITY,
            Walker {
                speed,
                goal: Some([4, 6]),
                ..Walker::on(Some(g), [4, 3])
            },
        ));
        let mut number = 0;
        let mut cloned: Option<(World, u64)> = None;
        let mut saw_intermediate_blocked = false;
        for _ in 0..24 {
            tick(&mut world, &mut number, 1);
            if let Some((ref mut c, ref mut cn)) = cloned {
                tick(c, cn, 1);
                assert_eq!(
                    world.hash(),
                    c.hash(),
                    "speed {speed} tick {number} clone parity"
                );
            }
            let w = world.get::<Walker>(trapped).expect("alive");
            let in_wall = (3..=5).contains(&w.tile[0]) && (2..=4).contains(&w.tile[1]);
            assert!(
                !w.stuck,
                "speed {speed} tick {number}: never stuck while escaping"
            );
            if in_wall && w.tile != [4, 3] {
                saw_intermediate_blocked = true;
                if cloned.is_none() {
                    cloned = Some((world.clone(), number));
                }
            }
            if in_wall && w.moving.is_none() {
                assert_eq!(
                    world.resource::<Colony>().expect("colony").counts.searched,
                    0,
                    "speed {speed} tick {number}: 0 searches spent while still on blocked tile"
                );
            }
            if w.arrived {
                break;
            }
        }
        assert!(
            saw_intermediate_blocked,
            "speed {speed}: traversed intermediate blocked tile"
        );
        let done = world.get::<Walker>(trapped).expect("alive");
        assert!(
            done.arrived && done.tile == [4, 6],
            "speed {speed}: {done:?}"
        );
    }

    // With `searches == 1`, an escaping walker finishing a blocked hop does not steal the search
    // budget from a real open-ground walker requesting a path on the same tick.
    let (mut world, g) = grid(&thick_wall);
    world.get_mut::<PathGrid>(g).expect("grid").searches = 1;
    let escaping = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 256,
            goal: Some([4, 6]),
            ..Walker::on(Some(g), [4, 3])
        },
    ));
    let open_walker = world.spawn((
        Transform::IDENTITY,
        Walker {
            speed: 0,
            goal: Some([7, 6]),
            ..Walker::on(Some(g), [1, 1])
        },
    ));
    let mut number = 0;
    tick(&mut world, &mut number, 1);
    let esc = world.get::<Walker>(escaping).expect("alive");
    assert_eq!(esc.tile, [4, 4], "landed on intermediate blocked tile");
    assert!(!esc.stuck, "escaping walker not marked stuck");
    let open = world.get::<Walker>(open_walker).expect("alive");
    assert!(
        !open.path.is_empty(),
        "open walker got its path despite searches == 1"
    );
    let counts = world.resource::<Colony>().expect("colony").counts;
    assert_eq!(counts.searched, 1, "only the open walker ran a search");
    assert_eq!(counts.waited, 0, "escaping walker consumed zero budget");
}
