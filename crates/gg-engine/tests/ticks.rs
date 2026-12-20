//! Steady-state ticks allocate nothing, on any thread, once their first ticks have run.
//!
//! Like a recorded run's ticks, a layer's ticks:
//!
//! - Apply its commands.
//! - Run a system on the job system's threads, and another only on the ticks' thread.
//! - Hash the world.
//!
//! They also run scripts that respawn their entities, a Luau script, flipbooks, tile rules, a
//! generated tile map, a tile world made around a viewer standing still, a sand grid that never
//! settles and tweens, skinned foxes' state machines (blending, with clips crossing
//! weight 0, cutting, and fading through three states at once), and agents planning and steering
//! paths round a wall's ends over a navmesh. A quarter of the agents follow flow fields instead,
//! shared, made again as they turn back, and settling in heaps. A factory's items go round rings of
//! transport lines, its machines sleep until a tick or an arriving item wakes them, one moving
//! across chunks of the index a query reads, and its pipes and power networks split and join.
//! Miners and smelters craft the recipes of the game's own mod's data, drawing power as they craft,
//! and its scripts hear each craft and each item arriving at a line's front.
//! Colonists find paths between rooms, claim jobs posted again as they're done, and eat when
//! hungry, while a door between rooms shuts and opens.
//!
//! This holds before the job system's threads start, like in a run on one thread. It holds after
//! too, once each thread has waited for jobs and slept (it allocates the first time).
//! Separate ticks despawn entities and spawn others in their place, like a game's bullets and
//! particles do: some directly, and some through edits deferred from a query's loop.
//!
//! The test runs in one process with a main of its own, so no other test's threads run beside it.
//! It counts every allocation the process makes while the ticks run, on any thread. It keeps where
//! the first was made.

// Unsafe code is for the allocator that counts, in `common`, and for reading whether a thread
// sleeps on macOS. See their SAFETY comments.
#![allow(unsafe_code)]
#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

mod common;

use std::collections::VecDeque;
use std::hint::black_box;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{fs, process, thread};

use gg_engine::ecs::Without;
use gg_engine::math::{DVec2, DVec3, Quat, Vec2, Vec3};
use gg_engine::reflect::Value;
use gg_engine::{
    Actions, AnimationParam, AnimationPlayer, AnimationState, AnimationStates, Asleep, Belt,
    Binding, BlendPoint, BodyType, BoxCollider3D, Component, Context, Curve, Data, DeferredSleep,
    Entity, Event, Flipbook, GameMod, Grant, Haul, Job, Key, Layer, Machine, Model, Mods, NavAgent,
    NavMeshVolume, Need, Needs, Neighbors, ParamCondition, ParamTest, ParamValue, PathGrid, Pipe,
    Playback, Power, RigidBody3D, Script, Scripts, Source, Sprite, StateMotion, StateTransition,
    Stock, StreamingSource, Tick, Ticker, Ticks, Tile, TileGen, TileMap, TileRule, TileRules,
    TileWorld, Transform, Tween, Walker, Worker, World, WorldAnimation, WorldChunks, WorldInput,
    run_scripts, step_animation, step_belts, step_colony, step_machines, step_navigation,
    step_networks, wake_due,
};

use crate::common::Counted;

/// Ticks run before counting, on one thread and again on four. A run's first ticks size what the
/// world and the layer keep, and the pool's threads make allocations as they first wait.
const WARM_UP: u64 = 64;
/// Ticks counted.
const COUNTED: u64 = 400;
/// The parents, each with a child, that churn, and how many of them each tick replaces.
const SUBTREES: usize = 2_000;
const REPLACED: usize = 20;
/// Ticks of churn counted. They are far more than the world's map of IDs takes to run out of room
/// at this population, so a growth at a time its keys pick would land among them.
const CHURNED: u64 = 4_000;

/// The allocations the process makes while `f` runs, on every thread, and where the first was made.
fn allocations(f: impl FnOnce()) -> Counted {
    common::start();
    f();
    common::stop()
}

#[derive(Clone, Component)]
struct Velocity(Vec3);

/// On a third of the movers, making two tables.
#[derive(Clone, Component)]
struct Heavy;

/// The scripted entities. Each tick replaces a `LIFETIME`th of them.
const EPHEMERA: u32 = 256;
const LIFETIME: u32 = 64;

/// Drifts its entity. Once its ticks are up, it despawns the entity and spawns another.
#[derive(Clone, Component)]
struct Ephemeral {
    left: u32,
}

impl Script for Ephemeral {
    fn tick(entity: Entity, world: &mut World, _: Tick) {
        let Some(ephemeral) = world.get_mut::<Self>(entity) else {
            return;
        };
        ephemeral.left -= 1;
        if ephemeral.left > 0 {
            if let Some(transform) = world.get_mut::<Transform>(entity) {
                transform.translation.x += 1.0;
            }
            return;
        }
        world.despawn(entity).expect("alive");
        world.spawn((Transform::default(), Self { left: LIFETIME }));
    }
}

/// Counts down its ticks. Once they're up, a loop over the sparks queues its despawn and another
/// spark's spawn in the world's deferred edits.
#[derive(Clone, Component)]
struct Spark {
    left: u32,
}

/// Turns each spark's tick, queuing the edits that replace each spent one, and applies them.
fn sparks(world: &mut World) {
    let (sparks, later) = world.query_deferred::<(Entity, &mut Spark)>();
    for (entity, spark) in sparks {
        match spark.left {
            0 => {
                later.despawn(entity);
                later.spawn((Transform::default(), Spark { left: LIFETIME }));
            }
            _ => spark.left -= 1,
        }
    }
    world.apply_deferred();
}

/// Entities a Luau script moves.
const DRIFTERS: u32 = 256;
/// Sprites with flipbooks and tweens.
const ANIMATED: u32 = 256;
/// Agents walking to and fro, half from each end.
const WALKERS: u32 = 24;

