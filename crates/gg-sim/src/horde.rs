//! Hordes: tens of thousands of foes that seek a target, keep apart, touch it, take hits, die and
//! drop pickups, without a physics body each.
//!
//! A rapier body for each foe costs too much for a horde (see [`Bullet2D`](crate::Bullet2D)'s
//! numbers). A horde's foes are [`Swarmer2D`]s instead: circles in the XY plane that a uniform grid
//! keeps apart, and that bullets, [`Strike2D`]s and [`strike_swarm`] find in the same grid.
//! [`SwarmSpawner2D`]s spawn them round a view's edge, [`Pickup2D`]s fly to [`Collector2D`]s, and
//! the world's [`Horde2D`] says what the last step cost.
//!
//! [`step_physics`](crate::step_physics) steps them. Everything goes in the order of entity IDs,
//! and the arithmetic is plain `f32`, square roots and libm's, so peers and replays step alike.

use std::time::{Duration, Instant};

use gg_core::math::{Vec2, libm};
use tracing::warn;

use crate::codes;
use crate::ecs::{Mut, PrefabCopies, Spawns, Writable, splitmix64};
use crate::navigation::near::Grid;
use crate::navigation::{HordeFlows, Navigation};
use crate::{Component, Entity, EntityId, Prefab, PrefabRoot, Reflect, Tick, Transform, World};

/// How much of a tick's overlap between two swarmers their separation undoes, each.
const SEPARATE: f32 = 0.25;

/// How much of a swarmer's knockback is left after each tick.
const KEEP: f32 = 0.85;

/// The most instances of a prefab the world holds for a spawner's instance to drop one more as it
/// dies, or its spawners' most `most` where that's more ([`Horde2D::drops`]).
///
/// It's far past the pickups a fair game leaves lying, whatever its spawners' `most`. It ends the
/// drops of a swarm that dies each tick, which would fill memory where nothing collects them.
const MOST_DROPS: u32 = 1 << 16;

/// The fastest a swarmer goes, as a multiple of its speed with its knockback left out.
const FASTEST: f32 = 3.0;

/// How far apart, as a share of their radii's sum, two swarmers touch for heaping.
const TOUCH: f32 = 1.1;

/// How far past its reach a swarmer heaps on another, in its radii times the square root of the
/// swarmers seeking its target: some 1.5 times as far as a packed disc of them reaches.
const HEAP: f32 = 1.5;

/// No index, in a list of indices.
const NONE: u32 = u32::MAX;

/// A foe of a horde: a circle in the XY plane that seeks its target and keeps apart from the
/// others.
///
/// [`step_physics`](crate::step_physics) moves it first in each tick, before characters and
/// bullets. Each step:
///
/// - It heads for its `target` at `speed`: straight at it, or with `flow` round the walls of the
///   world's flat navmesh ([`NavMeshVolume2D`](crate::NavMeshVolume2D)).
/// - Swarmers overlapping push apart, a share of the overlap each tick.
/// - It stops heading for its target once heaped: within `reach` of it, or touching a heaped
///   swarmer nearer it, while near enough the target for the crowd seeking it to reach it. So a
///   crowd round a still target settles without crushing, and doesn't trail far behind.
/// - While within `reach`, it touches its target each `every` ticks: it sends the target the
///   event `SwarmContact` ([`SwarmContact`]).
/// - It moves by that velocity and its knockback, `push`, which then fades.
///
/// Bullets ([`Bullet2D`](crate::Bullet2D)) and strikes ([`Strike2D`], [`strike_swarm`]) hit it as
/// if it were a collider whose groups are `membership` and `filter`. Each hit takes its damage
/// from `health` and pushes it. A swarmer whose `health` is 0 as a step ends dies: it despawns,
/// and an instance of its `drop` takes its place. With `events`, its hits send it `SwarmHit`, and
/// its death sends the last hit's attacker `SwarmKill`, each a [`SwarmHit`].
///
/// A swarmer under a parent doesn't move and isn't hit.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Swarmer2D {
    /// What it seeks: none to stand.
    pub target: Option<Entity>,
    /// Its speed, in units a second.
    #[reflect(min = 0.0, default = 2.0)]
    pub speed: f32,
    /// Its circle's radius, which keeps others off and which hits strike, in units.
    #[reflect(min = 0.0, default = 0.25)]
    pub radius: f32,
    /// How near its target's middle its own comes to touch it, in units.
    #[reflect(min = 0.0, default = 0.5)]
    pub reach: f32,
    /// Its health: it dies at the step that leaves it 0.
    #[reflect(default = 1)]
    pub health: u32,
    /// What its touches are worth, for its game, such as damage. Contacts carry it.
    #[reflect(default = 1)]
    pub damage: u32,
    /// Ticks from a touch to the next.
    #[reflect(min = 1, default = 32)]
    pub every: u32,
    /// Ticks until it may touch again.
    pub cooldown: u32,
    /// How fast a bullet's hit pushes it along the bullet's way, in units a second.
    pub knockback: f32,
    /// How fast hits push it now, in units a second. It fades each tick.
    pub push: Vec2,
    /// Its velocity at the last step, knockback left out, in units a second.
    pub velocity: Vec2,
    /// Whether it heads round walls by a flow field, instead of straight.
    pub flow: bool,
    /// Whether it stood heaped at the last step, not heading for its target.
    pub heaped: bool,
    /// What it leaves where it dies, such as a pickup: none for nothing. A spawner's instance
    /// leaves it only while the world holds fewer than 65,536 of it, or than the most `most` of its
    /// spawners where that's more.
    pub drop: Option<Prefab>,
    /// The groups it's in, as a collider's.
    #[reflect(default = u32::MAX)]
    pub membership: u32,
    /// The groups it meets, as a collider's filter.
    #[reflect(default = u32::MAX)]
    pub filter: u32,
    /// Whether its hits and death send events. Each event allocates, so a crowd of thousands
    /// leaves it off.
    pub events: bool,
}

impl Default for Swarmer2D {
    fn default() -> Self {
        Self {
            target: None,
            speed: 2.0,
            radius: 0.25,
            reach: 0.5,
            health: 1,
            damage: 1,
            every: 32,
            cooldown: 0,
            knockback: 0.0,
            push: Vec2::ZERO,
            velocity: Vec2::ZERO,
            flow: false,
            heaped: false,
            drop: None,
            membership: u32::MAX,
            filter: u32::MAX,
            events: false,
        }
    }
}

impl Component for Swarmer2D {
    /// What its `drop` makes as it dies: an instance of the prefab, with what the instance's own
    /// swarmers drop and its spawners make, as a spawner counts its instances. So a swarmer a mod
    /// spawns counts its drop, which a death makes later without a count.
    fn made_bytes(&self, world: &World) -> u64 {
        self.drop.map_or(0, |drop| world.spawned_bytes(drop, 1))
    }

