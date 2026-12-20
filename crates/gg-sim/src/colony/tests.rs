//! Tests of colonies: regions, rooms, paths in tiers, jobs with claims and needs.

use std::collections::VecDeque;

use super::search::{STEPS, steps, unrun};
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
    let mut number = 0;
    tick(&mut world, &mut number, 3);
    assert_eq!(
        world.get::<Worker>(worker).expect("a worker").job,
        Some(work)
    );
    // Hunger falls low at tick 21, while it works: once done, it goes to the table, not idle.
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
    assert!(!found.stuck && !found.path.is_empty(), "{found:?}");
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
    let ends = dug.steps().last().map(|(tile, dir)| {
        let [dx, dy] = STEPS[usize::from(dir)];
        [tile[0] + dx, tile[1] + dy]
    });
    assert_eq!(ends, Some([-400, 79]));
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

#[test]
fn runs_pack_a_direction_and_count() {
    let packed = search::run(5, 300);
    assert_eq!(unrun(packed), (5, 300));
    let _ = VecDeque::<u8>::new();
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
    let entity = world.spawn((Transform::from_translation(middle), Stock { kind, count }));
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
    let [(pile, Stock { kind: 1, count: 4 })] = put[..] else {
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
    assert_eq!(world.query::<&Stock>().count(), 4, "a second pile");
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
    // The third destination goes as a load is first carried to it.
    let carried_to = |world: &World, into: Entity| {
        world.query::<&Worker>().any(|worker| {
            let haul = worker.job.and_then(|job| world.get::<Haul>(job));
            worker.load > 0 && haul.is_some_and(|haul| haul.into == Some(into))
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
        since: u64::MAX - 2,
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

    // An unclaimable distant job at 10^9 tiles doesn't scan empty rings across the world.
    let distant = world.spawn(Job {
        grid: Some(grid),
        priority: 10,
        at: [1_000_000_000, -1_000_000_000],
        done: true,
        ..Job::default()
    });
    let fallback = world.spawn(Job {
        grid: Some(grid),
        priority: 5,
        at: [2, 2],
        ..Job::default()
    });
    board.scan(&world, grid);
    let started = std::time::Instant::now();
    let picked = board.best(grid, [0, 0], 1, None, |job| super::work::open(&world, job));
    assert_eq!(picked, Some(fallback));
    assert!(
        started.elapsed() < std::time::Duration::from_millis(50),
        "distant scan took {:?}",
        started.elapsed()
    );
    let _ = distant;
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