/// The factory: rings of lines, machines, pipes in a row and a power network's pieces.
const RINGS: usize = 8;
const CRAFTERS: usize = 2_000;
const PIPES: usize = 64;
const CONSUMERS: usize = 32;

/// Chains of a miner, a line and a smelter that crafts by the game's own mod's data.
const CHAINS: usize = 64;

/// The game's own mod: ore, plates, and machines that mine and smelt them.
const MANIFEST: &str = "(name: \"base\", version: \"1.0.0\", game: \"\", \
    capabilities: [\"read:Machine\", \"read:Belt\"], data: [\"data.luau\"], \
    scripts: [\"heard.luau\", \"lines.luau\"])";
/// Its scripts: one counts each machine's crafts, the other each line's arrivals and its items.
const HEARD: &str = "local Heard = gg.declare(\"Heard\", { crafts = 0 }, { on = \"Machine\" })\n\
    function Heard.crafted(entity)\n\
        entity[Heard.crafts] += 1\n\
    end\n\
    return Heard\n";
const LINES: &str = "local Lines = gg.declare(\"Lines\", { arrivals = 0, held = 0 }, { on = \"Belt\" })\n\
    function Lines.arrived(entity, kind)\n\
        entity[Lines.arrivals] += 1\n\
        entity[Lines.held] = gg.belt_count(entity) + kind\n\
    end\n\
    return Lines\n";
const DATA: &str = "data.extend({\n\
    {type = \"item\", name = \"ore\"},\n\
    {type = \"item\", name = \"plate\"},\n\
    {type = \"recipe\", name = \"ore\", time = 0.125, outputs = {ore = 1}},\n\
    {type = \"recipe\", name = \"plate\", time = 0.25, inputs = {ore = 2}, outputs = {plate = 1}},\n\
    {type = \"machine\", name = \"miner\"},\n\
    {type = \"machine\", name = \"smelter\", power = 20},\n\
})\n";

/// A machine: it works a tick, then sleeps `rest` ticks, or until its input wakes it for 0.
#[derive(Clone, Component)]
struct Crafter {
    rest: u32,
    made: u64,
}

/// What the factory's ticks change, and counts of what they did.
#[derive(Default)]
struct Factory {
    lines: Vec<Entity>,
    crafters: Vec<Entity>,
    pipes: Vec<Entity>,
    consumers: Vec<Entity>,
    pole: Option<Entity>,
    /// The chains' smelters, and the data they craft by.
    smelters: Vec<Entity>,
    data: Data,
    /// Crafters woken by tick number, and found near a point through the index.
    woken: usize,
    near: usize,
}

impl Factory {
    fn attach(&mut self, world: &mut World) {
        for _ in 0..RINGS {
            let first = self.lines.len();
            for n in 0..8 {
                let mut belt = Belt {
                    length: 1024,
                    speed: 4 + n % 3,
                    ..Belt::default()
                };
                for i in 0..6 {
                    assert!(belt.insert(1024 - i * 128, i));
                }
                self.lines.push(world.spawn((Transform::default(), belt)));
            }
            for n in 0..8 {
                let next = self.lines[first + (n + 1) % 8];
                world
                    .get_mut::<Belt>(self.lines[first + n])
                    .expect("alive")
                    .feeds = Some(next);
            }
        }
        for i in 0..CRAFTERS {
            let at = Transform {
                translation: DVec3::new((i % 100) as f64 * 3.0, (i / 100) as f64 * 3.0, 0.0),
                ..Transform::default()
            };
            // The first of each ring's lines wakes a machine that sleeps until woken.
            let rest = if i < RINGS { 0 } else { 1 + i as u32 % 13 };
            let crafter = world.spawn((at, Crafter { rest, made: 0 }));
            if i < RINGS {
                let line = world.get_mut::<Belt>(self.lines[i * 8]).expect("alive");
                line.wakes = Some(crafter);
            }
            self.crafters.push(crafter);
        }
        for x in 0..PIPES {
            let flow = match x {
                0 => 5,
                x if x == PIPES - 1 => -3,
                _ => 0,
            };
            let pipe = Pipe {
                flow,
                ..Pipe::default()
            };
            let at = Transform {
                translation: DVec3::new(x as f64, -10.0, 0.0),
                ..Transform::default()
            };
            self.pipes.push(world.spawn((at, pipe)));
        }
        for x in 0..16 {
            let pole = Power {
                reach: 6.0,
                produce: if x == 0 { 400 } else { 0 },
                ..Power::default()
            };
            let at = Transform {
                translation: DVec3::new(x as f64 * 6.0, -20.0, 0.0),
                ..Transform::default()
            };
            let pole = world.spawn((at, pole));
            self.pole = self.pole.or(Some(pole));
        }
        for x in 0..CONSUMERS {
            let consumer = Power {
                consume: 20,
                ..Power::default()
            };
            let at = Transform {
                translation: DVec3::new(x as f64 * 3.0, -22.0, 0.0),
                ..Transform::default()
            };
            self.consumers.push(world.spawn((at, consumer)));
        }
        for x in 0..CHAINS {
            let at = Transform {
                translation: DVec3::new(x as f64 * 3.0, -100.0, 0.0),
                ..Transform::default()
            };
            // Each chain's network is its smelter and a generator that covers it.
            let generator = Power {
                produce: 20,
                ..Power::default()
            };
            world.spawn((at, generator));
            let smelter = world.spawn((at, Power::default()));
            let line = world.spawn(Belt {
                length: 128,
                wakes: Some(smelter),
                ..Belt::default()
            });
            let machine = |kind: &str, input, output| Machine {
                kind: kind.to_owned(),
                recipe: if kind == "miner" { "ore" } else { "plate" }.to_owned(),
                input,
                output,
                ..Machine::default()
            };
            (world.insert(smelter, machine("smelter", Some(line), None))).expect("alive");
            world.spawn(machine("miner", None, Some(line)));
            self.smelters.push(smelter);
        }
    }

