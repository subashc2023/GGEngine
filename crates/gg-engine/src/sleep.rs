//! Rows asleep: what a tick leaves out until a tick number or an event wakes it, so a tick's cost
//! follows the busy rows, not all of them.
//!
//! An [`Asleep`] entity moves to a table of its own, so a system that queries
//! [`Without<Asleep>`](crate::ecs::Without) never visits it. [`wake_due`] wakes the rows whose tick
//! has come, and [`World::wake`] or [`Deferred::wake`] wakes one at an event, such as an item
//! arriving at a starved machine.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use gg_core::Result;

use crate::ecs::{ComponentId, Deferred};
use crate::{Component, Entity, EntityId, Tick, World};

/// Marks its entity asleep: systems that tick only busy rows leave it out by querying
/// `Without<Asleep>`, until a tick number or an event wakes it.
///
/// - **Sleeping.** Giving an entity an `Asleep` ([`World::sleep`], [`Deferred::sleep`]) moves it to
///   a table of its own, so a query of busy rows skips it whole. A machine starved of input, or
///   whose output is full, sleeps until something changes; one crafting sleeps until its craft is
///   done.
/// - **Waking.** [`wake_due`] takes it away at the start of tick `until` or the first call after.
///   [`World::wake`] and [`Deferred::wake`] take it away at once, at an event. Taking it away moves
///   the entity back among the busy rows.
/// - **Determinism.** It's a component, so the hash, snapshots, rewinds, peers and scene files carry
///   it. `wake_due` wakes in order of `until`, then of entity ID, so every run wakes alike.
/// - **Tick numbers.** `until` counts as [`Tick::number`] does. A run restored from a snapshot goes
///   on counting where its source was, and play started again from the world as edited counts
///   from 0. A scene's sleeper of a tick play is past wakes at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Component)]
pub struct Asleep {
    /// The tick it wakes at, as a [`Tick::number`]; `None` sleeps until woken.
    pub until: Option<u64>,
}

impl World {
    /// Puts `entity` to sleep until tick `until`, or until woken for `None` ([`Asleep`]).
    ///
    /// # Errors
    ///
    /// - `ecs.no_entity` if `entity` isn't alive.
    pub fn sleep(&mut self, entity: Entity, until: Option<u64>) -> Result<()> {
        self.insert(entity, Asleep { until })
    }

    /// Wakes `entity`, taking its [`Asleep`] away. Returns whether it slept.
    ///
    /// # Errors
    ///
    /// - `ecs.no_entity` if `entity` isn't alive.
    pub fn wake(&mut self, entity: Entity) -> Result<bool> {
        Ok(self.remove::<Asleep>(entity)?.is_some())
    }
}

/// The number of the tick under way, as [`Tick::number`] counts: what scripts sleep and read needs
/// by.
///
/// The stack sets it as each tick begins, before any layer's tick. [`wake_due`] and the steps given
/// a [`Tick`] set it too, for code that ticks a world itself. So a tick reads the same number on
/// every peer, and a snapshot needn't hold it: the next tick sets it before anything reads it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Now(u64);

impl World {
    /// Sets the number of the tick under way ([`Now`]).
    pub(crate) fn set_now(&mut self, number: u64) {
        match self.resource_mut::<Now>() {
            Some(now) => now.0 = number,
            None => {
                self.insert_resource(Now(number));
            }
        }
    }

    /// The number of the tick under way ([`Now`]): 0 before the first.
    pub(crate) fn now(&self) -> u64 {
        self.resource::<Now>().map_or(0, |now| now.0)
    }
}

impl Deferred {
    /// Queues putting `entity` to sleep until tick `until`, or until woken ([`World::sleep`]).
    pub fn sleep(&mut self, entity: Entity, until: Option<u64>) {
        self.insert(entity, Asleep { until });
    }

    /// Queues waking `entity` ([`World::wake`]).
    pub fn wake(&mut self, entity: Entity) {
        self.remove::<Asleep>(entity);
    }
}