    fn makes() -> bool {
        true
    }

    /// Its `drop`, which a prefab's measure counts by what the drop reaches.
    fn spawns(&self) -> Spawns {
        self.drop.map_or(Spawns::Nothing, Spawns::Dropped)
    }
}

impl Writable for Swarmer2D {}

/// A hit on a [`Swarmer2D`], as the events `SwarmHit` and `SwarmKill` carry it and
/// [`Horde2D::hits`] lists it.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct SwarmHit {
    /// The swarmer hit.
    pub swarmer: Entity,
    /// What hit it: a bullet's owner, a strike's entity, or none.
    pub by: Option<Entity>,
    /// Where the swarmer's middle was, in the world's space.
    pub point: Vec2,
    /// The hit's damage.
    pub damage: u32,
    /// How fast the hit pushed it, in units a second.
    pub push: Vec2,
}

/// What a [`Swarmer2D`] touching its target sends the target, as the event `SwarmContact`.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct SwarmContact {
    /// The swarmer.
    pub swarmer: Entity,
    /// Where the swarmer's middle was, in the world's space.
    pub point: Vec2,
    /// The swarmer's `damage`.
    pub damage: u32,
}

/// Hits the [`Swarmer2D`]s within `radius` of its entity's middle every `every` ticks: an aura
/// round a hero, or an orbiting blade as a turning parent's child.
///
/// [`step_physics`](crate::step_physics) strikes after swarmers move. A swarmer is within when
/// its circle reaches into the strike's. Each hit takes `damage` from its health and pushes it
/// away from the strike's middle at `knockback`. Its groups meet swarmers' as bullets' do.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Strike2D {
    /// Whether it strikes: a game sets it, such as while a weapon is out.
    #[reflect(default = true)]
    pub active: bool,
    /// How far from its middle it reaches, in units.
    #[reflect(min = 0.0, default = 1.0)]
    pub radius: f32,
    /// What each hit takes from a swarmer's health.
    #[reflect(default = 1)]
    pub damage: u32,
    /// Ticks from a strike to the next.
    #[reflect(min = 1, default = 16)]
    pub every: u32,
    /// Ticks until it may strike again. It counts down whether active or not.
    pub wait: u32,
    /// How fast a hit pushes a swarmer away from its middle, in units a second.
    pub knockback: f32,
    /// The groups it's in, as a bullet's.
    #[reflect(default = u32::MAX)]
    pub membership: u32,
    /// The groups it meets, as a bullet's.
    #[reflect(default = u32::MAX)]
    pub filter: u32,
}

impl Default for Strike2D {
    fn default() -> Self {
        Self {
            active: true,
            radius: 1.0,
            damage: 1,
            every: 16,
            wait: 0,
            knockback: 0.0,
            membership: u32::MAX,
            filter: u32::MAX,
        }
    }
}

/// Spawns instances of a [`Swarmer2D`]'s prefab round the edge of a rectangle about an entity,
/// such as just past a view's edge round its hero.
///
/// [`step_physics`](crate::step_physics) spawns first in each tick. `due` grows by `rate` a second,
/// and each spawn takes 1 from it, while the world holds fewer than `most` swarmers, or instances
/// of the spawners' prefabs where those are more. An instance keeps its [`PrefabRoot`], which
/// scripts can't take away, so it counts though it holds no `Swarmer2D` or loses it. At the cap,
/// `due` empties. Each spawn is at a point along the rectangle's edge that `seed` picks, at the
/// spawner's own z, and seeks `around`.
///
/// A prefab of one entity spawns as a copy of its root, which reads the prefab once and
/// allocates nothing after. A prefab of more allocates for each instance ([`Prefab::spawn`]).
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct SwarmSpawner2D {
    /// What it spawns: none for nothing.
    pub prefab: Option<Prefab>,
    /// Spawns a second.
    #[reflect(min = 0.0, default = 10.0)]
    pub rate: f32,
    /// The most swarmers the world holds for it to spawn.
    #[reflect(default = 1000)]
    pub most: u32,
    /// What its spawns surround and seek: none for itself, seeking nothing.
    pub around: Option<Entity>,
    /// Half the rectangle's width and height, in units.
    #[reflect(min = 0.0, default = Vec2::new(10.0, 6.0))]
    pub edge: Vec2,
    /// Spawns owed: `rate` adds to it and each spawn takes 1.
    pub due: f32,
    /// The state of the draws that pick spawns' places.
    pub seed: u64,
}

impl Default for SwarmSpawner2D {
    fn default() -> Self {
        Self {
            prefab: None,
            rate: 10.0,
            most: 1000,
            around: None,
            edge: Vec2::new(10.0, 6.0),
            due: 0.0,
            seed: 0,
        }
    }
}

impl Component for SwarmSpawner2D {
    /// The swarmers it keeps the world to, where its prefab's are swarmers: its `most` instances
    /// of its prefab and what they drop, with those of the spawners its instances reach, each
    /// prefab at the most `most` of its spawners, or fewer where all their `most`s bound them.
    /// None at a `most` of 0.
    fn made_bytes(&self, world: &World) -> u64 {
        let instances = |prefab| world.spawned_bytes(prefab, self.most);
        self.prefab.map_or(0, instances)
    }

    fn makes() -> bool {
        true
    }

    /// Its prefab, kept to its `most`, which a prefab's measure counts by what the prefab reaches.
    fn spawns(&self) -> Spawns {
        let most = self.most;
        let kept = |prefab| Spawns::Kept { prefab, most };
        self.prefab.map_or(Spawns::Nothing, kept)
    }
}

impl Writable for SwarmSpawner2D {}

/// Something lying in the world, such as a gem, that flies to a [`Collector2D`] that comes near and
/// is collected.
///
/// [`step_physics`](crate::step_physics) moves pickups last in each tick. One lying within a
/// collector's `pull` flies to it at `speed`, the nearest first, and is collected within its
/// `reach`: it despawns, and its `value` adds to the collector's `collected`. One lying counts its
/// `ticks` down, and despawns at 0. A pickup under a parent stays.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Pickup2D {
    /// What collecting it is worth.
    #[reflect(default = 1)]
    pub value: u32,
    /// How fast it flies to its collector, in units a second.
    #[reflect(min = 0.0, default = 12.0)]
    pub speed: f32,
    /// Ticks it lies before it despawns. One spawned with 0 lies until collected.
    pub ticks: u32,
    /// The collector it flies to: none while it lies.
    pub toward: Option<Entity>,
}

impl Default for Pickup2D {
    fn default() -> Self {
        Self {
            value: 1,
            speed: 12.0,
            ticks: 0,
            toward: None,
        }
    }
}

