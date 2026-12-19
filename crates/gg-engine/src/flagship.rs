//! The flagship's whole: one world holding all of Phase 23 at once, as a colony and factory game
//! ticks it, measured against the flagship's target.
//!
//! Run the probe in release, where its numbers mean something:
//!
//! ```sh
//! cargo test --release -p gg-engine --lib flagship_probe -- --ignored --nocapture
//! ```
//!
//! The world, at [`Scale::FULL`]:
//!
//! - **Factory.** 100,000 [`Machine`]s in loops of 20, crafting a mod's data recipes: smelters
//!   turn ore into plates, and recyclers plates into ore. Each takes from its own [`Belt`]'s front
//!   and puts on the next machine's line, so a loop's items go round. 10 items a line make
//!   1,000,000 items. Each loop's machines and a generator are one power network. Machines start
//!   on ticks of their own within the first second, as machines built over time craft out of step.
//! - **Colony.** 10,000 colonists haul, mine, eat and sleep on a [`PathGrid`] over a [`TileWorld`]
//!   whose generator makes the ground, and whose edits are 2,048 by 2,048 tiles of rooms. Done
//!   hauls and mines are posted again elsewhere, mined rock grows back after 600 ticks, and a door
//!   shuts or opens each tick.
//! - **Exploring.** A [`StreamingSource`] flies along the ground at 1,000 units a second, so the
//!   tile world makes and drops chunks.
//!
//! Each tick is the game's: sleepers due wake, machines craft, lines move, networks solve, the
//! colony steps, the game reacts to done jobs, chunks stream, and the world's hash is taken as
//! lockstep takes it. The probe reports each phase's and the whole tick's mean, 99th percentile
//! and worst on one thread and on every core, then what a lockstep joiner receives, and the
//! world's memory. `flagship_copy_probe` measures what keeping a second copy of the world current
//! each tick costs, as a tick thread would.
//!
//! [`Scale::SMALL`] is the same world at a hundredth, for tests. [`frames`] measures what a frame
//! of it costs, drawn on the GPU.

mod frames;

use std::time::Instant;

use gg_core::math::DVec3;

use crate::grant::Grant;
use crate::tile_gen::mix;
use crate::{
    Asleep, Belt, Colony, Component, Context, Entity, EntityId, GameMod, Job, Machine, Mods, Need,
    Needs, PathGrid, Power, PowerNetwork, StreamingSource, Tick, Tile, TileGen, TileWorld,
    Transform, Walker, Worker, World, WorldInput, jobs, step_belts, step_colony, step_machines,
    step_networks, wake_due,
};

/// How big the whole is.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Scale {
    /// Loops of 20 machines and their lines.
    pub(crate) loops: u32,
    /// Colonists, and hauls and mines posted.
    pub(crate) colonists: u64,
    /// The rooms' side, in tiles: a multiple of [`ROOM`].
    pub(crate) side: u32,
}

impl Scale {
    /// The flagship's target: 100,000 machines, 1,000,000 items and 10,000 colonists.
    pub(crate) const FULL: Self = Self {
        loops: 5_000,
        colonists: 10_000,
        side: 2_048,
    };

    /// A hundredth of it, for tests.
    pub(crate) const SMALL: Self = Self {
        loops: 50,
        colonists: 100,
        side: 256,
    };
}

/// Machines and lines a loop.
const LOOP: u32 = 20;
/// Items a line holds as the world starts.
const ON_A_LINE: u32 = 10;
/// A room's pitch: 15 tiles inside, and a wall.
const ROOM: u32 = 16;
/// The row of the ground's surface, below the rooms.
const SURFACE: u32 = 10_000;
/// Ticks mined rock takes to grow back.
const REGROWS: u64 = 600;
/// The explorer's speed, in units a tick.
const EXPLORING: f64 = 1_000.0 / 60.0;

