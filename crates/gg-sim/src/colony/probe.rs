//! The flagship's colony probe: what colonists cost on a large grid of rooms.
//!
//! Run it in release, where its numbers mean something:
//!
//! ```sh
//! cargo test --release -p gg-sim --lib colony_probe -- --ignored --nocapture
//! ```
//!
//! A tile map of 2,048 by 2,048 tiles is cut into rooms of 15 by 15 with a door in each wall. A
//! fifth of the rooms hold strips of rock. Colonists haul between floor tiles, mine rock, and eat
//! and sleep at tables and beds as their needs fall low. A done haul or mine is replaced by
//! another; a mine digs its rock, and the rock dug longest ago is filled back. One door shuts or
//! opens each tick. The probe reports, for 1,000 and 10,000 colonists:
//!
//! - path searches served a tick, against the grid's budget, and walkers left waiting;
//! - a chunk's regions made again after a dig;
//! - a colony tick on one thread and on every core, against the flagship's 8 ms, mean and most;
//! - the world's hash after a tick, and afresh;
//! - that one thread and every core reach the same hash.

use std::collections::VecDeque;
use std::time::Instant;

use super::*;
use crate::tile_gen::mix;
use crate::{Tile, jobs};

/// The map's side, in tiles.
const SIDE_TILES: u32 = 2048;
/// A room's pitch: 15 tiles inside, and a wall.
const ROOM: u32 = 16;
/// Ticks before measuring, and measured.
const WARM_UP: u64 = 600;
const MEASURED: u64 = 256;

/// Job kinds.
const HAUL: u32 = 0;
const MINE: u32 = 1;
const EAT: u32 = 2;
const SLEEP: u32 = 3;

fn is_rocky(column: u32, row: u32) -> bool {
    let (x, y) = (column / ROOM, row / ROOM);
    (x * 7 + y * 3) % 5 == 0
}

/// The map's character at a column and row.
fn tile_at(column: u32, row: u32) -> char {
    let (x, y) = (column % ROOM, row % ROOM);
    match (x, y) {
        (0, 8) | (8, 0) => '+',
        (0, _) | (_, 0) => '#',
        _ if is_rocky(column, row) && x % 3 == 2 && (2..14).contains(&y) => '%',
        _ => '.',
    }
}

fn map() -> TileMap {
    let tiles = (0..SIDE_TILES)
        .map(|row| (0..SIDE_TILES).map(|column| tile_at(column, row)).collect())
        .collect();
    TileMap {
        tiles,
        legend: vec![Tile::new('#', 0).solid(), Tile::new('%', 1).solid()].into(),
        ..TileMap::default()
    }
}

/// The `n`th pick of `salt`'s sequence: a tile, uniform over the map.
fn spot(salt: u64, n: u64) -> [u32; 2] {
    let bits = mix(mix(salt) ^ n);
    let side = u64::from(SIDE_TILES);
    [(bits % side) as u32, ((bits >> 32) % side) as u32]
}

/// The `n`th floor tile of `salt`'s sequence, or rock tile with `rock`.
fn find(salt: u64, n: &mut u64, rock: bool) -> [i64; 2] {
    loop {
        *n += 1;
        let [x, y] = spot(salt, *n);
        let wanted = if rock { '%' } else { '.' };
        if tile_at(x, y) == wanted {
            return [i64::from(x), i64::from(y)];
        }
    }
}

struct Run {
    world: World,
    grid: Entity,
    next: u64,
    /// Rock dug, oldest first, filled back once 64 are open.
    dug: VecDeque<[i64; 2]>,
    tick: u64,
    door: u64,
    done: Vec<(Entity, u32, [i64; 2])>,
}

fn job(grid: Entity, kind: u32, at: [i64; 2]) -> Job {
    Job {
        grid: Some(grid),
        kind,
        priority: 0,
        at,
        touch: kind == MINE,
        work: [32, 64, 32, 128][kind as usize],
        repeat: kind >= EAT,
        ..Job::default()
    }
}