/// Pulls in [`Pickup2D`]s within `pull` of its entity's middle, and collects them within
/// `reach`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Collector2D {
    /// How far from its middle it pulls pickups in, in units.
    #[reflect(min = 0.0, default = 3.0)]
    pub pull: f32,
    /// How far from its middle it collects them, in units.
    #[reflect(min = 0.0, default = 0.5)]
    pub reach: f32,
    /// The values of the pickups it collected, summed.
    pub collected: u32,
}

impl Default for Collector2D {
    fn default() -> Self {
        Self {
            pull: 3.0,
            reach: 0.5,
            collected: 0,
        }
    }
}

/// A swarmer, as a step works on it.
#[derive(Clone, Copy)]
struct Body {
    entity: Entity,
    /// Its middle across, as it moved this step.
    at: Vec2,
    /// Its middle's z, which drops take.
    z: f64,
    radius: f32,
    speed: f32,
    reach: f32,
    /// Its target, by its index in the step's targets; [`NONE`] for none.
    target: u32,
    /// Its distance from its target before it moved: infinite without one.
    along: f32,
    /// Where it heads, a unit vector, or zero.
    seek: Vec2,
    velocity: Vec2,
    push: Vec2,
    /// How fast a bullet's hit pushes it.
    knockback: f32,
    /// Its health as this tick's hits leave it.
    health: u32,
    membership: u32,
    filter: u32,
    heaped: bool,
    /// Whether a hit changed its health or push since it moved.
    hit: bool,
    flow: bool,
}

/// A body as its neighbors read it while steering, laid out cell by cell.
#[derive(Clone, Copy)]
struct Near {
    /// Its index among the bodies.
    agent: u32,
    at: Vec2,
    radius: f32,
    along: f32,
    target: u32,
    /// Whether it was heaped at the last step.
    heaped: bool,
    reach: f32,
    /// Whether it's near enough its target to heap on a neighbor.
    heaps: bool,
    /// Its velocity toward its target unless heaped.
    seek: Vec2,
    speed: f32,
}

/// A target, as a step works on it: its entity, where it is across if alive, and how many
/// swarmers seek it.
#[derive(Clone, Copy)]
struct Target {
    entity: Entity,
    at: Option<Vec2>,
    seekers: u32,
}

/// The world's horde: what its last step cost and hit, and what steps work in.
///
/// [`step_physics`](crate::step_physics) gives a world one where it first steps a [`Swarmer2D`],
/// [`SwarmSpawner2D`], [`Strike2D`] or [`Pickup2D`]. A copy keeps only its numbers. The
/// workspaces grow to the crowd and are kept, so steps allocate nothing once they have room.
#[derive(Default)]
pub struct Horde2D {
    swarmers: u32,
    killed: u32,
    time: Duration,
    hits: Vec<SwarmHit>,
    /// This step's swarmers, by ID.
    bodies: Vec<Body>,
    /// The swarmers as the query takes them, and their IDs and indices there, sorted: sorting
    /// these keys moves less than sorting the bodies.
    taken: Vec<Body>,
    keys: Vec<(EntityId, u32)>,
    /// Each body's index by its entity's slot; [`NONE`] for none.
    by_slot: Vec<u32>,
    targets: Vec<Target>,
    grid: Grid,
    /// The bodies cell by cell, and their velocities and heaping, as steering reads and sets
    /// them.
    near: Vec<Near>,
    steered: Vec<(Vec2, bool)>,
    /// The widest swarmer's radius this step.
    widest: f32,
    /// Workspaces of a step: indices or slots, entities by ID, collectors with their places,
    /// pulls and reaches, and pickups gone with their collectors and values.
    found: Vec<u32>,
    listed: Vec<(EntityId, Entity)>,
    collectors: Vec<(Entity, Vec2, f32, f32)>,
    gone: Vec<(Option<EntityId>, Entity, u32, u32)>,
    copies: PrefabCopies,
    flows: HordeFlows,
    /// The prefabs that failed to spawn, warned of once each.
    refused: Vec<Prefab>,
    /// The spawners' prefabs this step, sorted; each prefab a death of this step drops, with its
    /// instances in the world; and each prefab of the swarmers dying with a drop, with the most
    /// `most` of its spawners.
    prefabs: Vec<Prefab>,
    dropped: Vec<(Prefab, u32)>,
    mosts: Vec<(Prefab, u32)>,
    /// A test's cap in place of `MOST_DROPS`.
    #[cfg(any(test, feature = "testing"))]
    most_drops: Option<u32>,
}

#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub trait Horde2DInternal: crate::sealed::Sealed {
    /// Caps a step's drop spawns across the world, in place of `MOST_DROPS`.
    fn set_most_drops(&mut self, most: Option<u32>);
}

#[cfg(any(test, feature = "testing"))]
impl Horde2DInternal for Horde2D {
    fn set_most_drops(&mut self, most: Option<u32>) {
        self.most_drops = most;
    }
}

impl Clone for Horde2D {
    fn clone(&self) -> Self {
        Self {
            swarmers: self.swarmers,
            killed: self.killed,
            time: self.time,
            ..Self::default()
        }
    }

    /// Keeps its own workspaces.
    fn clone_from(&mut self, source: &Self) {
        self.swarmers = source.swarmers;
        self.killed = source.killed;
        self.time = source.time;
        self.hits.clear();
        self.bodies.clear();
    }
}

impl Horde2D {
    /// How many swarmers the last step moved.
    pub fn swarmers(&self) -> u32 {
        self.swarmers
    }

    /// How many swarmers died at the last step.
    pub fn killed(&self) -> u32 {
        self.killed
    }

    /// How long the last step took, spawning, moving, striking and collecting, without bullets'
    /// sweeps, which are physics'.
    pub fn time(&self) -> Duration {
        self.time
    }

    /// The last step's hits, in the order they hit: strikes', then bullets'.
    pub fn hits(&self) -> &[SwarmHit] {
        &self.hits
    }
}

/// Whether `world` has a component of type `T` on any entity.
fn any<T: Component>(world: &World) -> bool {
    world.query::<&T>().next().is_some()
}

/// Spawns, moves and strikes `world`'s horde, before characters and bullets move.
pub(crate) fn step(world: &mut World) {
    let held = any::<Swarmer2D>(world)
        || any::<SwarmSpawner2D>(world)
        || any::<Strike2D>(world)
        || any::<Pickup2D>(world);
    if !held {
        if let Some(horde) = world.resource_mut::<Horde2D>() {
            (horde.swarmers, horde.killed) = (0, 0);
            horde.hits.clear();
            horde.bodies.clear();
        }
        return;
    }
    let _zone = gg_core::zone!();
    let start = Instant::now();
    if world.resource::<Horde2D>().is_none() {
        world.insert_resource(Horde2D::default());
    }
    world.resource_scope(|world, horde: &mut Horde2D| {
        horde.hits.clear();
        horde.spawn(world);
        horde.gather(world);
        horde.head(world);
        horde.steer();
        horde.touch(world);
        horde.move_bodies(world);
        horde.strike(world);
        horde.time = start.elapsed();
    });
}