/// Job kinds.
const HAUL: u32 = 0;
const MINE: u32 = 1;
const EAT: u32 = 2;
const SLEEP: u32 = 3;

/// The game's own mod: ore and plates, and machines that turn each into the other.
const DATA: &str = "data.extend({\n\
    {type = \"item\", name = \"ore\", color = vector.create(0.6, 0.4, 0.3)},\n\
    {type = \"item\", name = \"plate\", color = vector.create(0.8, 0.8, 0.9)},\n\
    {type = \"recipe\", name = \"plate\", time = 1, inputs = {ore = 1}, outputs = {plate = 1}},\n\
    {type = \"recipe\", name = \"ore\", time = 1, inputs = {plate = 1}, outputs = {ore = 1}},\n\
    {type = \"machine\", name = \"smelter\", power = 90, recipes = {\"plate\"}},\n\
    {type = \"machine\", name = \"recycler\", power = 90, recipes = {\"ore\"}},\n\
})\n";

/// Rock mined at `at`, which grows back at tick `back`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Dug {
    pub(crate) at: [i64; 2],
    pub(crate) back: u64,
}

/// Registers the whole's types, which must come before its mod loads.
pub(crate) fn register(world: &mut World) {
    let registered = [
        world.register_all::<(Transform, TileWorld, TileGen, PathGrid, Walker, Job, Worker)>(),
        world.register_all::<(Needs, Machine, Belt, Asleep, Power, PowerNetwork)>(),
        world.register_all::<(StreamingSource, Dug)>(),
    ];
    for registered in registered {
        registered.expect("registered");
    }
}

/// Loads the game's own mod into `cx`, for the game `cx` runs, its data the machines' recipes.
pub(crate) fn load_mod(cx: &mut Context) -> Mods {
    let manifest = format!(
        "(name: \"flagship\", version: \"1.0.0\", game: {:?}, \
         capabilities: [\"read:Machine\"], data: [\"data.luau\"])",
        cx.script.mods.game
    );
    let own = GameMod {
        manifest: &manifest,
        files: &[("data.luau", DATA)],
    };
    let mods = Mods::load_with(cx, Grant::all(), &[own]);
    assert_eq!(mods.data().len(), 6, "the game's own mod loaded");
    mods
}

/// The map's character at a column and row of the rooms, as the colony probe's: walls, a door in
/// each, strips of rock in a fifth of the rooms, and floor.
fn tile_at(column: u32, row: u32) -> char {
    let (x, y) = (column % ROOM, row % ROOM);
    let rocky = ((column / ROOM) * 7 + (row / ROOM) * 3).is_multiple_of(5);
    match (x, y) {
        (0, 8) | (8, 0) => '+',
        (0, _) | (_, 0) => '#',
        _ if rocky && x % 3 == 2 && (2..14).contains(&y) => '%',
        _ => ' ',
    }
}