impl Run {
    fn new(colonists: u64) -> Self {
        let mut world = World::seeded(7);
        world.register::<Transform>().expect("registered");
        world.register::<TileMap>().expect("registered");
        world.register::<PathGrid>().expect("registered");
        world.register::<Walker>().expect("registered");
        world.register::<Job>().expect("registered");
        world.register::<Worker>().expect("registered");
        world.register::<Needs>().expect("registered");
        let grid = PathGrid {
            doors: "+".into(),
            searches: 64,
            picks: 256,
            ..PathGrid::default()
        };
        let grid = world.spawn((Transform::IDENTITY, map(), grid));
        let mut next = 0;
        for n in 0..colonists {
            let at = find(1, &mut next, false);
            let need = |name: &str, low, job, salt| Need {
                name: name.into(),
                level: 400 + (mix(n ^ salt) % 600) as u32,
                low,
                job,
                ..Need::default()
            };
            let needs = Needs {
                needs: vec![need("hunger", 300, EAT, 11), need("rest", 200, SLEEP, 12)],
            };
            let walker = Walker {
                speed: 64,
                ..Walker::on(Some(grid), at)
            };
            world.spawn((
                Transform::IDENTITY,
                walker,
                Worker::of(1 << HAUL | 1 << MINE),
                needs,
            ));
        }
        for n in 0..colonists {
            let kind = [HAUL, MINE][n as usize % 2];
            let at = find(2, &mut next, kind == MINE);
            world.spawn(job(grid, kind, at));
        }
        // A table and a bed for each fourth room.
        for y in (0..SIDE_TILES / ROOM).step_by(2) {
            for x in (0..SIDE_TILES / ROOM).step_by(2) {
                let [left, top] = [i64::from(x * ROOM), i64::from(y * ROOM)];
                world.spawn(job(grid, EAT, [left + 1, top + 1]));
                world.spawn(job(grid, SLEEP, [left + 14, top + 14]));
            }
        }
        Self {
            world,
            grid,
            next,
            dug: VecDeque::new(),
            tick: 0,
            door: 0,
            done: Vec::new(),
        }
    }

    /// The game's tick around the colony's: done hauls and mines replaced, rock dug and filled
    /// back, a door shut or opened. Returns the colony's step's time in milliseconds.
    fn tick(&mut self) -> f64 {
        let start = Instant::now();
        step_colony(&mut self.world, Tick { number: self.tick });
        let took = start.elapsed().as_secs_f64() * 1_000.0;
        self.tick += 1;
        self.done.clear();
        for (entity, job) in self.world.query::<(Entity, &Job)>() {
            if job.done {
                self.done.push((entity, job.kind, job.at));
            }
        }
        let map = self.world.get_mut::<TileMap>(self.grid).expect("a map");
        for &(_, kind, [x, y]) in &self.done {
            if kind == MINE {
                map.set(x as u32, y as u32, '.');
                self.dug.push_back([x, y]);
            }
        }
        while self.dug.len() > 64 {
            let [x, y] = self.dug.pop_front().expect("more than 64");
            map.set(x as u32, y as u32, '%');
        }
        // Every 16th door in turn, shut one tick, open the next.
        let [x, y] = spot(3, self.door / 2);
        let [x, y] = [x / ROOM * ROOM, y / ROOM * ROOM + 8];
        map.set(
            x,
            y,
            if self.door.is_multiple_of(2) {
                '#'
            } else {
                '+'
            },
        );
        self.door += 1;
        for index in 0..self.done.len() {
            let (entity, kind, _) = self.done[index];
            self.world.despawn(entity).expect("a job");
            let at = find(2, &mut self.next, kind == MINE);
            self.world.spawn(job(self.grid, kind, at));
        }
        took
    }

    fn counts(&self) -> Counts {
        self.world.resource::<Colony>().expect("a colony").counts
    }
}

/// A chunk's regions made again, in milliseconds: the mean of 100.
fn remake(run: &mut Run) -> f64 {
    let grid = run.grid;
    let world = &mut run.world;
    world
        .resource_scope(|world, colony: &mut Colony| {
            let state = &mut colony.grids[0];
            let source = Source::of(world, grid, Some(state.width), state.footprints.clone())
                .expect("a grid");
            // A rocky room's chunk, holding several regions.
            let key = [0, 0];
            state.regions.made(key, &source);
            let start = Instant::now();
            for _ in 0..100 {
                state.regions.remake(key, &source);
            }
            start.elapsed().as_secs_f64() * 1_000.0 / 100.0
        })
        .expect("a colony")
}