/// Kills the swarmers the tick's hits left without health, then moves and collects pickups.
pub(crate) fn settle(world: &mut World) {
    if world.resource::<Horde2D>().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let start = Instant::now();
    world.resource_scope(|world, horde: &mut Horde2D| {
        horde.die(world);
        horde.collect(world);
        horde.time += start.elapsed();
    });
}

impl Horde2D {
    /// Spawns what each [`SwarmSpawner2D`] owes, the spawners in ID order.
    ///
    /// They count the world's swarmers, or the instances of their prefabs where those are more:
    /// each instance keeps its [`PrefabRoot`], which scripts can't take away, though it holds no
    /// `Swarmer2D` or loses it.
    fn spawn(&mut self, world: &mut World) {
        let mut count: u32 = 0;
        if let Some(swarmer) = world.component::<Swarmer2D>() {
            count = world.rows_of(swarmer) as u32;
        }
        list::<SwarmSpawner2D>(world, &mut self.listed);
        self.prefabs.clear();
        for &(_, entity) in &self.listed {
            let spawner = world.get::<SwarmSpawner2D>(entity).expect("listed");
            self.prefabs.extend(spawner.prefab);
        }
        // Sorted, so each instance costs a search, however many prefabs the spawners spawn.
        self.prefabs.sort_unstable();
        self.prefabs.dedup();
        if !self.prefabs.is_empty() {
            let roots = world.query::<&PrefabRoot>();
            let spawned = roots.filter(|root| self.prefabs.binary_search(&root.0).is_ok());
            count = count.max(spawned.count() as u32);
        }
        for at in 0..self.listed.len() {
            let entity = self.listed[at].1;
            let spawner = *world.get::<SwarmSpawner2D>(entity).expect("listed");
            let rate = non_negative(spawner.rate);
            let mut due = non_negative(spawner.due) + rate * Tick::SECONDS;
            let mut seed = spawner.seed;
            let edge = Vec2::new(non_negative(spawner.edge.x), non_negative(spawner.edge.y));
            let center = spawner
                .around
                .or(Some(entity))
                .and_then(|of| place(world, of))
                .filter(|at| at.is_finite());
            let own = world
                .global_transform(entity)
                .map(|placed| placed.matrix.translation);
            let z = own.map_or(0.0, |own| if own.z.is_finite() { own.z } else { 0.0 });
            if let (Some(prefab), Some(center)) = (spawner.prefab, center) {
                while due >= 1.0 && count < spawner.most {
                    due -= 1.0;
                    let on_rim = on_edge(edge, &mut seed);
                    let at = (center + on_rim).as_dvec2().extend(z);
                    if !at.is_finite() {
                        break;
                    }
                    match world.spawn_copy(&mut self.copies, prefab, at) {
                        Ok(spawned) => {
                            count += 1;
                            if let Some(swarmer) = world.get_mut::<Swarmer2D>(spawned)
                                && spawner.around.is_some()
                            {
                                swarmer.target = spawner.around;
                            }
                        }
                        Err(error) => {
                            refuse(&mut self.refused, world, entity, prefab, &error);
                            break;
                        }
                    }
                }
            }
            if count >= spawner.most || !due.is_finite() {
                due = 0.0;
            }
            let kept = world.get_mut::<SwarmSpawner2D>(entity).expect("listed");
            (kept.due, kept.seed) = (due, seed);
        }
    }

    /// Takes in the swarmers, by ID, and their targets.
    fn gather(&mut self, world: &World) {
        self.taken.clear();
        self.keys.clear();
        self.targets.clear();
        self.widest = 0.0;
        for (entity, swarmer, transform) in world.query::<(Entity, &Swarmer2D, &Transform)>() {
            if matches!(world.parent(entity), Ok(Some(_))) {
                continue;
            }
            let target = match swarmer.target {
                Some(target) => target_index(&mut self.targets, world, target),
                None => NONE,
            };
            if let Some(target) = self.targets.get_mut(target as usize) {
                target.seekers += 1;
            }
            let at = transform.translation;
            let radius = non_negative(swarmer.radius);
            let speed = non_negative(swarmer.speed);
            let reach = non_negative(swarmer.reach);
            let push = if swarmer.push.is_finite() {
                swarmer.push
            } else {
                Vec2::ZERO
            };
            let knockback = if swarmer.knockback.is_finite() {
                swarmer.knockback
            } else {
                0.0
            };
            self.widest = most(self.widest, radius);
            let id = world.id(entity).expect("found alive");
            self.keys.push((id, self.taken.len() as u32));
            self.taken.push(Body {
                entity,
                at: Vec2::new(at.x as f32, at.y as f32),
                z: at.z,
                radius,
                speed,
                reach,
                target,
                along: f32::INFINITY,
                seek: Vec2::ZERO,
                velocity: Vec2::ZERO,
                push,
                knockback,
                health: swarmer.health,
                membership: swarmer.membership,
                filter: swarmer.filter,
                heaped: swarmer.heaped,
                hit: false,
                flow: swarmer.flow,
            });
        }
        self.keys.sort_unstable();
        let taken = &self.taken;
        self.bodies.clear();
        (self.bodies).extend(self.keys.iter().map(|&(_, index)| taken[index as usize]));
        self.swarmers = self.bodies.len() as u32;
        self.by_slot.clear();
        self.by_slot.resize(world.slots(), NONE);
        for (index, body) in self.bodies.iter().enumerate() {
            self.by_slot[body.entity.slot()] = index as u32;
        }
        self.fill();
    }

    /// Fills the grid with the bodies where they are.
    fn fill(&mut self) {
        let bodies = &self.bodies;
        // Wide enough that the neighbors a swarmer touches are in the cells next to its own.
        let size = 2.0 * TOUCH * self.widest;
        self.grid.fill(bodies.len(), |index| bodies[index].at, size);
    }

    /// Sets each body's way to its target, and its distance from it.
    fn head(&mut self, world: &mut World) {
        let flows = self
            .bodies
            .iter()
            .any(|body| body.flow && body.target != NONE);
        if flows {
            crate::navigation::refresh(world);
        }
        let navigation = world.resource::<Navigation>().filter(|_| flows);
        self.flows.begin();
        for body in &mut self.bodies {
            let Some(goal) = self
                .targets
                .get(body.target as usize)
                .and_then(|target| target.at)
            else {
                continue;
            };
            let toward = goal - body.at;
            let distance = toward.length();
            body.along = distance;
            if !(distance > 0.0 && distance.is_finite()) {
                continue;
            }
            body.seek = toward / distance;
            if body.flow
                && let Some(navigation) = navigation
                && let Some(way) = self.flows.way(navigation, goal, body.at)
            {
                body.seek = way;
            }
        }
        self.flows.end();
    }