/// The first floor tile, or rock tile with `rock`, of the rooms from pick `n` of `salt` on.
fn find(side: u32, salt: u64, mut n: u64, rock: bool) -> [i64; 2] {
    let wanted = if rock { '%' } else { ' ' };
    loop {
        n += 1;
        let bits = mix(mix(salt) ^ n);
        let side = u64::from(side);
        let [x, y] = [(bits % side) as u32, ((bits >> 32) % side) as u32];
        if tile_at(x, y) == wanted {
            return [i64::from(x), i64::from(y)];
        }
    }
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

/// The ground's generator: air above row [`SURFACE`], where the rooms are.
fn generator() -> TileGen {
    TileGen {
        seed: 42,
        height: SURFACE + 2_000,
        surface: SURFACE,
        lava: 100,
        ..TileGen::default()
    }
}

/// Where the explorer is at tick `number`: along the ground, far from the rooms.
fn exploring(number: u64) -> Transform {
    let x = 100_000.0 + EXPLORING * number as f64;
    Transform::from_translation(DVec3::new(x, -f64::from(SURFACE), 0.0))
}

/// What the whole's game keeps outside the world: nothing a peer needs, only the entities its
/// ticks find faster by.
pub(crate) struct Whole {
    pub(crate) scale: Scale,
    pub(crate) grid: Entity,
    explorer: Entity,
    /// Scratch for the game's reactions, by ID.
    done: Vec<(EntityId, Entity, u32, [i64; 2])>,
    grown: Vec<(EntityId, Entity, [i64; 2])>,
}

impl Whole {
    /// Spawns the whole at `scale` into `world`, whose types [`register`] registered.
    pub(crate) fn spawn(world: &mut World, scale: Scale) -> Self {
        spawn_factory(world, scale);
        let grid = spawn_colony(world, scale);
        world.spawn((exploring(0), StreamingSource { radius: 512.0 }));
        let whole = Self::found(world, scale).expect("spawned");
        assert_eq!(whole.grid, grid, "one grid");
        whole
    }

    /// The whole of `world`, which a peer or snapshot made: its grid and explorer found.
    pub(crate) fn found(world: &World, scale: Scale) -> Option<Self> {
        let grid = world.query::<(Entity, &PathGrid)>().next()?.0;
        let explorer = world.query::<(Entity, &StreamingSource)>().next()?.0;
        Some(Self {
            scale,
            grid,
            explorer,
            done: Vec::new(),
            grown: Vec::new(),
        })
    }

    /// The game's reaction to the colony's step at tick `number`: done hauls and mines posted again
    /// elsewhere, mined rock dug and grown back, and a door shut or opened. In ID order, so every
    /// peer spawns alike.
    pub(crate) fn react(&mut self, world: &mut World, number: u64) {
        let side = self.scale.side;
        let grid = self.grid;
        self.done.clear();
        for (entity, job) in world.query::<(Entity, &Job)>() {
            if job.done {
                let id = world.id(entity).expect("alive");
                self.done.push((id, entity, job.kind, job.at));
            }
        }
        self.done.sort_unstable_by_key(|&(id, ..)| id);
        self.grown.clear();
        for (entity, dug) in world.query::<(Entity, &Dug)>() {
            if dug.back <= number {
                let id = world.id(entity).expect("alive");
                self.grown.push((id, entity, dug.at));
            }
        }
        self.grown.sort_unstable_by_key(|&(id, ..)| id);
        let made = crate::tile_world::maker(crate::tile_gen::Generator::of(world, grid));
        let tiles = world.get_mut::<TileWorld>(grid).expect("a tile world");
        for &(_, _, kind, at) in &self.done {
            if kind == MINE {
                tiles.set_made(made.as_ref(), at, ' ');
            }
        }
        for &(.., at) in &self.grown {
            tiles.set_made(made.as_ref(), at, '%');
        }
        // Every 16th door in turn, shut one tick, open the next.
        let bits = mix(mix(3) ^ (number / 2));
        let [x, y] = [
            (bits % u64::from(side)) as u32,
            ((bits >> 32) % u64::from(side)) as u32,
        ];
        let door = [i64::from(x / ROOM * ROOM), i64::from(y / ROOM * ROOM + 8)];
        let shut = if number.is_multiple_of(2) { '#' } else { '+' };
        tiles.set_made(made.as_ref(), door, shut);
        for &(_, entity, _) in &self.grown {
            world.despawn(entity).expect("alive");
        }
        for &(id, entity, kind, at) in &self.done {
            world.despawn(entity).expect("alive");
            if kind == MINE {
                world.spawn(Dug {
                    at,
                    back: number + REGROWS,
                });
            }
            let at = find(side, 2, mix(number) ^ id.get(), kind == MINE);
            world.spawn(job(grid, kind, at));
        }
        *world.get_mut::<Transform>(self.explorer).expect("alive") = exploring(number + 1);
    }

    /// One tick of the game at `number`, each phase's time in milliseconds added to `phases`.
    pub(crate) fn tick(&mut self, world: &mut World, data: &crate::Data, number: u64) -> Phases {
        world.start_tick(Tick { number });
        self.steps(world, data, number)
    }

    /// The tick's steps at `number`, for a run that has started the tick, as a layer's.
    pub(crate) fn steps(&mut self, world: &mut World, data: &crate::Data, number: u64) -> Phases {
        let tick = Tick { number };
        let mut phases = Phases::default();
        let mut timed = |phase: usize, world: &mut World, f: &mut dyn FnMut(&mut World)| {
            let start = Instant::now();
            f(world);
            phases.0[phase] = start.elapsed().as_secs_f64() * 1_000.0;
        };
        timed(SLEEP_PHASE, world, &mut |world| _ = wake_due(world, tick));
        timed(1, world, &mut |world| _ = step_machines(world, tick, data));
        timed(2, world, &mut |world| step_belts(world));
        timed(3, world, &mut |world| step_networks(world));
        timed(4, world, &mut |world| step_colony(world, tick));
        timed(5, world, &mut |world| self.react(world, number));
        timed(6, world, &mut |world| crate::tile_world::stream(world));
        timed(7, world, &mut |world| {
            _ = std::hint::black_box(world.hash())
        });
        if let Some(colony) = world.resource::<Colony>() {
            phases.1 = colony.phases.map(|seconds| seconds * 1_000.0);
        }
        phases
    }
}

/// The phases of a tick, then the colony's, in milliseconds.
#[derive(Clone, Copy, Default)]
pub(crate) struct Phases(
    pub(crate) [f64; PHASES.len()],
    pub(crate) [f64; COLONY.len()],
);

/// The colony's phases' names, in order.
const COLONY: [&str; 5] = ["c sync", "c paths", "c work", "c walk", "c search"];

const SLEEP_PHASE: usize = 0;

/// The phases' names, in order.
pub(crate) const PHASES: [&str; 8] = [
    "sleep", "machines", "belts", "networks", "colony", "game", "chunks", "hash",
];

/// Spawns the factory's loops: each a row of machines, a generator at its left, and a line under
/// each machine.
fn spawn_factory(world: &mut World, scale: Scale) {
    for at in 0..scale.loops {
        let corner = DVec3::new(
            f64::from(at % 64) * 32.0 + 1.5,
            -16_384.0 - f64::from(at / 64) * 4.0,
            0.0,
        );
        let placed =
            |x: u32, y: f64| Transform::from_translation(corner + DVec3::new(f64::from(x), y, 0.0));
        let generator = Power {
            produce: 1_500,
            reach: 1.5,
            ..Power::default()
        };
        world.spawn((Transform::from_translation(corner - DVec3::X), generator));
        let machines: Vec<Entity> = (0..LOOP)
            .map(|n| {
                let smelts = n.is_multiple_of(2);
                // Machines built over time craft out of step: each starts on a tick of its own.
                let starts = mix(u64::from(at * LOOP + n)) % 60;
                let machine = Machine {
                    kind: if smelts { "smelter" } else { "recycler" }.to_owned(),
                    recipe: if smelts { "plate" } else { "ore" }.to_owned(),
                    asleep: Some(Asleep {
                        until: Some(starts),
                    }),
                    ..Machine::default()
                };
                let power = Power {
                    reach: 1.5,
                    ..Power::default()
                };
                world.spawn((placed(n, 0.0), machine, power))
            })
            .collect();
        let lines: Vec<Entity> = (0..LOOP)
            .map(|n| {
                let mut belt = Belt {
                    length: 2_048,
                    speed: 4,
                    wakes: Some(machines[n as usize]),
                    ..Belt::default()
                };
                // What its machine takes: ore for a smelter, plates for a recycler.
                for i in 0..ON_A_LINE {
                    assert!(belt.insert(2_048 - i * 200, n % 2), "room");
                }
                world.spawn((placed(n, -2.0), belt))
            })
            .collect();
        for (n, &entity) in machines.iter().enumerate() {
            let machine = world.get_mut::<Machine>(entity).expect("alive");
            machine.input = Some(lines[n]);
            machine.output = Some(lines[(n + 1) % LOOP as usize]);
        }
    }
}

/// Spawns the colony: a tile world of rooms with its grid, colonists, and their jobs.
fn spawn_colony(world: &mut World, scale: Scale) -> Entity {
    let generator = generator();
    let legend = ['g', 'd', '#', 'o', '%'].map(|symbol| Tile::new(symbol, 0).solid());
    let mut tiles = TileWorld {
        legend: legend.into_iter().collect(),
        ..TileWorld::default()
    };
    for row in 0..scale.side {
        for column in 0..scale.side {
            let symbol = tile_at(column, row);
            if symbol != ' ' {
                tiles.set(
                    Some(&generator),
                    [i64::from(column), i64::from(row)],
                    symbol,
                );
            }
        }
    }
    let grid = PathGrid {
        doors: "+".into(),
        searches: 64,
        picks: 256,
        ..PathGrid::default()
    };
    let grid = world.spawn((Transform::IDENTITY, tiles, generator, grid));
    let side = scale.side;
    let mut next = 0;
    for n in 0..scale.colonists {
        next += 1;
        let at = find(side, 1, next * 1_000, false);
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
    for n in 0..scale.colonists {
        let kind = [HAUL, MINE][n as usize % 2];
        world.spawn(job(grid, kind, find(side, 2, n * 1_000, kind == MINE)));
    }
    // A table and a bed for each fourth room.
    for y in (0..side / ROOM).step_by(2) {
        for x in (0..side / ROOM).step_by(2) {
            let [left, top] = [i64::from(x * ROOM), i64::from(y * ROOM)];
            world.spawn(job(grid, EAT, [left + 1, top + 1]));
            world.spawn(job(grid, SLEEP, [left + 14, top + 14]));
        }
    }
    grid
}

/// A context holding the whole at `scale`, the data its machines craft by, and its game.
pub(crate) fn whole(scale: Scale, seed: u64) -> (Context, Mods, Whole) {
    let mut cx = Context::seeded(seed);
    register(cx.world_mut());
    let mods = load_mod(&mut cx);
    let whole = Whole::spawn(cx.world_mut(), scale);
    (cx, mods, whole)
}

/// Every item there is: on lines, held by machines, and in their crafts.
pub(crate) fn items(world: &World) -> u64 {
    let on_lines: u64 = world.query::<&Belt>().map(|belt| belt.len() as u64).sum();
    let in_machines: u64 = (world.query::<&Machine>())
        .map(|machine| {
            let crafting = machine.done_at.map_or(0, |_| 1 - u64::from(machine.put));
            u64::from(machine.held[0]) + crafting
        })
        .sum();
    on_lines + in_machines
}

/// Counts of the colony's work, for reports.
pub(crate) fn colony_counts(world: &World) -> crate::colony::Counts {
    world
        .resource::<Colony>()
        .map(|colony| colony.counts)
        .unwrap_or_default()
}

/// Ticks before measuring, and measured.
const WARM_UP: u64 = 600;
const MEASURED: u64 = 512;

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000.0
}

/// The mean, 99th percentile and worst of `times`.
fn spread(times: &[f64]) -> [f64; 3] {
    let mut sorted = times.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    [
        mean,
        sorted[sorted.len() * 99 / 100],
        sorted[sorted.len() - 1],
    ]
}

#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn flagship_probe() {
    let scale = match std::env::var("GG_FLAGSHIP").as_deref() {
        Ok("small") => Scale::SMALL,
        _ => Scale::FULL,
    };
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let start = Instant::now();
    let (mut one, mods, mut whole_one) = whole(scale, 7);
    let (mut all, _, mut whole_all) = whole(scale, 7);
    let data = mods.data();
    let spawned = ms(start) / 2.0;
    let entities = one.world().memory().entities;
    println!(
        "{scale:?}: {entities} entities, {} items, spawned in {spawned:.0} ms; {cores} cores; \
         {WARM_UP} ticks warm, {MEASURED} measured; times in ms",
        items(one.world())
    );
    let mut times: [Vec<Phases>; 2] = [Vec::new(), Vec::new()];
    let mut counts = [(0, 0); 2];
    let worlds = [
        (one.world_mut(), &mut whole_one),
        (all.world_mut(), &mut whole_all),
    ];
    for (threads, ((world, whole), times)) in [1, cores]
        .into_iter()
        .zip(worlds.into_iter().zip(&mut times))
    {
        jobs::on_threads(threads, || {
            for number in 0..WARM_UP {
                whole.tick(world, &data, number);
            }
            let made = |world: &World| -> u64 {
                (world.query::<&Machine>())
                    .map(|machine| u64::from(machine.made))
                    .sum()
            };
            let before = (made(world), colony_counts(world).done);
            for number in WARM_UP..WARM_UP + MEASURED {
                times.push(whole.tick(world, &data, number));
            }
            let after = (made(world), colony_counts(world).done);
            counts[usize::from(threads > 1)] = (after.0 - before.0, after.1 - before.1);
        });
    }
    assert_eq!(
        one.world().hash(),
        all.world().hash(),
        "one thread and every core alike"
    );
    let total = scale.loops * LOOP * ON_A_LINE;
    assert_eq!(items(one.world()), u64::from(total), "no item lost");
    let per_tick = |count: u64| count as f64 / MEASURED as f64;
    let colony = colony_counts(all.world());
    println!(
        "a tick: {:.0} crafts, {:.1} colony jobs done; {} searches served in all, {} found",
        per_tick(counts[1].0),
        per_tick(counts[1].1),
        colony.searched,
        colony.found
    );
    println!(
        "{:>9} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
        "phase", "1 mean", "1 p99", "1 worst", "N mean", "N p99", "N worst"
    );
    let row = |name: &str, of: &dyn Fn(&Phases) -> f64| {
        let [one, all] = [0, 1].map(|at| spread(&times[at].iter().map(of).collect::<Vec<_>>()));
        println!(
            "{name:>9} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>7.3}",
            one[0], one[1], one[2], all[0], all[1], all[2]
        );
    };
    for (at, name) in PHASES.iter().enumerate() {
        row(name, &|phases| phases.0[at]);
        if *name == "colony" {
            for (at, name) in COLONY.iter().enumerate() {
                row(name, &|phases| phases.1[at]);
            }
        }
    }
    row("tick", &|phases| phases.0.iter().sum());
    // The worst ticks on every core, by phase.
    let mut worst: Vec<(usize, &Phases)> = times[1].iter().enumerate().collect();
    worst.sort_by(|a, b| b.1.0.iter().sum::<f64>().total_cmp(&a.1.0.iter().sum()));
    for (at, phases) in worst.iter().take(4) {
        let phases = phases.0.map(|time| format!("{time:.2}"));
        println!("worst: tick {} {}", WARM_UP + *at as u64, phases.join(" "));
    }

    // What a lockstep joiner receives: the world as a snapshot file's, packed as the host sends it.
    let mut whole = whole_all;
    let world = all.world_mut();
    let mut bytes = Vec::new();
    let (saved, packed, pack) = jobs::on_threads(cores, || {
        let start = Instant::now();
        world.save_packed(&mut bytes, None, true).expect("saved");
        let saved = ms(start);
        let start = Instant::now();
        let packed = crate::net::pack_world(&bytes).expect("packed");
        (saved, packed, ms(start))
    });
    let mut joiner = Context::seeded(9);
    register(joiner.world_mut());
    let joiner_data = load_mod(&mut joiner).data();
    let joiner_world = joiner.world_mut();
    let joined = jobs::on_threads(cores, || {
        let start = Instant::now();
        let unpacked = crate::net::unpack_world(&packed, bytes.len()).expect("unpacked");
        joiner_world.load_packed(&unpacked, true).expect("loaded");
        ms(start)
    });
    assert_eq!(
        joiner_world.hash(),
        world.hash(),
        "the joiner's world alike"
    );
    let mut joining = Whole::found(joiner_world, scale).expect("the whole");
    let mut after = [Vec::new(), Vec::new()];
    jobs::on_threads(cores, || {
        for number in WARM_UP + MEASURED..WARM_UP + MEASURED + 120 {
            let host = whole.tick(world, &data, number);
            let start = Instant::now();
            joining.tick(joiner_world, &joiner_data, number);
            after[0].push(host.0.iter().sum());
            after[1].push(ms(start));
            assert_eq!(joiner_world.hash(), world.hash(), "tick {number}");
        }
    });
    println!(
        "a joiner: {:.1} MB written in {saved:.0} ms, {:.1} MB packed in {pack:.0} ms; unpacked and \
         loaded in {joined:.0} ms; its first tick {:.1} ms, then a mean of {:.2}; 120 ticks hash \
         alike",
        bytes.len() as f64 / 1e6,
        packed.len() as f64 / 1e6,
        after[1][0],
        spread(&after[1][1..])[0],
    );

    let memory = world.memory();
    println!(
        "memory: {:.1} MB for {} entities",
        memory.total() as f64 / 1e6,
        memory.entities
    );
    let [ticks, rows, hashed] = memory.table_overhead();
    println!(
        "{:>24} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>9.1}",
        "change ticks, rows, hash, slots, ids",
        ticks as f64 / 1e6,
        rows as f64 / 1e6,
        hashed as f64 / 1e6,
        memory.slots as f64 / 1e6,
        memory.ids as f64 / 1e6
    );
    println!("{:>24} {:>9} {:>9}", "component", "MB", "heap MB");
    for (name, room, heap) in memory.by_component() {
        let name = name.rsplit("::").next().unwrap_or(name);
        let [room, heap] = [room, heap].map(|bytes| bytes as f64 / 1e6);
        println!("{name:>24} {room:>9.1} {heap:>9.1}");
    }
    for (name, bytes) in &memory.resources {
        let name = name.rsplit("::").next().unwrap_or(name);
        println!("{name:>24} {:>9.1}", *bytes as f64 / 1e6);
    }
}