    fn tick(&mut self, world: &mut World, tick: Tick) {
        self.woken += wake_due(world, tick);
        step_machines(world, tick, &self.data);
        let (crafters, later) = world.query_deferred::<(Entity, &mut Crafter, Without<Asleep>)>();
        for (entity, crafter, ()) in crafters {
            crafter.made += 1;
            let until = (crafter.rest > 0).then(|| tick.number + u64::from(crafter.rest));
            later.sleep(entity, until);
        }
        world.apply_deferred();
        // One of 16 machines moves to a chunk away and back, which the index follows.
        let moved = self.crafters[tick.number as usize % 16];
        let at = world.get_mut::<Transform>(moved).expect("alive");
        at.translation.x += if at.translation.x < 300.0 {
            400.0
        } else {
            -400.0
        };
        let index = world.chunk_index::<Crafter>();
        self.near += index.in_radius(DVec2::new(30.0, 30.0), 20.0).count();
        step_belts(world);
        // A pump that turns on and off, and every 32 ticks a pipe of another fluid that cuts the
        // row in three, then joins it again.
        let pump = world.get_mut::<Pipe>(self.pipes[0]).expect("alive");
        pump.flow = if tick.number.is_multiple_of(2) { 5 } else { 0 };
        if tick.number.is_multiple_of(32) {
            let cut = world.get_mut::<Pipe>(self.pipes[PIPES / 2]).expect("alive");
            cut.fluid = 1 - cut.fluid;
        }
        let consumer = self.consumers[tick.number as usize % CONSUMERS];
        let consumer = world.get_mut::<Power>(consumer).expect("alive");
        consumer.consume = 40 - consumer.consume;
        if tick.number.is_multiple_of(50) {
            let pole = self.pole.expect("attached");
            let at = world.get_mut::<Transform>(pole).expect("alive");
            at.translation.y = if at.translation.y < -30.0 {
                -20.0
            } else {
                -50.0
            };
        }
        step_networks(world);
    }
}

/// Colonists on rooms of 11 by 11 tiles, with a door in each wall.
const COLONISTS: usize = 40;
const POSTED: usize = 30;

/// What the colony's ticks change, and counts of what they did.
#[derive(Default)]
struct Colonists {
    grid: Option<Entity>,
    /// Two hauls that repeat, each carrying items back the way the other brought them.
    hauls: Vec<Entity>,
    /// Jobs done this tick, scratch.
    done: Vec<Entity>,
    /// Jobs done and posted again, and the next spot's number.
    reposted: u64,
    next: u64,
}

impl Colonists {
    /// The `n`th spot on the rooms' floor.
    fn spot(n: u64) -> [i64; 2] {
        let open = |[x, y]: [i64; 2]| x % 12 != 0 && y % 12 != 0;
        let tile = |n: u64| [(1 + n * 7 % 94) as i64, (1 + n * 5 % 46) as i64];
        (n..).map(tile).find(|&at| open(at)).expect("a spot")
    }

    fn attach(&mut self, world: &mut World) {
        let rows = (0..48)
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
        let map = TileMap {
            tiles: rows,
            legend: vec![Tile::new('#', 0).solid()].into(),
            ..TileMap::default()
        };
        let grid = PathGrid {
            doors: "+".into(),
            picks: 8,
            searches: 8,
            ..PathGrid::default()
        };
        let grid = world.spawn((Transform::default(), map, grid));
        self.grid = Some(grid);
        for n in 0..COLONISTS {
            let hunger = Need {
                name: "hunger".into(),
                level: 1000 - 20 * n as u32,
                decay: 4,
                low: 300,
                job: 2,
                ..Need::default()
            };
            let walker = Walker {
                speed: 96,
                ..Walker::on(Some(grid), Self::spot(n as u64 * 3))
            };
            let needs = Needs {
                needs: vec![hunger],
            };
            world.spawn((Transform::default(), walker, Worker::of(0b1011), needs));
        }
        self.next = 1_000;
        for n in 0..POSTED {
            let job = Job {
                grid: Some(grid),
                kind: n as u32 % 2,
                at: Self::spot(self.next),
                touch: n % 2 == 1,
                work: 16,
                ..Job::default()
            };
            self.next += 17;
            world.spawn(job);
        }
        for n in 0..4 {
            let eat = Job {
                grid: Some(grid),
                kind: 2,
                at: Self::spot(n * 101),
                work: 8,
                repeat: true,
                ..Job::default()
            };
            world.spawn(eat);
        }
        let ends = [7, 400].map(|n| {
            let stock = Stock {
                kind: 5,
                count: 40,
                reserved: 0,
            };
            (world.spawn((Transform::default(), stock)), Self::spot(n))
        });
        for [(from, at), (into, to)] in [ends, [ends[1], ends[0]]] {
            let job = Job {
                grid: Some(grid),
                kind: 3,
                at,
                touch: true,
                work: 4,
                repeat: true,
                ..Job::default()
            };
            let haul = Haul {
                from: Some(from),
                into: Some(into),
                to,
                count: 5,
            };
            self.hauls.push(world.spawn((job, haul)));
        }
        self.done.reserve(POSTED);
    }

    /// How many loads its hauls have brought.
    fn hauled(&self, world: &World) -> u32 {
        let times = self
            .hauls
            .iter()
            .map(|&haul| world.get::<Job>(haul).expect("alive").times);
        times.sum()
    }

    /// The colony's tick, then the game's: done jobs posted again elsewhere, and a door that
    /// shuts and opens.
    fn tick(&mut self, world: &mut World, tick: Tick) {
        step_colony(world, tick);
        self.done.clear();
        for (entity, job) in world.query::<(Entity, &Job)>() {
            if job.done {
                self.done.push(entity);
            }
        }
        for index in 0..self.done.len() {
            let job = world.get_mut::<Job>(self.done[index]).expect("alive");
            job.done = false;
            job.at = Self::spot(self.next);
            self.next += 17;
            self.reposted += 1;
        }
        if tick.number.is_multiple_of(16) {
            let grid = self.grid.expect("attached");
            let map = world.get_mut::<TileMap>(grid).expect("a map");
            let shut = tick.number.is_multiple_of(32);
            map.set(12, 6, if shut { '#' } else { '+' });
        }
    }
}