    /// Sets each body's velocity: toward its target unless heaped, and away from those it
    /// overlaps.
    ///
    /// Each body reads the others as they were before any moved, so the order bodies are taken
    /// in doesn't change the result, and the job system's threads share them. They're taken cell
    /// by cell, and read their neighbors from a copy laid out cell by cell.
    fn steer(&mut self) {
        let Self {
            bodies,
            grid,
            targets,
            near,
            steered,
            ..
        } = self;
        near.clear();
        for &agent in grid.order() {
            let body = &bodies[agent as usize];
            let seekers = targets
                .get(body.target as usize)
                .map_or(0, |target| target.seekers);
            let heap = body.reach + HEAP * body.radius * (seekers as f32).sqrt();
            near.push(Near {
                agent,
                at: body.at,
                radius: body.radius,
                along: body.along,
                target: body.target,
                heaped: body.heaped,
                reach: body.reach,
                heaps: body.along <= heap,
                seek: if body.target == NONE {
                    Vec2::ZERO
                } else {
                    body.seek * body.speed
                },
                speed: body.speed,
            });
        }
        steered.clear();
        steered.resize(near.len(), (Vec2::ZERO, false));
        let (near, grid) = (&*near, &*grid);
        split(steered, 0, &|place, out| {
            *out = steer_one(near, grid, place)
        });
        for (body, &(velocity, heaped)) in near.iter().zip(steered.iter()) {
            let body = &mut bodies[body.agent as usize];
            (body.velocity, body.heaped) = (velocity, heaped);
        }
    }

    /// Sends each target the touches of the swarmers within reach and cooled down, in ID order.
    fn touch(&mut self, world: &mut World) {
        for index in 0..self.bodies.len() {
            let body = self.bodies[index];
            if body.target == NONE || body.along > body.reach {
                continue;
            }
            let target = self.targets[body.target as usize].entity;
            let swarmer = world.get_mut::<Swarmer2D>(body.entity).expect("gathered");
            if swarmer.cooldown > 0 {
                continue;
            }
            swarmer.cooldown = swarmer.every.max(1);
            let contact = SwarmContact {
                swarmer: body.entity,
                point: body.at,
                damage: swarmer.damage,
            };
            // The target is alive: it was placed this tick.
            world.send(target, "SwarmContact", &contact).expect("alive");
        }
    }

    /// Moves each body by its velocity and knockback, and writes its state back.
    fn move_bodies(&mut self, world: &mut World) {
        let dt = Tick::SECONDS;
        let Self {
            bodies, by_slot, ..
        } = self;
        let moving = world.query_mut::<(Entity, &mut Swarmer2D, &mut Transform)>();
        for (entity, swarmer, transform) in moving {
            let Some(&index) = by_slot.get(entity.slot()).filter(|&&index| index != NONE) else {
                continue;
            };
            let body = &mut bodies[index as usize];
            let way = (body.velocity + body.push) * dt;
            if way.is_finite() {
                transform.translation.x += f64::from(way.x);
                transform.translation.y += f64::from(way.y);
                body.at += way;
            }
            body.push *= KEEP;
            if !body.push.is_finite() || body.push.length_squared() < 1.0e-6 {
                body.push = Vec2::ZERO;
            }
            swarmer.velocity = body.velocity;
            swarmer.push = body.push;
            swarmer.heaped = body.heaped;
            swarmer.cooldown = swarmer.cooldown.saturating_sub(1);
        }
        self.fill();
    }

    /// Strikes with each [`Strike2D`] that's due, in ID order.
    fn strike(&mut self, world: &mut World) {
        list::<Strike2D>(world, &mut self.listed);
        for at in 0..self.listed.len() {
            let entity = self.listed[at].1;
            let strike = world.get_mut::<Strike2D>(entity).expect("listed");
            strike.wait = strike.wait.saturating_sub(1);
            if !strike.active || strike.wait > 0 {
                continue;
            }
            strike.wait = strike.every.max(1);
            let strike = *strike;
            if !(strike.radius.is_finite() && strike.radius >= 0.0) {
                continue;
            }
            let Some(middle) = place(world, entity).filter(|at| at.is_finite()) else {
                continue;
            };
            let knockback = if strike.knockback.is_finite() {
                strike.knockback
            } else {
                0.0
            };
            let Self {
                bodies,
                grid,
                found,
                hits,
                widest,
                ..
            } = self;
            found.clear();
            grid.around(middle, strike.radius + *widest, |index| {
                let body = &bodies[index];
                let within = strike.radius + body.radius;
                let meets = (strike.membership & body.filter) != 0
                    && (body.membership & strike.filter) != 0;
                if meets && body.health > 0 && body.at.distance_squared(middle) <= within * within {
                    found.push(index as u32);
                }
            });
            found.sort_unstable();
            for &index in found.iter() {
                let body = &mut bodies[index as usize];
                let away = body.at - middle;
                let distance = away.length();
                let way = if distance > 0.0 && distance.is_finite() {
                    away / distance
                } else {
                    Vec2::ZERO
                };
                let push = way * knockback;
                let push = if push.is_finite() { push } else { Vec2::ZERO };
                hits.push(hit(body, Some(entity), strike.damage, push));
            }
        }
    }

    /// The first swarmer a circle of `radius` sweeping from `from` along `way` meets, and the
    /// share of `way` it meets it at: for bullets, which fly after swarmers move.
    ///
    /// It meets those whose groups meet `membership` and `filter`, except `owner`, that still
    /// have health. Of two met at once, the first by ID.
    pub(crate) fn sweep(
        &self,
        (from, way, radius): (Vec2, Vec2, f32),
        (membership, filter): (u32, u32),
        owner: Option<Entity>,
    ) -> Option<(usize, f32)> {
        if self.bodies.is_empty()
            || !(from.is_finite() && way.is_finite() && radius.is_finite() && radius >= 0.0)
        {
            return None;
        }
        let middle = from + way * 0.5;
        let reach = way.length() * 0.5 + radius + self.widest;
        let mut first: Option<(usize, f32)> = None;
        self.grid.around(middle, reach, |index| {
            let body = &self.bodies[index];
            let meets = (membership & body.filter) != 0 && (body.membership & filter) != 0;
            if !meets || body.health == 0 || Some(body.entity) == owner {
                return;
            }
            let Some(time) = meets_at(from, way, body.at, radius + body.radius) else {
                return;
            };
            let sooner = match first {
                None => true,
                Some((other, then)) => time < then || (time == then && index < other),
            };
            if sooner {
                first = Some((index, time));
            }
        });
        first
    }

