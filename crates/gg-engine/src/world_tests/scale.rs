//! The flagship's scale probe, for the world: what a world of a colony and factory's size costs.
//!
//! Run it in release, where its numbers mean something:
//!
//! ```sh
//! cargo test --release -p gg-engine --lib scale_probe -- --ignored --nocapture
//! ```
//!
//! `GG_SCALE` sets the largest world, 1,000,000 entities by default. A tenth are machines, which
//! make things at a rate, and the rest items, which move along lanes, as belts' items would if each
//! were an entity. The probe times, at a tenth, a hundredth and the whole of that size:
//!
//! - spawning them;
//! - a tick on one thread, and on every core;
//! - a 1% churn: that many despawned and spawned;
//! - the world's hash, which lockstep peers compare: computed afresh, kept after a tick that
//!   changed every row, and kept after 1% of rows changed, through `get_mut` and through a
//!   query's `Mut` term;
//! - a snapshot (a clone) and one into a kept copy (`clone_from`);
//! - a snapshot file's world, written (`save_packed`) and read back (`load_packed`) on every core,
//!   with its size;
//! - the world's memory ([`World::memory`]) in bytes per entity: values, what they hold on the
//!   heap, change ticks, rows' entities, hash state, slots, the ID index and chunk indexes; then
//!   the same world as loaded, and the largest world's by component.
//!
//! The example `scale` draws such a world.
//!
//! The factory probe measures the factory as the engine runs one: items on transport lines
//! ([`Belt`]) rather than entities, and machines that sleep ([`Asleep`]) between crafts.
//!
//! ```sh
//! cargo test --release -p gg-engine --lib factory_probe -- --ignored --nocapture
//! ```
//!
//! It holds 100,000 machines and, by turns, 10,000, 100,000 and 1,000,000 items on lines of 20.
//! Each machine crafts a tick, then sleeps 32 to 95 ticks, or until an item arrives for the first
//! machine of each ring of 10 lines. It times a tick on one thread and on every core, beside a
//! 60-frames-a-second frame's 8 ms for the simulation, and the hash, snapshots and snapshot files.
//! Its kept hash follows a tick, which moves every line and wakes 1 or 2% of the machines.

use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use gg_core::math::DVec3;

use crate::ecs::*;
use crate::{
    Asleep, Belt, DeferredSleep, Sprite, Tick, Transform, WorldSleep, jobs, step_belts, wake_due,
};

/// A machine: it makes one of its product each time its progress reaches 1.
#[derive(Clone, Copy, crate::Component)]
struct Machine {
    progress: f32,
    /// Progress a second.
    rate: f32,
    made: u32,
}

/// An item moving along a lane, as a belt's item would if it were an entity.
#[derive(Clone, Copy, crate::Component)]
struct Item {
    /// Its lane's row, which is its y.
    lane: u32,
    /// How far along its lane, in tiles.
    along: f32,
    /// Tiles a second.
    speed: f32,
}

/// A lane's length in tiles, after which its items wrap to its start.
const LANE: f32 = 1_000.0;

/// A number in [0, 1) that `index` and `salt` pick: lowbias32, its top 24 bits as a fraction.
fn pick(index: u32, salt: u32) -> f32 {
    let x = gg_core::math::lowbias32(index ^ salt.wrapping_mul(0x9e37_79b9));
    (x >> 8) as f32 / (1 << 24) as f32
}

fn registered() -> World {
    let mut world = World::default();
    (world.register_all::<(Machine, Item, Transform, Sprite)>()).expect("registered");
    world
}

/// Spawns entity `index`: a machine for each tenth, else an item.
fn spawn(world: &mut World, index: u32) -> Entity {
    let sprite = Sprite::default();
    if index.is_multiple_of(10) {
        let machine = Machine {
            progress: pick(index, 1),
            rate: 0.2 + pick(index, 2),
            made: 0,
        };
        let at = DVec3::new(f64::from(index % 1_000), f64::from(index / 1_000), 0.0);
        world.spawn((Transform::from_translation(at), sprite, machine))
    } else {
        let item = Item {
            lane: index / 1_000,
            along: pick(index, 3) * LANE,
            speed: 1.0 + pick(index, 4) * 2.0,
        };
        let at = DVec3::new(f64::from(item.along), f64::from(item.lane), 0.0);
        world.spawn((Transform::from_translation(at), sprite, item))
    }
}