/// A static box the navmesh is baked from.
fn solid(world: &mut World, at: Vec3, size: Vec3) {
    let placed = Transform {
        translation: at.as_dvec3(),
        ..Transform::default()
    };
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let boxed = BoxCollider3D {
        size,
        ..BoxCollider3D::default()
    };
    world.spawn((placed, body, boxed));
}

/// Moves its entities along x, and counts its ticks in its own component.
const DRIFT: &str = r#"
local Transform = gg.component("Transform")
local Drift = gg.declare("Drift", { speed = 1, ticks = 0 })

function Drift.tick(entity, dt)
    local x = entity[Drift.speed] * dt
    entity[Transform.translation] = entity[Transform.translation] + vector.create(x, 0, 0)
    entity[Drift.ticks] = entity[Drift.ticks] + 1
end

return Drift
"#;

/// Foxes blending Survey, Walk and Run along a speed, and foxes cutting from a walk to a hop.
///
/// The speeds cross Walk's point and Run's, where Survey's weight and Walk's cross 0. Each clip
/// that comes back at weight 0 joins the animation player again.
///
/// The layer sets half the speeds, and a Luau script the other half. The hop is Run once, at a
/// trigger pulled every `HOPS` ticks.
const BLENDING: u32 = 8;
const CUTTING: u32 = 4;
const HOPS: u64 = 48;
/// Foxes whose machines cycle through states, each played once, at a trigger pulled `PULLS` ticks
/// into every `HOPS` ticks.
///
/// A fade lasts 25.6 ticks. So the state at full weight fades out while the next two fade in and
/// out, and the third (the first again, afresh) enters: four plays at once. The foxes are many, so
/// their extra plays outrun the names the other machines leave spare.
const FADING: u32 = 32;
const PULLS: [u64; 3] = [0, 6, 8];

/// Sets its entity's speed each tick, between a walk's and a run's.
const PACE: &str = r#"
local Pace = gg.declare("Pace", { time = 0 })

function Pace.tick(entity, dt)
    local time = entity[Pace.time] + dt
    entity[Pace.time] = time
    gg.set_param(entity, "speed", 3.3 + 1.5 * math.sin(time))
end

return Pace
"#;

fn param(name: &str, value: ParamValue) -> AnimationParam {
    AnimationParam {
        name: name.to_owned(),
        value,
    }
}

fn state(name: &str, motion: StateMotion, speed: f32, playback: Playback) -> AnimationState {
    AnimationState {
        name: name.to_owned(),
        motion,
        speed,
        playback,
    }
}

/// A cutting transition. A `from` of `None` is any state.
fn cut(
    from: Option<&str>,
    to: &str,
    conditions: Vec<ParamCondition>,
    exit: Option<f32>,
) -> StateTransition {
    StateTransition {
        from: from.map(str::to_owned),
        to: to.to_owned(),
        conditions,
        exit_time: exit,
        fade: 0.0,
    }
}

fn blending() -> AnimationStates {
    let points = [("Survey", 1.6), ("Walk", 2.8), ("Run", 4.0)].map(|(clip, at)| BlendPoint {
        clip: clip.to_owned(),
        at,
    });
    let blend = StateMotion::Blend {
        param: "speed".to_owned(),
        points: points.into(),
    };
    AnimationStates {
        params: vec![param("speed", ParamValue::Float(3.0))],
        states: vec![state("Move", blend, 1.0, Playback::Loop)],
        ..AnimationStates::default()
    }
}

fn cutting() -> AnimationStates {
    let clip = |name: &str| StateMotion::Clip(name.to_owned());
    let hop = ParamCondition {
        param: "hop".to_owned(),
        test: ParamTest::True,
    };
    AnimationStates {
        params: vec![param("hop", ParamValue::Trigger(false))],
        states: vec![
            state("Walk", clip("Walk"), 1.0, Playback::Loop),
            state("Hop", clip("Run"), 2.0, Playback::Once),
        ],
        transitions: vec![
            cut(None, "Hop", vec![hop], None),
            cut(Some("Hop"), "Walk", Vec::new(), Some(1.0)),
        ],
        ..AnimationStates::default()
    }
}

/// Survey, Walk and Run in turn, each played once and fading over 0.4 s at each `next`.
fn fading() -> AnimationStates {
    let next = ParamCondition {
        param: "next".to_owned(),
        test: ParamTest::True,
    };
    let names = ["Survey", "Walk", "Run"];
    let states = names.map(|name| {
        state(
            name,
            StateMotion::Clip(name.to_owned()),
            1.0,
            Playback::Once,
        )
    });
    let transitions = (0..names.len()).map(|i| StateTransition {
        fade: 0.4,
        ..cut(
            Some(names[i]),
            names[(i + 1) % names.len()],
            vec![next.clone()],
            None,
        )
    });
    AnimationStates {
        params: vec![param("next", ParamValue::Trigger(false))],
        states: states.into(),
        transitions: transitions.collect(),
        ..AnimationStates::default()
    }
}

enum Command {
    Speed(f32),
}

/// Rows of `Movers`' system that ran on the job system's threads, not the ticks' thread.
static ON_WORKERS: AtomicU64 = AtomicU64::new(0);

/// Set for the ticks' thread to hold its next row of `Movers`' system until another thread has run
/// one ([`await_a_worker`]).
///
/// A loaded machine may run the pool's other threads only after the ticks' thread has run every row
/// itself, tick after tick.
static AWAITING: AtomicBool = AtomicBool::new(false);

/// Whether this is a job system thread. The ticks' thread isn't one.
fn on_a_worker() -> bool {
    thread::current()
        .name()
        .is_some_and(|name| name.starts_with("gg-job-"))
}