    /// Has a bullet of `damage` going at `velocity`, owned by `owner`, hit body `index`, as
    /// [`sweep`](Self::sweep) found it. It pushes the swarmer along the bullet's way at the
    /// swarmer's `knockback`.
    pub(crate) fn shot(
        &mut self,
        index: usize,
        damage: u32,
        velocity: Vec2,
        owner: Option<Entity>,
    ) {
        let body = &mut self.bodies[index];
        let length = velocity.length();
        let way = if length > 0.0 && length.is_finite() {
            velocity / length
        } else {
            Vec2::ZERO
        };
        let push = way * body.knockback;
        let push = if push.is_finite() { push } else { Vec2::ZERO };
        self.hits.push(hit(body, owner, damage, push));
    }

    /// Writes the hit bodies' health and knockback, then despawns those left without health, in
    /// ID order, leaving their drops.
    fn die(&mut self, world: &mut World) {
        self.killed = 0;
        for index in 0..self.bodies.len() {
            let body = self.bodies[index];
            if body.hit
                && let Some(swarmer) = world.get_mut::<Swarmer2D>(body.entity)
            {
                swarmer.health = body.health;
                swarmer.push = body.push;
            }
        }
        for at in 0..self.hits.len() {
            let hit = self.hits[at];
            let body = self.bodies[self.by_slot[hit.swarmer.slot()] as usize];
            let events = world
                .get::<Swarmer2D>(hit.swarmer)
                .is_some_and(|s| s.events);
            if events && body.health > 0 {
                world.send(hit.swarmer, "SwarmHit", &hit).expect("alive");
            }
        }
        for index in 0..self.bodies.len() {
            let body = self.bodies[index];
            let Some(swarmer) = world.get::<Swarmer2D>(body.entity) else {
                continue;
            };
            if swarmer.health > 0 {
                continue;
            }
            let swarmer = *swarmer;
            self.killed += 1;
            if swarmer.events {
                let last = self
                    .hits
                    .iter()
                    .rev()
                    .find(|hit| hit.swarmer == body.entity);
                if let Some(&last) = last
                    && let Some(by) = last.by.filter(|&by| world.contains(by))
                {
                    world.send(by, "SwarmKill", &last).expect("alive");
                }
            }
            let of = world.get::<PrefabRoot>(body.entity).map(|root| root.0);
            let drop_at = if body.at.is_finite() && body.z.is_finite() {
                Some(body.at.as_dvec2().extend(body.z))
            } else {
                world
                    .get::<Transform>(body.entity)
                    .map(|transform| transform.translation)
                    .filter(|at| at.is_finite())
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an entity an earlier despawn took is already gone"
            )]
            let _ = world.despawn(body.entity);
            if let (Some(prefab), Some(at)) = (swarmer.drop, drop_at)
                && self.drops(world, of, prefab)
                && let Err(error) = world.spawn_copy(&mut self.copies, prefab, at)
            {
                refuse(&mut self.refused, world, body.entity, prefab, &error);
            }
        }
        self.dropped.clear();
        self.mosts.clear();
    }

    /// Whether the death of an instance of prefab `of` may drop an instance of `prefab`, counting
    /// it if so: while the world holds fewer instances of `prefab` than [`MOST_DROPS`], or than the
    /// most `most` of the spawners of `of` where that's more. A swarmer no spawner's prefab spawned
    /// drops always.
    ///
    /// Spawners' instances die and come back without end, and their drops may lie until collected,
    /// so a cap holds the drops. The world's measure counts as many of them with their swarmers as
    /// the spawners' `most` ([`World::spawned_bytes`]), and the rest once they lie. Other swarmers
    /// die once each, and each counted its drop while it lived ([`Swarmer2D`]'s `made_bytes`), as a
    /// mod's spawn of it did.
    fn drops(&mut self, world: &World, of: Option<Prefab>, prefab: Prefab) -> bool {
        let Some(of) = of else {
            return true;
        };
        let most = match self.mosts.iter().find(|&&(spawns, _)| spawns == of) {
            Some(&(_, most)) => most,
            None => {
                let spawners = world.query::<&SwarmSpawner2D>();
                let spawning = spawners.filter(|spawner| spawner.prefab == Some(of));
                let most = spawning.map(|spawner| spawner.most).max().unwrap_or(0);
                self.mosts.push((of, most));
                most
            }
        };
        if most == 0 {
            return true;
        }
        let at = match self.dropped.iter().position(|&(of, _)| of == prefab) {
            Some(at) => at,
            None => {
                let roots = world.query::<&PrefabRoot>();
                let instances = roots.filter(|root| root.0 == prefab).count();
                self.dropped.push((prefab, instances as u32));
                self.dropped.len() - 1
            }
        };
        let cap = MOST_DROPS;
        #[cfg(any(test, feature = "testing"))]
        let cap = self.most_drops.unwrap_or(cap);
        let instances = &mut self.dropped[at].1;
        let room = *instances < most.max(cap);
        *instances += u32::from(room);
        room
    }

    /// Flies the pickups within a collector's pull to it, collects those that arrive, and
    /// despawns those that lay too long, collectors and pickups in ID order.
    fn collect(&mut self, world: &mut World) {
        if !any::<Pickup2D>(world) {
            return;
        }
        list::<Collector2D>(world, &mut self.listed);
        let collectors = &mut self.collectors;
        collectors.clear();
        for &(_, entity) in &self.listed {
            let collector = world.get::<Collector2D>(entity).expect("listed");
            if let Some(at) = place(world, entity).filter(|at| at.is_finite()) {
                collectors.push((
                    entity,
                    at,
                    non_negative(collector.pull),
                    non_negative(collector.reach),
                ));
            }
        }
        let children = &mut self.found;
        children.clear();
        for (entity, ..) in world.query::<(Entity, &Pickup2D, &crate::Parent)>() {
            children.push(entity.slot() as u32);
        }
        children.sort_unstable();
        let dt = Tick::SECONDS;
        let gone = &mut self.gone;
        gone.clear();
        // Most pickups lie still, out of every pull, so only those that change are written.
        let pickups = world.query_mut::<(Entity, Mut<Pickup2D>, Mut<Transform>)>();
        for (entity, mut pickup, mut transform) in pickups {
            if children.binary_search(&(entity.slot() as u32)).is_ok() {
                continue;
            }
            let at = transform.translation.truncate().as_vec2();
            let mut toward = pickup
                .toward
                .and_then(|toward| collectors.iter().position(|&(of, ..)| of == toward));
            if toward.is_none() {
                let mut nearest = f32::INFINITY;
                for (index, &(_, middle, pull, _)) in collectors.iter().enumerate() {
                    let distance = at.distance(middle);
                    if distance <= pull && distance < nearest {
                        (nearest, toward) = (distance, Some(index));
                    }
                }
            }
            let flies_to = toward.map(|index| collectors[index].0);
            if pickup.toward != flies_to {
                pickup.toward = flies_to;
            }
            let Some(index) = toward else {
                if pickup.ticks > 0 {
                    pickup.ticks -= 1;
                    if pickup.ticks == 0 {
                        gone.push((None, entity, NONE, 0));
                    }
                }
                continue;
            };
            let (_, middle, _, reach) = collectors[index];
            let way = middle - at;
            let distance = way.length();
            let step = non_negative(pickup.speed) * dt;
            if distance <= reach + step {
                gone.push((None, entity, index as u32, pickup.value));
                continue;
            }
            if distance > 0.0 && distance.is_finite() {
                let moved = way * (step / distance);
                if moved.is_finite() {
                    transform.translation.x += f64::from(moved.x);
                    transform.translation.y += f64::from(moved.y);
                }
            }
        }
        for (id, entity, ..) in gone.iter_mut() {
            *id = world.id(*entity);
        }
        gone.sort_unstable_by_key(|&(id, ..)| id);
        for &(_, entity, collector, value) in gone.iter() {
            if collector != NONE {
                let by = collectors[collector as usize].0;
                let collector = world.get_mut::<Collector2D>(by).expect("listed");
                collector.collected = collector.collected.saturating_add(value);
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an entity an earlier despawn took is already gone"
            )]
            let _ = world.despawn(entity);
        }
    }
}