#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn colony_probe() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!(
        "{cores} cores; a {SIDE_TILES} by {SIDE_TILES} map; {WARM_UP} ticks warm, {MEASURED} \
         measured; times in ms"
    );
    println!(
        "{:>9} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
        "colonists",
        "budget",
        "served",
        "waiting",
        "found%",
        "jobs",
        "chunk",
        "1 mean",
        "1 most",
        "N mean",
        "N most",
        "hash",
        "afresh",
        "kept MB"
    );
    for colonists in [1_000, 10_000] {
        let mut runs = [Run::new(colonists), Run::new(colonists)];
        let mut times = [Vec::new(), Vec::new()];
        for (threads, (run, times)) in [1, cores].into_iter().zip(runs.iter_mut().zip(&mut times)) {
            jobs::on_threads(threads, || {
                for _ in 0..WARM_UP {
                    run.tick();
                }
                for _ in 0..MEASURED {
                    times.push(run.tick());
                }
            });
        }
        let [one, all] = &mut runs;
        assert_eq!(
            one.world.hash(),
            all.world.hash(),
            "one thread and every core alike"
        );
        let before = all.counts();
        let mut hash = 0.0;
        jobs::on_threads(cores, || {
            for _ in 0..MEASURED {
                all.tick();
                let start = Instant::now();
                std::hint::black_box(all.world.hash());
                hash += start.elapsed().as_secs_f64() * 1_000.0;
            }
        });
        // The hash after the colony's step alone, the map unchanged.
        let mut colony_hash = 0.0;
        jobs::on_threads(cores, || {
            for _ in 0..16 {
                step_colony(&mut all.world, Tick { number: all.tick });
                all.tick += 1;
                let start = Instant::now();
                std::hint::black_box(all.world.hash());
                colony_hash += start.elapsed().as_secs_f64() * 1_000.0 / 16.0;
            }
        });
        let afresh = jobs::on_threads(cores, || {
            let start = Instant::now();
            std::hint::black_box(all.world.hash_afresh(None));
            start.elapsed().as_secs_f64() * 1_000.0
        });
        let after = all.counts();
        let ticks = MEASURED as f64;
        let served = (after.searched - before.searched) as f64 / ticks;
        let waiting = (after.waited - before.waited) as f64 / ticks;
        let found = 100.0 * (after.found - before.found) as f64
            / (after.searched - before.searched).max(1) as f64;
        let jobs_done = (after.done - before.done) as f64 / ticks;
        let chunk = remake(all);
        let mean = |times: &[f64]| times.iter().sum::<f64>() / times.len() as f64;
        let most = |times: &[f64]| times.iter().copied().fold(0.0, f64::max);
        let kept = all.world.resource::<Colony>().expect("a colony").bytes() as f64 / 1e6;
        let budget = all
            .world
            .get::<PathGrid>(all.grid)
            .expect("a grid")
            .searches;
        println!(
            "{colonists:>9} {budget:>7} {served:>7.1} {waiting:>7.1} {found:>7.1} \
             {jobs_done:>7.2} {chunk:>7.3} {:>7.2} {:>7.2} {:>7.2} {:>7.2} {:>7.3} {afresh:>7.2} \
             {kept:>7.1}",
            mean(&times[0]),
            most(&times[0]),
            mean(&times[1]),
            most(&times[1]),
            hash / ticks,
        );
        let colony = all.world.resource::<Colony>().expect("a colony");
        let regions = &colony.grids[0].regions;
        let searched = colony.counts.searched.max(1) as f64;
        let tiles = colony.lows.iter().map(|low| low.closed).sum::<u64>() as f64;
        println!(
            "{:>9} a search closes {:.0} regions and {:.0} tiles; the hash after the colony's step \
             alone {colony_hash:.3}; {} chunks of regions kept, {} made",
            "",
            colony.high.closed as f64 / searched,
            tiles / searched,
            regions.len(),
            regions.made,
        );
    }
}