/// Holds the ticks' thread until another thread has run a row of `Movers`' system, or for 10 s.
///
/// The rows the ticks' thread offered wait meanwhile for the pool's other threads to take them.
fn await_a_worker() {
    let deadline = Instant::now() + Duration::from_secs(10);
    while ON_WORKERS.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        thread::yield_now();
    }
}

/// 5,000 movers, in tables of six chunks between them.
///
/// Each tick moves them at its speed on the job system's threads, and turns the heavy ones back
/// only on the ticks' thread. The movers' tick drives the first half of the blending foxes, and
/// the cutting ones. Walkers are sent back the way they came on arrival.
struct Movers {
    commands: Vec<Command>,
    speed: f32,
    scripts: Scripts,
    fox: Option<Model>,
    blending: Vec<Entity>,
    cutting: Vec<Entity>,
    fading: Vec<Entity>,
    /// The most plays a fading fox's animation player held at once.
    faded: usize,
    /// Times an agent was sent back, and the most corners of a path one walked.
    turned: u64,
    corners: usize,
    factory: Factory,
    colony: Colonists,
    mods: Option<Mods>,
}

impl Layer for Movers {
    fn load(&mut self, cx: &mut Context) -> Result<(), gg_engine::Error> {
        for (name, script) in [("drift", DRIFT), ("pace", PACE)] {
            let file = format!("gg-ticks-{name}-{}.luau", process::id());
            let path = std::env::temp_dir().join(file);
            fs::write(&path, script).expect("the script is written");
            let loaded = self.scripts.load(cx, &path);
            let _ = fs::remove_file(&path);
            loaded.unwrap_or_else(|error| panic!("{error:#}"));
        }
        let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox/Fox.gltf");
        let fox = cx.add_model("fox", fox);
        self.fox = Some(fox.unwrap_or_else(|error| panic!("{error:#}")));
        Ok(())
    }

    fn attach(&mut self, cx: &mut Context) {
        let world = cx.world_mut();
        for i in 0..5_000 {
            let velocity = Velocity(Vec3::new(i as f32, 1.0, 0.0));
            if i % 3 == 0 {
                world.spawn((Transform::default(), velocity, Heavy));
            } else {
                world.spawn((Transform::default(), velocity));
            }
        }
        for i in 0..EPHEMERA {
            let left = i % LIFETIME + 1;
            world.spawn((Transform::default(), Ephemeral { left }));
            world.spawn((Transform::default(), Spark { left }));
        }
        for _ in 0..DRIFTERS {
            let drifter = world.spawn(Transform::default());
            world.add_default(drifter, "Drift").expect("a drifter");
        }
        // Tiles that flicker and water that wanders its box, changing rows every step.
        let map = TileMap {
            tiles: vec!["#aaaa#".into(), "#~ ~ #".into(), "######".into()],
            ..TileMap::default()
        };
        let rules = TileRules {
            rules: vec![
                TileRule::change('a', "", 'b').chance(0.5),
                TileRule::change('b', "", 'a').chance(0.5),
                TileRule::moving('~', Neighbors::Sides, " "),
            ],
            rate: 64.0,
            ..TileRules::default()
        };
        world.spawn((Transform::default(), map, rules));
        // A map its generator fills at the first tick, and that each tick then checks.
        let generator = TileGen {
            width: 64,
            height: 32,
            surface: 8,
            hills: 3,
            ..TileGen::default()
        };
        world.spawn((Transform::default(), TileMap::default(), generator));
        // A tile world made around a viewer standing still: the first tick makes its chunks.
        let tiles = TileWorld {
            legend: vec![Tile::new('#', 0).solid()].into(),
            ..TileWorld::default()
        };
        world.spawn((Transform::default(), tiles, TileGen::default()));
        let viewer = Transform::from_xy(0.0, -40.0);
        world.spawn((viewer, StreamingSource { radius: 100.0 }));
        world.spawn((Transform::default(), common::busy_sand()));
        for i in 0..ANIMATED {
            let flipbook = Flipbook {
                columns: 4,
                rows: 4,
                frames: 16,
                rate: 12.0,
                playback: Playback::Loop,
                time: i as f32 / 64.0,
                ..Flipbook::default()
            };
            let animated = world.spawn((Transform::default(), Sprite::default(), flipbook));
            let turned = Quat::from_rotation_z(1.0);
            let tweens = [
                Tween {
                    playback: Playback::PingPong,
                    ..Tween::new("Transform", "scale.x", 1.0, 2.0, 0.5)
                },
                Tween {
                    curve: Curve::Elastic,
                    playback: Playback::Loop,
                    ..Tween::new("Sprite", "color.w", 1.0, 0.0, 0.75)
                },
                Tween {
                    playback: Playback::PingPong,
                    ..Tween::new("Transform", "rotation", Quat::IDENTITY, turned, 1.0)
                },
            ];
            for tween in tweens {
                world.tween(animated, tween).expect("fields of their kinds");
            }
        }
        let fox = self.fox.expect("loaded");
        for i in 0..BLENDING + CUTTING {
            let root = fox.spawn(world, Transform::default());
            if i < BLENDING {
                world.insert(root, blending()).expect("alive");
                if i < BLENDING / 2 {
                    self.blending.push(root);
                } else {
                    world.add_default(root, "Pace").expect("a pacer");
                }
            } else {
                world.insert(root, cutting()).expect("alive");
                self.cutting.push(root);
            }
        }
        for _ in 0..FADING {
            let root = fox.spawn(world, Transform::default());
            world.insert(root, fading()).expect("alive");
            self.fading.push(root);
        }
        solid(world, Vec3::new(0.0, -0.5, 0.0), Vec3::new(14.0, 1.0, 14.0));
        for (x, z) in [(-5.5, -5.5), (5.5, -5.5), (-5.5, 5.5), (5.5, 5.5)] {
            solid(world, Vec3::new(x, 1.0, z), Vec3::new(1.5, 2.0, 1.5));
        }
        // A wall between the ends with a gap past each end, so every path turns corners.
        solid(world, Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.4, 2.0, 8.0));
        let volume = NavMeshVolume {
            size: Vec3::new(16.0, 4.0, 16.0),
            ..NavMeshVolume::default()
        };
        world.spawn((Transform::default(), volume));
        for i in 0..WALKERS {
            let z = (i / 2) as f32 * 0.4 - 2.2;
            let (from, to) = if i % 2 == 0 { (-3.0, 3.0) } else { (3.0, -3.0) };
            let placed = Transform {
                translation: DVec3::new(from, 0.0, f64::from(z)),
                ..Transform::default()
            };
            // Every fourth flows, to one end's middle, sharing its field.
            let flow = i % 4 >= 2;
            let agent = NavAgent {
                destination: Some(Vec3::new(to, 0.0, if flow { 0.0 } else { z })),
                speed: 4.0,
                radius: 0.3,
                flow,
                ..NavAgent::default()
            };
            world.spawn((placed, agent));
        }
        self.factory.attach(world);
        self.colony.attach(world);
        // After the types the ticks spawn register, as a game loads mods.
        let own = GameMod {
            manifest: MANIFEST,
            files: &[
                ("data.luau", DATA),
                ("heard.luau", HEARD),
                ("lines.luau", LINES),
            ],
        };
        let mods = Mods::load_with(cx, Grant::all(), &[own]);
        self.factory.data = mods.data();
        assert_eq!(self.factory.data.len(), 6, "the game's own mod loaded");
        self.mods = Some(mods);
    }
}