/// Hits each [`Swarmer2D`] whose circle reaches within `radius` of `at`, in the XY plane, and
/// returns how many: a script's area attack, such as a whip's crack.
///
/// Each hit takes `damage` from the swarmer's health and pushes it away from `at` at `knockback`
/// units a second. A swarmer with `events` is sent `SwarmHit`, from `by`. A lethal hit also sends
/// `by` a `SwarmKill`. The swarmer dies at the next [`step_physics`](crate::step_physics).
/// Swarmers under a parent and those already without health aren't hit.
pub fn strike_swarm(
    world: &mut World,
    at: Vec2,
    radius: f32,
    damage: u32,
    knockback: f32,
    by: Option<Entity>,
) -> u32 {
    let _zone = gg_core::zone!();
    let mut children = world.take_list();
    let mut evented = world.take_list();
    for (entity, ..) in world.query::<(Entity, &Swarmer2D, &crate::Parent)>() {
        children.push(entity);
    }
    children.sort_unstable();
    let knockback = if knockback.is_finite() {
        knockback
    } else {
        0.0
    };
    let mut count = 0;
    // A strike reaches a few of the swarm, so only those are written.
    let swarm = world.query_mut::<(Entity, Mut<Swarmer2D>, &Transform)>();
    for (entity, mut swarmer, transform) in swarm {
        if !struck(&swarmer, transform, at, radius) || children.binary_search(&entity).is_ok() {
            continue;
        }
        if !swarmer.push.is_finite() {
            swarmer.push = Vec2::ZERO;
        }
        let middle = transform.translation.truncate().as_vec2();
        let away = middle - at;
        let distance = away.length();
        if distance > 0.0 && distance.is_finite() {
            let push = away * (knockback / distance);
            if push.is_finite() {
                swarmer.push += push;
                if !swarmer.push.is_finite() {
                    swarmer.push = Vec2::ZERO;
                }
            }
        }
        swarmer.health = swarmer.health.saturating_sub(damage);
        count += 1;
        if swarmer.events {
            evented.push(entity);
        }
    }
    for &entity in &evented {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let point = placed.matrix.translation.truncate().as_vec2();
        if !point.is_finite() {
            continue;
        }
        let away = point - at;
        let distance = away.length();
        let push = if distance > 0.0 && distance.is_finite() {
            let push = away * (knockback / distance);
            if push.is_finite() { push } else { Vec2::ZERO }
        } else {
            Vec2::ZERO
        };
        let hit = SwarmHit {
            swarmer: entity,
            by,
            point,
            damage,
            push,
        };
        world.send(entity, "SwarmHit", &hit).expect("alive");
        // Physics only knows the attackers of its own strikes and bullets.
        if let Some(by) = by.filter(|&by| world.contains(by))
            && world
                .get::<Swarmer2D>(entity)
                .is_some_and(|s| s.health == 0)
        {
            world.send(by, "SwarmKill", &hit).expect("alive");
        }
    }
    world.keep_list(children);
    world.keep_list(evented);
    count
}

/// Whether a strike at `at` within `radius` reaches `swarmer`, at `transform`'s place, with health
/// to take ([`strike_swarm`]). The strike checks apart that it isn't under a parent.
fn struck(swarmer: &Swarmer2D, transform: &Transform, at: Vec2, radius: f32) -> bool {
    if swarmer.health == 0 || !(at.is_finite() && radius >= 0.0 && radius.is_finite()) {
        return false;
    }
    let middle = transform.translation.truncate().as_vec2();
    let within = radius + non_negative(swarmer.radius);
    middle.is_finite() && middle.distance_squared(at) <= within * within
}

/// Most bytes a `SwarmHit` or `SwarmKill` event measures among the world's events.
///
/// This covers its name and values with `by` given. A mod's room counts them ([`strike_messages`]).
pub const HIT_BYTES: u64 = 640;

/// How many `SwarmHit` events [`strike_swarm`] at `at` within `radius` would send.
pub fn strike_events(world: &World, at: Vec2, radius: f32) -> u64 {
    strike_messages(world, at, radius, 0, None)
}

/// How many events a mod's strike must pay for, including kills credited to its attacker.
pub fn strike_messages(
    world: &World,
    at: Vec2,
    radius: f32,
    damage: u32,
    by: Option<Entity>,
) -> u64 {
    let credit = by.is_some_and(|by| world.contains(by));
    let swarmers = world.query::<(Entity, &Swarmer2D, &Transform)>();
    let sent = swarmers.filter(|&(entity, swarmer, transform)| {
        swarmer.events
            && struck(swarmer, transform, at, radius)
            && world.get::<crate::Parent>(entity).is_none()
    });
    sent.map(|(_, swarmer, _)| 1 + u64::from(credit && damage >= swarmer.health))
        .sum()
}

/// The [`Swarmer2D`] nearest `at` in the XY plane within `within` units, if any: what a weapon
/// that aims itself fires at.
///
/// It leaves out swarmers under a parent and those without health. Of two as near, the one of
/// the lower ID.
pub fn nearest_swarmer(world: &World, at: Vec2, within: f32) -> Option<Entity> {
    let _zone = gg_core::zone!();
    if !(at.is_finite() && within >= 0.0) {
        return None;
    }
    let mut nearest: Option<(f32, Entity)> = None;
    let farthest = within * within;
    for (entity, swarmer, transform) in world.query::<(Entity, &Swarmer2D, &Transform)>() {
        let middle = transform.translation.truncate().as_vec2();
        let apart = middle.distance_squared(at);
        if swarmer.health == 0 || !middle.is_finite() || apart > farthest {
            continue;
        }
        let nearer = match nearest {
            None => true,
            Some((then, other)) => {
                apart < then || (apart == then && world.id(entity) < world.id(other))
            }
        };
        if nearer && !matches!(world.parent(entity), Ok(Some(_))) {
            nearest = Some((apart, entity));
        }
    }
    nearest.map(|(_, entity)| entity)
}