/// One tick: machines make, items move.
fn tick(world: &mut World, parallel: bool) {
    const DT: f32 = 1.0 / 64.0;
    let make = |machine: &mut Machine| {
        machine.progress += machine.rate * DT;
        if machine.progress >= 1.0 {
            machine.progress -= 1.0;
            machine.made += 1;
        }
    };
    let carry = |(item, at): (&mut Item, &mut Transform)| {
        item.along = (item.along + item.speed * DT) % LANE;
        at.translation.x = f64::from(item.along);
    };
    if parallel {
        world.query_mut::<&mut Machine>().par_for_each(make);
        world
            .query_mut::<(&mut Item, &mut Transform)>()
            .par_for_each(carry);
    } else {
        world.query_mut::<&mut Machine>().for_each(make);
        world
            .query_mut::<(&mut Item, &mut Transform)>()
            .for_each(carry);
    }
}

/// `f`'s time in milliseconds: the least of `runs` runs, so a stray pause doesn't count.
/// Prints the memory of worlds of each size in bytes per entity, as run and as loaded from a
/// snapshot file, then the largest as run by component.
fn print_memory(what: &str, worlds: &[(u32, Memory, Memory)]) {
    println!("memory in bytes per entity");
    println!(
        "{what:>9} {:>7} {:>9} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7}",
        "world",
        "entities",
        "values",
        "heap",
        "ticks",
        "rows",
        "hash",
        "slots",
        "ids",
        "indexes",
        "total",
        "MB"
    );
    let ran = worlds.iter().map(|(size, ran, _)| (size, "run", ran));
    let loaded = worlds
        .iter()
        .map(|(size, _, loaded)| (size, "loaded", loaded));
    for (size, world, memory) in ran.chain(loaded) {
        let each = |bytes: usize| bytes as f64 / memory.entities.max(1) as f64;
        let by_component = memory.by_component();
        let values = by_component.iter().map(|&(_, room, _)| room).sum();
        let heap = by_component.iter().map(|&(_, _, heap)| heap).sum();
        let [ticks, rows, hash] = memory.table_overhead();
        let indexes = memory.resources.iter().map(|&(_, bytes)| bytes).sum();
        let total = memory.total();
        println!(
            "{size:>9} {world:>7} {:>9} {:>7.1} {:>7.1} {:>7.1} {:>7.1} {:>7.1} {:>7.1} {:>7.1} \
             {:>7.1} {:>7.1} {:>7.1}",
            memory.entities,
            each(values),
            each(heap),
            each(ticks),
            each(rows),
            each(hash),
            each(memory.slots),
            each(memory.ids),
            each(indexes),
            each(total),
            total as f64 / 1e6,
        );
    }
    if let Some((_, memory, _)) = worlds.last() {
        println!("{:>24} {:>9} {:>9}", "component", "MB", "heap MB");
        for (name, room, heap) in memory.by_component() {
            let name = name.rsplit("::").next().unwrap_or(name);
            let [room, heap] = [room, heap].map(|bytes| bytes as f64 / 1e6);
            println!("{name:>24} {room:>9.1} {heap:>9.1}");
        }
    }
}

fn least(runs: u32, mut f: impl FnMut()) -> f64 {
    (0..runs)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed().as_secs_f64() * 1_000.0
        })
        .fold(f64::INFINITY, f64::min)
}

/// `f`'s time in milliseconds after `setup`, which isn't timed: the least of `runs` runs.
fn least_after<W>(runs: u32, world: &mut W, setup: impl Fn(&mut W), f: impl Fn(&mut W)) -> f64 {
    (0..runs)
        .map(|_| {
            setup(world);
            let start = Instant::now();
            f(world);
            start.elapsed().as_secs_f64() * 1_000.0
        })
        .fold(f64::INFINITY, f64::min)
}

/// The hash's four costs, on every core: afresh, after `changed_all`, and after a 1% change, made
/// through `get_mut` and through a query's `Mut` term.
fn hashes(world: &mut World, changed_all: impl Fn(&mut World) + Sync) -> [f64; 4] {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let some: Vec<Entity> = (world.query::<(Entity, &Transform)>())
        .map(|(entity, _)| entity)
        .step_by(100)
        .collect();
    let one_in_100 = |world: &mut World| {
        for &entity in &some {
            world.get_mut::<Transform>(entity).expect("alive").scale.x += 1.0;
        }
    };
    // The same rows, found by a query that reads every row and writes those.
    let one_in_100_by_query = |world: &mut World| {
        for mut at in world.query_mut::<Mut<Transform>>().step_by(100) {
            at.scale.x += 1.0;
        }
    };
    let hash = |world: &mut World| _ = std::hint::black_box(world.hash());
    jobs::on_threads(cores, || {
        let afresh = least(3, || _ = std::hint::black_box(world.hash_afresh(None)));
        [
            afresh,
            least_after(3, world, &changed_all, hash),
            least_after(5, world, one_in_100, hash),
            least_after(5, world, one_in_100_by_query, hash),
        ]
    })
}