/// The test runs the movers' ticks itself, so the layer is its own ticker.
impl Ticker for Movers {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        for command in self.commands.drain(..) {
            match command {
                Command::Speed(speed) => self.speed = speed,
            }
        }
        let speed = self.speed;
        world
            .query_mut::<(&Velocity, &mut Transform)>()
            .par_for_each(|(velocity, transform)| {
                transform.translation += (velocity.0 * speed).as_dvec3();
                if on_a_worker() {
                    ON_WORKERS.fetch_add(1, Ordering::Relaxed);
                } else if AWAITING.swap(false, Ordering::Relaxed) {
                    await_a_worker();
                }
            });
        for (_, velocity) in world.query_mut::<(&Heavy, &mut Velocity)>() {
            velocity.0 = -velocity.0;
        }
        run_scripts::<Ephemeral>(world, tick);
        sparks(world);
        let between = (tick.number % 128) as f32 / 128.0;
        for &fox in &self.blending {
            let set = world.set_param(fox, "speed", 2.0 + 2.5 * between);
            set.expect("a float");
        }
        if tick.number.is_multiple_of(HOPS) {
            for &fox in &self.cutting {
                world.set_param(fox, "hop", true).expect("a trigger");
            }
        }
        if PULLS.contains(&(tick.number % HOPS)) {
            for &fox in &self.fading {
                world.set_param(fox, "next", true).expect("a trigger");
            }
        }
        self.scripts.run(world);
        step_animation(world);
        for &fox in &self.fading {
            let plays = world
                .get::<AnimationPlayer>(fox)
                .map_or(0, |player| player.0.len());
            self.faded = self.faded.max(plays);
        }
        for agent in world.query_mut::<&mut NavAgent>() {
            if let (true, Some(to)) = (agent.arrived, agent.destination) {
                agent.destination = Some(Vec3::new(-to.x, to.y, to.z));
                self.turned += 1;
            }
            self.corners = self.corners.max(agent.corners.len());
        }
        step_navigation(world);
        self.factory.tick(world, tick);
        self.colony.tick(world, tick);
        if let Some(mods) = &mut self.mods {
            mods.run(world);
        }
    }
}

/// Runs `count` ticks from `number`, queuing a command every 8th and hashing the world after each.
fn ticks(movers: &mut Movers, cx: &mut Context, number: &mut u64, count: u64) {
    for _ in 0..count {
        if number.is_multiple_of(8) {
            let speed = (*number % 5) as f32;
            movers.commands.push(Command::Speed(speed));
        }
        cx.world_mut().start_tick(Tick { number: *number });
        movers.tick(cx.world_mut(), Tick { number: *number });
        black_box(cx.world().hash());
        *number += 1;
    }
}

/// Parents with a child each. Every tick despawns the oldest `REPLACED` and spawns as many anew.
struct Churn {
    roots: VecDeque<Entity>,
}

impl Churn {
    fn new(world: &mut World) -> Self {
        let mut churn = Self {
            roots: VecDeque::with_capacity(SUBTREES),
        };
        for _ in 0..SUBTREES {
            churn.spawn(world);
        }
        churn
    }

    fn spawn(&mut self, world: &mut World) {
        let root = world.spawn(Transform::default());
        let child = world.spawn(Transform::default());
        world.set_parent(child, Some(root)).expect("both alive");
        self.roots.push_back(root);
    }

    fn tick(&mut self, world: &mut World) {
        for _ in 0..REPLACED {
            let oldest = self.roots.pop_front().expect("a full pool");
            world.despawn(oldest).expect("alive");
            self.spawn(world);
        }
    }
}

/// How long a pool thread holds its job, for the ticks' thread to sleep. Used where the OS's view
/// of the thread isn't read ([`asleep`]). A waiting thread sleeps after 33 rounds of looking.
#[cfg(not(target_os = "macos"))]
const NAP: Duration = Duration::from_millis(100);

/// Has the ticks' thread sleep in the job system, like it does when a wait for another thread's
/// job drags on.
///
/// On macOS its first sleep allocates, because std makes the condition variable then. The counted
/// ticks mustn't catch that. The ticks' thread runs one job and waits for the other. A pool thread
/// holds the other job until the ticks' thread sleeps ([`asleep`]).
fn sleep_the_ticks_thread() {
    let ticks_thread = this_thread();
    let taken = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(10);
    let done = gg_engine::jobs::in_order(vec![false, true], &|offered| {
        if !offered {
            // The ticks' thread's: until a pool thread has the other.
            while !taken.load(Ordering::Relaxed) && Instant::now() < deadline {
                thread::yield_now();
            }
            return taken.load(Ordering::Relaxed);
        }
        on_a_worker() && {
            taken.store(true, Ordering::Relaxed);
            asleep(ticks_thread, deadline)
        }
    });
    assert!(done[0], "no pool thread took a job in 10 s");
    assert!(done[1], "the ticks' thread didn't sleep in 10 s");
}