/// What keeping a second copy of the world current costs: a tick thread's main thread would read
/// one while the tick changes the other.
///
/// ```sh
/// cargo test --release -p gg-engine --lib flagship_copy_probe -- --ignored --nocapture
/// ```
#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn flagship_copy_probe() {
    let scale = match std::env::var("GG_FLAGSHIP").as_deref() {
        Ok("small") => Scale::SMALL,
        _ => Scale::FULL,
    };
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let (mut cx, mods, mut whole) = whole(scale, 7);
    let data = mods.data();
    let world = cx.world_mut();
    let (cloned, ticks, copies, copy) = jobs::on_threads(cores, || {
        for number in 0..WARM_UP {
            whole.tick(world, &data, number);
        }
        let start = Instant::now();
        let mut copy = world.clone();
        let cloned = ms(start);
        let (mut ticks, mut copies) = (Vec::new(), Vec::new());
        for number in WARM_UP..WARM_UP + MEASURED {
            let start = Instant::now();
            whole.tick(world, &data, number);
            ticks.push(ms(start));
            let start = Instant::now();
            copy.clone_from(world);
            copies.push(ms(start));
            assert_eq!(copy.hash(), world.hash(), "tick {number}");
        }
        (cloned, ticks, copies, copy)
    });
    // Counted on one thread, because the counts are each thread's own.
    let mut copy = copy;
    let allocations = jobs::on_threads(1, || {
        (WARM_UP + MEASURED..WARM_UP + MEASURED + 64)
            .map(|number| {
                whole.tick(world, &data, number);
                crate::allocations::counted(|| copy.clone_from(world)).0
            })
            .sum::<u64>()
    });
    let memory = copy.memory();
    let mb = memory.total() as f64 / 1e6;
    let [tick, tick_p99, tick_worst] = spread(&ticks);
    let [mean, p99, worst] = spread(&copies);
    println!(
        "{scale:?}: {} entities, {:.1} MB, {mb:.1} MB of it copied; {cores} cores; {WARM_UP} \
         ticks warm, {MEASURED} measured; times in ms",
        memory.entities,
        world.memory().total() as f64 / 1e6
    );
    println!(
        "a tick: mean {tick:.3}, p99 {tick_p99:.3}, worst {tick_worst:.3}; a clone, allocating: \
         {cloned:.2}"
    );
    println!(
        "copied into kept memory: mean {mean:.3}, p99 {p99:.3}, worst {worst:.3}, {:.0} GB/s; \
         {:.1} allocations a copy",
        // MB a millisecond is GB a second.
        mb / mean,
        allocations as f64 / 64.0
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole at a hundredth steps alike on one thread and on four, in a copy taken mid-run,
    /// and in a world loaded from its snapshot file, as a joiner's is; and loses no item.
    #[test]
    fn the_whole_steps_alike_on_threads_in_copies_and_loaded() {
        let scale = Scale::SMALL;
        let (mut one, mods, mut whole) = super::whole(scale, 7);
        let data = mods.data();
        let (mut four, mods_four, mut whole_four) = super::whole(scale, 7);
        let data_four = mods_four.data();
        let start = items(one.world());
        assert_eq!(start, u64::from(scale.loops * LOOP * ON_A_LINE));
        for number in 0..120 {
            let world = one.world_mut();
            jobs::on_threads(1, || whole.tick(world, &data, number));
            let world = four.world_mut();
            jobs::on_threads(4, || whole_four.tick(world, &data_four, number));
            assert_eq!(one.world().hash(), four.world().hash(), "tick {number}");
        }
        let mut bytes = Vec::new();
        one.world()
            .save_packed(&mut bytes, None, false)
            .expect("saved");
        let mut loaded = Context::seeded(9);
        register(loaded.world_mut());
        let data_loaded = load_mod(&mut loaded).data();
        loaded
            .world_mut()
            .load_packed(&bytes, true)
            .expect("loaded");
        let mut copy = one.world().clone();
        let mut whole_loaded = Whole::found(loaded.world(), scale).expect("the whole");
        assert_eq!(loaded.world().hash(), one.world().hash(), "loaded alike");
        for number in 120..240 {
            whole.tick(one.world_mut(), &data, number);
            whole_loaded.tick(loaded.world_mut(), &data_loaded, number);
            let tick = Tick { number };
            copy.start_tick(tick);
            wake_due(&mut copy, tick);
            step_machines(&mut copy, tick, &data);
            step_belts(&mut copy);
            step_networks(&mut copy);
            step_colony(&mut copy, tick);
            let mut reacting = Whole::found(&copy, scale).expect("the whole");
            reacting.react(&mut copy, number);
            crate::tile_world::stream(&mut copy);
            let hash = one.world().hash();
            assert_eq!(loaded.world().hash(), hash, "loaded, tick {number}");
            assert_eq!(copy.hash(), hash, "copied, tick {number}");
        }
        assert_eq!(items(one.world()), start, "no item lost");
        let crafted: u64 = (one.world().query::<&Machine>())
            .map(|machine| u64::from(machine.made))
            .sum();
        assert!(crafted > u64::from(scale.loops * LOOP), "{crafted}");
        assert!(colony_counts(one.world()).done > 0, "the colony works");
        let dug = one.world().query::<&Dug>().count();
        assert!(dug > 0, "rock mined");
    }
}