/// Wakes the entities [`Asleep`] until `tick` or before, in order of their `until`, then of their
/// IDs. Returns how many it woke.
///
/// Call it as a tick starts, before the systems that skip sleepers. It costs the sleepers that fell
/// asleep or changed since the last call, and those it wakes, never all of them. The world keeps
/// what it knows as a resource whose copy is empty: a restored world looks at every sleeper once.
pub fn wake_due(world: &mut World, tick: Tick) -> usize {
    let _zone = gg_core::zone!();
    world.set_now(tick.number);
    let Some(asleep) = world.component::<Asleep>() else {
        return 0;
    };
    if world.resource::<Sleepers>().is_none() {
        world.insert_resource(Sleepers::default());
    }
    let looked =
        world.resource_scope(|world, sleepers: &mut Sleepers| sleepers.update(world, asleep));
    if looked == Some(true) {
        // Marks from here on are past the tick the sleepers were looked at.
        world.advance();
    }
    let mut woken = 0;
    loop {
        let sleepers = world.resource_mut::<Sleepers>().expect("inserted");
        let due = match sleepers.due.peek() {
            Some(Reverse(due)) if due.until <= tick.number => *due,
            _ => break,
        };
        sleepers.due.pop();
        // An entry is stale if the entity woke, slept again or despawned since it was queued.
        let current = world.get::<Asleep>(due.entity).copied();
        if current
            == Some(Asleep {
                until: Some(due.until),
            })
            && world.id(due.entity) == Some(due.id)
        {
            world.remove::<Asleep>(due.entity).expect("alive");
            woken += 1;
        }
    }
    woken
}

/// What [`wake_due`] knows of a world's sleepers: those with a tick to wake at, soonest first.
#[derive(Default)]
struct Sleepers {
    /// The serial of the world looked at, and its change tick when last looked.
    seen: Option<(u64, u64)>,
    /// Sleepers with a tick, by tick then ID. An entry may be stale; waking checks it.
    due: BinaryHeap<Reverse<Due>>,
}

/// A sleeper with a tick to wake at.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Due {
    until: u64,
    id: EntityId,
    entity: Entity,
}

/// Empty: a copy looks at every sleeper afresh.
impl Clone for Sleepers {
    fn clone(&self) -> Self {
        Self::default()
    }

    fn clone_from(&mut self, _: &Self) {
        self.seen = None;
        self.due.clear();
    }
}