/// The calling thread in the form [`asleep`] reads: its Mach port.
#[cfg(target_os = "macos")]
fn this_thread() -> libc::mach_port_t {
    // SAFETY: `pthread_self` is the calling thread, alive as the call runs. The port isn't a new
    // right, so there's none to free.
    unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) }
}

/// Waits until the OS shows `thread` blocked for 10 ms running: asleep on a condition variable, not
/// held a moment by a lock. Returns false at `deadline`.
#[cfg(target_os = "macos")]
fn asleep(thread: libc::mach_port_t, deadline: Instant) -> bool {
    let mut since = None;
    while Instant::now() < deadline {
        if waiting(thread) {
            let since = *since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(10) {
                return true;
            }
        } else {
            since = None;
        }
        thread::sleep(Duration::from_millis(1));
    }
    false
}

/// Whether the OS shows `thread` blocked.
#[cfg(target_os = "macos")]
fn waiting(thread: libc::mach_port_t) -> bool {
    // SAFETY: all zeros is a `thread_basic_info`, a struct of integers.
    let mut info: libc::thread_basic_info = unsafe { std::mem::zeroed() };
    let mut count = libc::THREAD_BASIC_INFO_COUNT;
    // SAFETY: `info` has room for the `count` words of `THREAD_BASIC_INFO` the kernel writes.
    // `thread` is the ticks' thread, which runs as long as the process.
    let result = unsafe {
        libc::thread_info(
            thread,
            libc::THREAD_BASIC_INFO as libc::thread_flavor_t,
            (&raw mut info).cast(),
            &mut count,
        )
    };
    result == libc::KERN_SUCCESS && info.run_state == libc::TH_STATE_WAITING
}

/// On other OSes a first sleep allocates nothing and the OS's view isn't read, so the ID stands in.
#[cfg(not(target_os = "macos"))]
fn this_thread() -> thread::ThreadId {
    thread::current().id()
}

/// Holds for [`NAP`]. On other OSes a sleep the counted ticks catch allocates nothing.
#[cfg(not(target_os = "macos"))]
fn asleep(_: thread::ThreadId, _: Instant) -> bool {
    thread::sleep(NAP);
    true
}

/// Checks that the job system's other threads' allocations are counted. A pass whose rows allocate
/// once each on those threads must count at least that many. The ticks' thread holds its rows
/// until another thread has taken one.
fn workers_are_counted(world: &mut World) {
    let elsewhere = AtomicU64::new(0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let counted = allocations(|| {
        world.query_mut::<&Velocity>().par_for_each(|_| {
            if on_a_worker() {
                elsewhere.fetch_add(1, Ordering::Relaxed);
                black_box(Box::new(0u8));
            } else {
                while elsewhere.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
                    thread::yield_now();
                }
            }
        });
    })
    .allocations;
    let elsewhere = elsewhere.into_inner();
    assert!(
        elsewhere > 0,
        "no row ran on the job system's other threads in 10 s"
    );
    assert!(
        counted >= elsewhere,
        "counted {counted} allocations of the {elsewhere} rows that allocated on the job system's \
         other threads: the counter misses those threads"
    );
}

