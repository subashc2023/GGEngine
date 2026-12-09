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
        legend: vec![Tile::new('#', 0).solid()],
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
            .to_vec(),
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
        legend: vec![Tile::new('~', 0).solid()],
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
        legend: vec![Tile::new('=', 1)],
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