/// The most bodies a job steers: halves of more go to the job system's threads.
const JOB: usize = 2048;

/// Calls `f` on each of `out` with its index, from `first`, the job system's threads sharing
/// halves of more than [`JOB`].
fn split<T: Send>(out: &mut [T], first: usize, f: &(impl Fn(usize, &mut T) + Sync)) {
    if out.len() > JOB {
        let half = out.len() / 2;
        let (low, high) = out.split_at_mut(half);
        crate::jobs::join(|| split(low, first, f), || split(high, first + half, f));
        return;
    }
    for (at, item) in out.iter_mut().enumerate() {
        f(first + at, item);
    }
}

/// The velocity of the body at `place` of `near`, cell by cell in `grid`, and whether it's
/// heaped, as [`Horde2D::steer`] says.
fn steer_one(near: &[Near], grid: &Grid, place: usize) -> (Vec2, bool) {
    let body = near[place];
    let mut apart = Vec2::ZERO;
    let mut heaped = body.along <= body.reach;
    for ring in 0..2 {
        grid.ring_places(body.agent as usize, ring, |places| {
            for other in places {
                if other == place {
                    continue;
                }
                let neighbor = &near[other];
                let between = body.at - neighbor.at;
                let squared = between.length_squared();
                let touch = body.radius + neighbor.radius;
                let reach = touch * TOUCH;
                if squared >= reach * reach {
                    continue;
                }
                if body.heaps
                    && neighbor.heaped
                    && neighbor.target == body.target
                    && neighbor.along < body.along
                {
                    heaped = true;
                }
                if squared >= touch * touch {
                    continue;
                }
                let distance = squared.sqrt();
                let way = if distance > 0.0 && distance.is_finite() {
                    between / distance
                } else {
                    // Two at one place part along a way their indices give.
                    let turn = (body.agent as f32 - neighbor.agent as f32) * 2.399_963;
                    Vec2::new(libm::cosf(turn), libm::sinf(turn))
                };
                apart += way * (touch - distance);
            }
        });
    }
    let seek = if heaped { Vec2::ZERO } else { body.seek };
    let mut velocity = seek + apart * (SEPARATE / Tick::SECONDS);
    let fastest = body.speed * FASTEST;
    let speed = velocity.length();
    if !speed.is_finite() {
        velocity = Vec2::ZERO;
    } else if speed > fastest && speed > 0.0 {
        velocity *= fastest / speed;
    }
    (velocity, heaped)
}

/// Lists the entities with a `T`, by ID, into `listed`.
fn list<T: Component>(world: &World, listed: &mut Vec<(EntityId, Entity)>) {
    listed.clear();
    for (entity, _) in world.query::<(Entity, &T)>() {
        listed.push((world.id(entity).expect("found alive"), entity));
    }
    listed.sort_unstable_by_key(|&(id, _)| id);
}

/// Where `entity`'s middle is across, in the world's space, if alive.
fn place(world: &World, entity: Entity) -> Option<Vec2> {
    let placed = world.global_transform(entity).ok()?;
    Some(placed.matrix.translation.truncate().as_vec2())
}

/// `target`'s index among `targets`, added if it isn't there.
fn target_index(targets: &mut Vec<Target>, world: &World, target: Entity) -> u32 {
    if let Some(at) = targets.iter().position(|known| known.entity == target) {
        return at as u32;
    }
    targets.push(Target {
        entity: target,
        at: place(world, target),
        seekers: 0,
    });
    (targets.len() - 1) as u32
}

/// Has a hit of `damage` from `by` push `body` at `push`, and gives the hit.
fn hit(body: &mut Body, by: Option<Entity>, damage: u32, push: Vec2) -> SwarmHit {
    body.health = body.health.saturating_sub(damage);
    body.push += push;
    if !body.push.is_finite() {
        body.push = Vec2::ZERO;
    }
    body.hit = true;
    SwarmHit {
        swarmer: body.entity,
        by,
        point: body.at,
        damage,
        push,
    }
}

/// The share of `way` at which a point moving from `from` along it first comes within `within` of
/// `at`: 0 if it starts within, none if it never comes within.
fn meets_at(from: Vec2, way: Vec2, at: Vec2, within: f32) -> Option<f32> {
    if !(within >= 0.0 && within.is_finite()) {
        return None;
    }
    let start = from - at;
    let c = start.dot(start) - within * within;
    if c <= 0.0 {
        return Some(0.0);
    }
    let a = way.dot(way);
    if a <= 0.0 {
        return None;
    }
    let b = start.dot(way);
    if b >= 0.0 {
        return None;
    }
    let discriminant = b * b - a * c;
    if discriminant < 0.0 {
        return None;
    }
    let time = (-b - discriminant.sqrt()) / a;
    (time <= 1.0).then_some(time)
}

/// A point on the edge of the rectangle of half-size `edge` round the origin, that `seed` picks and
/// steps past.
fn on_edge(edge: Vec2, seed: &mut u64) -> Vec2 {
    // The top 24 bits, as a fraction in [0, 1).
    let pick = (splitmix64(seed) >> 40) as f32 / (1u32 << 24) as f32;
    let (width, height) = (2.0 * edge.x, 2.0 * edge.y);
    let perimeter = 2.0 * (width + height);
    if !perimeter.is_finite() {
        return Vec2::ZERO;
    }
    let mut along = pick * perimeter;
    if along < width {
        return Vec2::new(-edge.x + along, edge.y);
    }
    along -= width;
    if along < height {
        return Vec2::new(edge.x, edge.y - along);
    }
    along -= height;
    if along < width {
        return Vec2::new(edge.x - along, -edge.y);
    }
    along -= width;
    Vec2::new(-edge.x, -edge.y + along)
}

/// The greater of `a` and `b`, compared, because `f32::max`'s zeros' signs are the platform's.
fn most(a: f32, b: f32) -> f32 {
    if b > a { b } else { a }
}

/// `value` if it's finite and at least 0, else 0.
fn non_negative(value: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

/// Warns once of `prefab`, which `entity` failed to spawn.
fn refuse(
    refused: &mut Vec<Prefab>,
    world: &World,
    entity: Entity,
    prefab: Prefab,
    error: &gg_core::Error,
) {
    if refused.contains(&prefab) {
        return;
    }
    refused.push(prefab);
    let path = world.assets().prefab_path(prefab).to_owned();
    let id = world
        .id(entity)
        .map(|id| id.to_string())
        .unwrap_or_default();
    warn!(
        code = codes::HORDE_SPAWN.as_str(),
        entity = %id,
        prefab = %path,
        "Entity {id} can't spawn prefab `{path}`, so it spawns none of it: {error:#}"
    );
}