fn main() {
    if gg_engine::profile::ENABLED {
        panic!(
            "Tracy's client allocates as it records; run the allocation test without the tracy \
             feature"
        );
    }
    let mut cx = Context::seeded(0x5eed);
    let mut movers = Movers {
        commands: Vec::new(),
        speed: 1.0,
        scripts: Scripts::new().expect("Luau starts"),
        fox: None,
        blending: Vec::new(),
        cutting: Vec::new(),
        fading: Vec::new(),
        faded: 0,
        turned: 0,
        corners: 0,
        factory: Factory::default(),
        colony: Colonists::default(),
        mods: None,
    };
    movers.load(&mut cx).expect("loaded");
    movers.attach(&mut cx);
    let mut number = 0;
    for threads in [1, 4] {
        if threads > 1 {
            let threads = NonZeroUsize::new(threads).expect("nonzero");
            gg_engine::jobs::start(threads).expect("the job system's threads start");
            sleep_the_ticks_thread();
        }
        ticks(&mut movers, &mut cx, &mut number, WARM_UP);
        let on = if threads == 1 {
            "one thread"
        } else {
            "four threads"
        };
        ON_WORKERS.store(0, Ordering::Relaxed);
        // So the count covers ticks whose thread waited for jobs the others took.
        AWAITING.store(threads > 1, Ordering::Relaxed);
        let turned = movers.turned;
        movers.corners = 0;
        movers.faded = 0;
        let (woken, near) = (movers.factory.woken, movers.factory.near);
        let (reposted, hauled) = (movers.colony.reposted, movers.colony.hauled(cx.world()));
        let smelted_before: u32 = (movers.factory.smelters.iter())
            .map(|&smelter| cx.world().get::<Machine>(smelter).expect("alive").made)
            .sum();
        let counted = allocations(|| ticks(&mut movers, &mut cx, &mut number, COUNTED));
        assert_eq!(
            counted.allocations, 0,
            "{COUNTED} ticks on {on} allocated {counted}"
        );
        // The count must cover paths planned round the wall's ends.
        assert!(
            movers.turned > turned,
            "no agent was sent back in the {COUNTED} ticks on {on}"
        );
        assert!(
            movers.corners >= 3,
            "the paths of the {COUNTED} ticks on {on} had at most {} corners",
            movers.corners
        );
        // The count must cover a machine fading through three states at once.
        assert!(
            movers.faded >= 4,
            "the fading foxes of the {COUNTED} ticks on {on} held at most {} plays",
            movers.faded
        );
        // The count must cover machines woken by tick and by their input, and the index's queries.
        assert!(movers.factory.woken > woken, "no machine woke on {on}");
        assert!(
            movers.factory.near > near,
            "the index found no machine on {on}"
        );
        // The count must cover colonists' jobs done and posted again, paths found round them.
        assert!(
            movers.colony.reposted > reposted + 10,
            "colonists did {} jobs on {on}",
            movers.colony.reposted - reposted
        );
        // And loads carried both ways between two stocks.
        let hauled = movers.colony.hauled(cx.world()) - hauled;
        assert!(hauled >= 2, "colonists brought {hauled} loads on {on}");
        let smelted = |world: &World| {
            let smelters = movers.factory.smelters.iter();
            let made = smelters.map(|&smelter| world.get::<Machine>(smelter).expect("alive").made);
            made.sum::<u32>()
        };
        // The count must cover machines crafting by the data, woken by their input, and a mod's
        // hooks hearing each craft.
        assert!(
            smelted(cx.world()) > smelted_before + CHAINS as u32 * 8,
            "the smelters made {} plates on {on}",
            smelted(cx.world()) - smelted_before
        );
        let heard = (movers.factory.smelters.iter())
            .map(|&smelter| cx.world().get_field(smelter, "Heard", "crafts"))
            .map(|crafts| match crafts.expect("a rider") {
                Value::F64(crafts) => crafts as u32,
                other => panic!("{other:?}"),
            })
            .sum::<u32>();
        assert!(
            heard + CHAINS as u32 >= smelted(cx.world()) && heard > 0,
            "the mod heard {heard} crafts on {on}"
        );
        let woken_by_input = |world: &World| {
            let crafters = movers.factory.crafters[..RINGS].iter();
            crafters
                .map(|&c| world.get::<Crafter>(c).expect("alive").made)
                .sum::<u64>()
        };
        assert!(
            woken_by_input(cx.world()) > 2 * RINGS as u64,
            "input woke no machine on {on}"
        );
        let on_workers = ON_WORKERS.load(Ordering::Relaxed);
        if threads > 1 {
            // The count must cover ticks whose thread waited for jobs the others took.
            assert!(
                on_workers > 0,
                "no row of the {COUNTED} ticks on {on} ran on the job system's other threads"
            );
        }
        println!(
            "{COUNTED} ticks on {on} allocated nothing, {on_workers} of their rows on the job \
             system's other threads"
        );
    }
    let world = cx.world();
    let drifter = world.entities(Some("Drift")).expect("declared").next();
    let ran = world.get_field(drifter.expect("a drifter"), "Drift", "ticks");
    assert_eq!(ran.expect("its count"), Value::F64(number as f64));
    let machines = world.query::<&AnimationStates>();
    let states: Vec<&str> = machines.map(|machine| machine.state.as_str()).collect();
    let count = |state| states.iter().filter(|&&of| of == state).count();
    // The cutting ones are 16 ticks into a hop of 38 ticks: Run's 1.16 seconds at twice its speed.
    assert_eq!(number % HOPS, 16);
    let counted = (count("Move"), count("Hop"));
    assert_eq!(counted, (BLENDING as usize, CUTTING as usize), "{states:?}");
    let pacer = world.entities(Some("Pace")).expect("declared").next();
    let paced = world.get_field(pacer.expect("a pacer"), "Pace", "time");
    let seconds = number as f64 / 64.0;
    assert_eq!(paced.expect("its time"), Value::F64(seconds));
    workers_are_counted(cx.world_mut());
    println!("allocations on the job system's other threads count");

    // A turn of the pool first, because a run's first churn ticks size what its tables keep.
    let mut churn = Churn::new(cx.world_mut());
    for _ in 0..SUBTREES / REPLACED {
        churn.tick(cx.world_mut());
    }
    let counted = allocations(|| {
        for _ in 0..CHURNED {
            churn.tick(cx.world_mut());
        }
    });
    assert_eq!(
        counted.allocations, 0,
        "{CHURNED} ticks that each replaced {REPLACED} of {SUBTREES} parents and their children \
         allocated {counted}"
    );
    println!(
        "{CHURNED} ticks that each replaced {REPLACED} of {SUBTREES} parents and their children \
         allocated nothing"
    );

    // Steady-state shared action queuing (`Binding::Pointer` moving every tick + button toggles)
    // and `World::action_state` reads allocate nothing after warm-up.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SharedAct {
        Aim,
        Fire,
    }
    let mut action_cx = Context::seeded(1);
    let mut actions = Actions::default();
    actions
        .bind_all([
            (SharedAct::Aim, Binding::Pointer),
            (SharedAct::Fire, Binding::Button(Source::Key(Key::Space))),
        ])
        .expect("bound");
    let mut action_ticks = Ticks::each(|world, _| {
        black_box(world.action_state(0, SharedAct::Aim));
        black_box(world.action_state(0, SharedAct::Fire));
    });
    let mut step_actions = |i: u64| {
        let p0 = Event::Pointed {
            at: Vec2::new(i as f32, -(i as f32)),
        };
        let p1 = Event::Pointed {
            at: Vec2::new(i as f32 + 0.5, -(i as f32) - 0.5),
        };
        let fire = Event::Key {
            key: Key::Space,
            pressed: i.is_multiple_of(2),
            repeat: false,
        };
        actions.event_shared(&mut action_cx, &p0, |_| {});
        actions.event_shared(&mut action_cx, &fire, |_| {});
        actions.event_shared(&mut action_cx, &p1, |_| {});
        action_cx.tick_with(&mut action_ticks, Tick { number: i });
    };
    for i in 0..8 {
        step_actions(i);
    }
    let counted = allocations(|| {
        for i in 8..8 + COUNTED {
            step_actions(i);
        }
    });
    assert_eq!(
        counted.allocations, 0,
        "{COUNTED} ticks with shared pointer and button actions allocated {counted}"
    );
    println!("{COUNTED} ticks with shared pointer and button actions allocated nothing");
}