#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn scale_probe() {
    let most: u32 = std::env::var("GG_SCALE").map_or(1_000_000, |n| n.parse().expect("a count"));
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!("{cores} cores; times in ms, the least of a few runs");
    println!(
        "{:>9} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "entities",
        "spawn",
        "tick 1",
        "tick all",
        "churn 1%",
        "hash new",
        "hash all",
        "hash 1%",
        "hash Mut",
        "clone",
        "clone in",
        "save",
        "MB",
        "load"
    );
    let mut memories = Vec::new();
    for size in [most / 100, most / 10, most] {
        let mut world = registered();
        let start = Instant::now();
        for index in 0..size {
            spawn(&mut world, index);
        }
        let spawned = start.elapsed().as_secs_f64() * 1_000.0;
        let one = least(5, || tick(&mut world, false));
        let all = jobs::on_threads(cores, || least(5, || tick(&mut world, true)));
        let mut next = size;
        let churn = least(3, || {
            let gone: Vec<Entity> = (world.query::<(Entity, &Item)>())
                .map(|(entity, _)| entity)
                .take(size as usize / 100)
                .collect();
            for entity in gone {
                world.despawn(entity).expect("alive");
            }
            for _ in 0..size / 100 {
                spawn(&mut world, next);
                next += 1;
            }
        });
        let [afresh, after_all, after_some, after_mut] =
            hashes(&mut world, |world| tick(world, true));
        let clone = least(3, || drop(std::hint::black_box(world.clone())));
        let mut kept = world.clone();
        let clone_in = least(3, || kept.clone_from(&world));
        let mut bytes = Vec::new();
        let (save, load) = jobs::on_threads(cores, || {
            let save = least(3, || {
                bytes.clear();
                world.save_packed(&mut bytes, None, false).expect("saved");
            });
            let load = least(3, || {
                let mut loaded = registered();
                loaded.load_packed(&bytes, true).expect("loaded");
                std::hint::black_box(loaded);
            });
            (save, load)
        });
        let mut loaded = registered();
        loaded.load_packed(&bytes, true).expect("loaded");
        assert_eq!(loaded.hash(), world.hash(), "loaded whole");
        memories.push((size, world.memory(), loaded.memory()));
        let megabytes = bytes.len() as f64 / 1e6;
        println!(
            "{size:>9} {spawned:>8.1} {one:>8.2} {all:>8.2} {churn:>8.2} {afresh:>8.2} \
             {after_all:>8.2} {after_some:>8.2} {after_mut:>8.2} {clone:>8.2} {clone_in:>8.2} \
             {save:>8.1} {megabytes:>8.1} {load:>8.1}"
        );
    }
    print_memory("size", &memories);
}

/// A factory's machine: it crafts a tick, then sleeps `rest` ticks, or until woken for 0.
#[derive(Clone, Copy, crate::Component)]
struct Crafter {
    rest: u32,
    made: u32,
}

/// Machines in the factory probe, items a line, and lines a ring.
const CRAFTERS: u32 = 100_000;
const ON_A_LINE: u32 = 20;
const RING: u32 = 10;

/// A factory of `items` items on lines in rings, each ring's first line waking a machine.
fn factory(items: u32) -> World {
    let mut world = World::default();
    world
        .register_all::<(Crafter, Belt, Asleep, Transform)>()
        .expect("registered");
    let lines = items.div_ceil(ON_A_LINE).next_multiple_of(RING);
    let mut placed = Vec::with_capacity(lines as usize);
    for n in 0..lines {
        let mut belt = Belt::default();
        let held = ON_A_LINE.min(items.saturating_sub(n * ON_A_LINE));
        for i in 0..held {
            belt.insert(belt.length - i * 100, i % 4);
        }
        belt.speed = 6 + n % 5;
        let at = DVec3::new(f64::from(n % RING) * 8.0, f64::from(n / RING), 0.0);
        placed.push(world.spawn((Transform::from_translation(at), belt)));
    }
    for (n, &line) in placed.iter().enumerate() {
        let next = placed[n / RING as usize * RING as usize + (n + 1) % RING as usize];
        world.get_mut::<Belt>(line).expect("alive").feeds = Some(next);
    }
    for index in 0..CRAFTERS {
        let woken = index < lines / RING;
        let rest = if woken {
            0
        } else {
            32 + (pick(index, 5) * 64.0) as u32
        };
        let at = DVec3::new(
            f64::from(index % 1_000),
            -1.0 - f64::from(index / 1_000),
            0.0,
        );
        let crafter = world.spawn((Transform::from_translation(at), Crafter { rest, made: 0 }));
        world
            .sleep(crafter, Some(u64::from(index % 64)))
            .expect("alive");
        if woken {
            let line = world.get_mut::<Belt>(placed[(index * RING) as usize]);
            line.expect("alive").wakes = Some(crafter);
        }
    }
    world
}