impl Sleepers {
    /// Queues the sleepers of `world` that fell asleep or changed since it last looked, or all of
    /// them for another world. Returns whether it looked at any.
    fn update(&mut self, world: &World, asleep: ComponentId) -> bool {
        let now = world.change_tick();
        let mut since = match self.seen {
            Some((serial, tick)) if serial == world.serial() => Some(tick),
            _ => None,
        };
        // Stale entries pile up as sleepers wake by events; past twice the sleepers, start again.
        let sleeping: usize = (world.tables().iter())
            .filter(|rows| rows.has(asleep))
            .map(|rows| rows.entities().len())
            .sum();
        if self.due.len() > 2 * sleeping + 1024 {
            since = None;
        }
        if since.is_none() {
            self.due.clear();
        }
        let mut looked = since.is_none();
        for rows in world.tables().iter().filter(|rows| rows.has(asleep)) {
            let marks = [rows.joined(), rows.changed(asleep).expect("it has them")];
            if since.is_some_and(|tick| !marks.iter().any(|marks| marks.since(tick))) {
                continue;
            }
            looked = true;
            let every = since.is_none_or(|tick| marks.iter().any(|marks| marks.all_since(tick)));
            let sleepers = rows.column::<Asleep>(asleep).expect("it has them");
            for (row, (&entity, sleeper)) in rows.entities().iter().zip(sleepers).enumerate() {
                let changed = every || since.is_some_and(|t| marks.iter().any(|m| m.row(row) > t));
                if let (true, Some(until)) = (changed, sleeper.until) {
                    let id = world.id(entity).expect("a row's entity is alive");
                    self.due.push(Reverse(Due { until, id, entity }));
                }
            }
        }
        if looked {
            self.seen = Some((world.serial(), now));
        }
        looked
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::Without;

    /// Something that works while awake.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
    struct Worker {
        worked: u32,
    }

    fn tick(number: u64) -> Tick {
        Tick { number }
    }

    /// One tick of a world of workers: due sleepers wake, and busy workers work.
    fn work(world: &mut World, number: u64) -> usize {
        let woken = wake_due(world, tick(number));
        for (worker, ()) in world.query_mut::<(&mut Worker, Without<Asleep>)>() {
            worker.worked += 1;
        }
        woken
    }

    #[test]
    fn sleepers_skip_ticks_until_their_tick_or_an_event_wakes_them() {
        let mut world = World::default();
        let [busy, napping, starved] = [(); 3].map(|()| world.spawn(Worker::default()));
        // A world that has never had a sleeper leaves nothing out, nor needs to wake anything.
        assert_eq!(world.query::<(&Worker, Without<Asleep>)>().count(), 3);
        assert_eq!(wake_due(&mut world, tick(0)), 0);
        world.sleep(napping, Some(3)).expect("alive");
        world.sleep(starved, None).expect("alive");
        for number in 0..3 {
            assert_eq!(work(&mut world, number), 0);
        }
        assert_eq!(
            world.get::<Asleep>(napping),
            Some(&Asleep { until: Some(3) })
        );
        assert_eq!(work(&mut world, 3), 1, "the nap ends at tick 3");
        assert_eq!(world.get::<Asleep>(napping), None);
        assert!(world.wake(starved).expect("alive"), "an event wakes it");
        assert!(!world.wake(starved).expect("alive"), "once");
        work(&mut world, 4);
        let worked = |entity| world.get::<Worker>(entity).expect("a worker").worked;
        assert_eq!([busy, napping, starved].map(worked), [5, 2, 1]);
    }

    /// Sleepers that slept again, despawned or were woken early leave stale entries, which wake
    /// nothing.
    #[test]
    fn stale_sleepers_wake_nothing() {
        let mut world = World::default();
        let [again, gone, early] = [(); 3].map(|()| world.spawn(Worker::default()));
        for entity in [again, gone, early] {
            world.sleep(entity, Some(2)).expect("alive");
        }
        work(&mut world, 0);
        world.sleep(again, Some(5)).expect("alive");
        world.despawn(gone).expect("alive");
        world.wake(early).expect("alive");
        world.sleep(early, None).expect("alive");
        assert_eq!(work(&mut world, 2), 0);
        assert_eq!(work(&mut world, 5), 1);
        assert_eq!(world.get::<Asleep>(early), Some(&Asleep { until: None }));
    }

    /// Sleepers put to sleep through the queue, mid-tick, are found, and a copy wakes as its source
    /// does, in order of tick then ID.
    #[test]
    fn copies_and_queued_sleepers_wake_alike() {
        let mut world = World::default();
        let workers: Vec<Entity> = (0..40).map(|_| world.spawn(Worker::default())).collect();
        wake_due(&mut world, tick(0));
        let (found, deferred) = world.query_deferred::<(Entity, &Worker)>();
        for (n, (entity, _)) in found.enumerate() {
            deferred.sleep(entity, Some(1 + (n as u64 * 7) % 13));
        }
        world.apply_deferred();
        let mut copy = world.clone();
        for number in 1..15 {
            assert_eq!(work(&mut world, number), work(&mut copy, number));
            assert_eq!(world.hash(), copy.hash(), "tick {number}");
        }
        let worked = |world: &World| -> Vec<Option<u32>> {
            let worked = workers
                .iter()
                .map(|&w| world.get::<Worker>(w).map(|w| w.worked));
            worked.collect()
        };
        assert_eq!(worked(&world), worked(&copy));
        assert_eq!(world.query::<&Asleep>().count(), 0);
    }
}