/// One factory tick: machines due wake and craft, then sleep, and lines move their items.
fn factory_tick(world: &mut World, number: &mut u64) -> usize {
    let tick = Tick { number: *number };
    *number += 1;
    wake_due(world, tick);
    let (crafters, later) = world.query_deferred::<(Entity, &mut Crafter, Without<Asleep>)>();
    let mut busy = 0;
    for (entity, crafter, ()) in crafters {
        crafter.made += 1;
        busy += 1;
        let until = (crafter.rest > 0).then(|| tick.number + u64::from(crafter.rest));
        later.sleep(entity, until);
    }
    world.apply_deferred();
    step_belts(world);
    busy
}

#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn factory_probe() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!("{cores} cores; {CRAFTERS} machines; times in ms, the least of a few runs");
    println!(
        "{:>9} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "items",
        "busy",
        "tick 1",
        "tick all",
        "hash new",
        "hash tick",
        "hash 1%",
        "hash Mut",
        "clone",
        "clone in",
        "save",
        "MB",
        "load",
        "load+1"
    );
    let mut memories = Vec::new();
    for items in [10_000, 100_000, 1_000_000] {
        let mut world = factory(items);
        let mut number = 0;
        // A machine's longest sleep, so wakes are spread as they'll stay.
        let mut busy = 0;
        for _ in 0..128 {
            busy = factory_tick(&mut world, &mut number);
        }
        let one = least(9, || _ = factory_tick(&mut world, &mut number));
        let all = jobs::on_threads(cores, || {
            least(9, || _ = factory_tick(&mut world, &mut number))
        });
        let held: usize = world.query::<&Belt>().map(Belt::len).sum();
        assert_eq!(held, items as usize, "no item lost");
        let ticked = std::sync::atomic::AtomicU64::new(number);
        let [afresh, after_tick, after_some, after_mut] = hashes(&mut world, |world| {
            let mut at = ticked.load(Relaxed);
            factory_tick(world, &mut at);
            ticked.store(at, Relaxed);
        });
        let number = ticked.into_inner();
        let clone = least(3, || drop(std::hint::black_box(world.clone())));
        let mut kept = world.clone();
        let clone_in = least(3, || kept.clone_from(&world));
        let mut bytes = Vec::new();
        let mut loaded = None;
        let (save, load) = jobs::on_threads(cores, || {
            let save = least(3, || {
                bytes.clear();
                world.save_packed(&mut bytes, None, false).expect("saved");
            });
            let load = least(3, || {
                let mut fresh = World::default();
                fresh
                    .register_all::<(Crafter, Belt, Asleep, Transform)>()
                    .expect("registered");
                fresh.load_packed(&bytes, true).expect("loaded");
                loaded = Some(fresh);
            });
            (save, load)
        });
        // A loaded world's first tick looks at every sleeper and line afresh.
        let mut loaded = loaded.expect("loaded");
        assert_eq!(loaded.hash(), world.hash(), "loaded whole");
        memories.push((items, world.memory(), loaded.memory()));
        let start = Instant::now();
        factory_tick(&mut loaded, &mut number.clone());
        let first = start.elapsed().as_secs_f64() * 1_000.0;
        let megabytes = bytes.len() as f64 / 1e6;
        println!(
            "{items:>9} {busy:>8} {one:>8.2} {all:>8.2} {afresh:>8.2} {after_tick:>8.2} \
             {after_some:>8.2} {after_mut:>8.2} {clone:>8.2} {clone_in:>8.2} {save:>8.1} \
             {megabytes:>8.1} {load:>8.1} {first:>8.2}"
        );
    }
    print_memory("items", &memories);
}
