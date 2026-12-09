//! Rows asleep: what a tick leaves out until a tick number or an event wakes it, so a tick's cost
//! follows the busy rows, not all of them.
//!
//! An [`Asleep`] entity moves to a table of its own, so a system that queries
//! [`Without<Asleep>`](crate::ecs::Without) never visits it. [`wake_due`] wakes the rows whose tick
//! has come, and [`World::wake`](WorldSleep::wake) or [`Deferred::wake`](DeferredSleep::wake)
//! wakes one at an event, such as an item arriving at a starved machine. A
//! [`Machine`](crate::Machine) rests in a field of its own instead, so its many rests and wakes
//! move no rows; both keep their due entities in a [`Wheel`].

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use gg_core::Result;

use crate::ecs::{ComponentId, Deferred, marked_since};
use crate::sealed::Sealed;
use crate::{Component, Entity, EntityId, Tick, World};

/// Marks its entity asleep: systems that tick only busy rows leave it out by querying
/// `Without<Asleep>`, until a tick number or an event wakes it.
///
/// - **Sleeping.** Giving an entity an `Asleep` ([`World::sleep`](WorldSleep::sleep),
///   [`Deferred::sleep`](DeferredSleep::sleep)) moves it to a table of its own, so a query of
///   busy rows skips it whole. A colonist with nothing to do sleeps until a need falls low. A
///   [`Machine`](crate::Machine) rests in its own `asleep` field, which takes the same values,
///   and an `Asleep` holds it asleep besides.
/// - **Waking.** [`wake_due`] takes it away at the start of tick `until` or the first call after.
///   [`World::wake`](WorldSleep::wake) and [`Deferred::wake`](DeferredSleep::wake) take it away
///   at once, at an event, and end a machine's rest. Taking it away moves the entity back among
///   the busy rows.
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

/// What sleep adds to [`World`]: putting entities to sleep and waking them.
///
/// It's implemented only for `World`. The [prelude](crate::prelude) brings it in scope.
pub trait WorldSleep: Sealed {
    /// Puts `entity` to sleep until tick `until`, or until woken for `None` ([`Asleep`]).
    ///
    /// # Errors
    ///
    /// - `ecs.no_entity` if `entity` isn't alive.
    fn sleep(&mut self, entity: Entity, until: Option<u64>) -> Result<()>;

    /// Wakes `entity`, taking its [`Asleep`] away and ending its [`Machine`](crate::Machine)'s
    /// rest. Returns whether it slept or rested.
    ///
    /// # Errors
    ///
    /// - `ecs.no_entity` if `entity` isn't alive.
    fn wake(&mut self, entity: Entity) -> Result<bool>;

    /// Sets the number of the tick under way ([`Now`]).
    ///
    /// It's public for the layer stack and scripts, which sit above the simulation.
    #[doc(hidden)]
    fn set_now(&mut self, number: u64);

    /// The number of the tick under way ([`Now`]): 0 before the first.
    ///
    /// It's public for scripts, which sit above the simulation.
    #[doc(hidden)]
    fn now(&self) -> u64;
}

impl WorldSleep for World {
    fn sleep(&mut self, entity: Entity, until: Option<u64>) -> Result<()> {
        self.insert(entity, Asleep { until })
    }

    fn wake(&mut self, entity: Entity) -> Result<bool> {
        let slept = self.remove::<Asleep>(entity)?.is_some();
        Ok(crate::machines::wake_machine(self, entity) || slept)
    }

    fn set_now(&mut self, number: u64) {
        match self.resource_mut::<Now>() {
            Some(now) => now.0 = number,
            None => {
                self.insert_resource(Now(number));
            }
        }
    }

    fn now(&self) -> u64 {
        self.resource::<Now>().map_or(0, |now| now.0)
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

/// What sleep adds to [`Deferred`]: queuing entities' sleeps and wakes.
///
/// It's implemented only for `Deferred`. The [prelude](crate::prelude) brings it in scope.
pub trait DeferredSleep: Sealed {
    /// Queues putting `entity` to sleep until tick `until`, or until woken
    /// ([`World::sleep`](WorldSleep::sleep)).
    fn sleep(&mut self, entity: Entity, until: Option<u64>);

    /// Queues waking `entity` ([`World::wake`](WorldSleep::wake)).
    fn wake(&mut self, entity: Entity);
}

impl DeferredSleep for Deferred {
    fn sleep(&mut self, entity: Entity, until: Option<u64>) {
        self.insert(entity, Asleep { until });
    }

    fn wake(&mut self, entity: Entity) {
        let wake = |world: &mut World, entity| world.wake(entity).map(drop);
        self.remove_by(entity, wake, std::any::type_name::<Asleep>());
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
    let number = tick.number;
    let looked = world
        .resource_scope(|world, sleepers: &mut Sleepers| sleepers.update(world, asleep, number));
    if looked == Some(true) {
        // Marks from here on are past the tick the sleepers were looked at.
        world.advance();
    }
    let sleepers = world.resource_mut::<Sleepers>().expect("inserted");
    let mut ready = std::mem::take(&mut sleepers.ready);
    sleepers.wheel.take_due(number, &mut ready);
    let mut woken = 0;
    for due in &ready {
        // An entry is stale if the entity woke, slept again or despawned since it was queued.
        let current = world.get::<Asleep>(due.entity).copied();
        if current
            == Some(Asleep {
                until: Some(due.until),
            })
            && world.id(due.entity) == Some(due.id)
        {
            world.wake(due.entity).expect("alive");
            woken += 1;
        }
    }
    ready.clear();
    world.resource_mut::<Sleepers>().expect("inserted").ready = ready;
    woken
}

/// Ticks a [`Wheel`] holds in slots: an entry due within as many ticks waits in a slot, and a
/// later one in a heap. Most sleeps are shorter, so most entries never meet the heap.
const WHEEL: u64 = 128;

/// No block of the wheel: a slot's or a list's end.
const NO_BLOCK: u32 = u32::MAX;

/// Entries a block of the wheel holds: enough that a slot's walk reads memory in runs.
const BLOCK: usize = 32;

/// Entries of one slot of the wheel, and the slot's next block.
#[derive(Clone, Copy)]
struct Block {
    dues: [Due; BLOCK],
    len: u32,
    next: u32,
}

/// Entities queued by the tick they're due at, given back in order of tick, then ID.
///
/// An entry may be stale: its owner checks it as it's taken. A slot's order never shows, because
/// each take sorts what's due.
#[derive(Default)]
pub(crate) struct Wheel {
    /// The next tick to take: the wheel's first. `None` until [`start`](Self::start).
    next: Option<u64>,
    /// Entries due before `next`, as one queued after a take at its tick: the next take has them.
    late: Vec<Due>,
    /// Entries due from `next` to before `next + WHEEL`, in slot `until % WHEEL`: each slot's
    /// first block in `blocks`, the one it fills, or [`NO_BLOCK`].
    wheel: Vec<u32>,
    /// The slots' blocks, and those free. The slots share them, so they grow only to the most
    /// entries the wheel held at once.
    blocks: Vec<Block>,
    free: Vec<u32>,
    /// Entries due later, soonest first.
    later: BinaryHeap<Reverse<Due>>,
    /// Entries in `late`, `wheel` and `later`.
    queued: usize,
}

/// An entity due at a tick.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Due {
    pub(crate) until: u64,
    pub(crate) id: EntityId,
    pub(crate) entity: Entity,
}

impl Wheel {
    /// Forgets every entry, keeping the room, and turns to tick `next`.
    pub(crate) fn start(&mut self, next: u64) {
        self.next = Some(next);
        self.late.clear();
        self.wheel.clear();
        self.wheel.resize(WHEEL as usize, NO_BLOCK);
        self.free.clear();
        self.free.extend((0..self.blocks.len() as u32).rev());
        self.later.clear();
        self.queued = 0;
    }

    /// Forgets every entry, keeping the room, until the next [`start`](Self::start).
    pub(crate) fn stop(&mut self) {
        self.start(0);
        self.next = None;
    }

    /// The next tick it takes; `None` before it starts.
    pub(crate) fn next(&self) -> Option<u64> {
        self.next
    }

    /// How many entries it holds, stale ones included.
    pub(crate) fn queued(&self) -> usize {
        self.queued
    }

    /// Puts `due` in its slot of the wheel.
    fn slot(&mut self, due: Due) {
        let slot = (due.until % WHEEL) as usize;
        let first = self.wheel[slot];
        let at = match first {
            NO_BLOCK => None,
            at => Some(at).filter(|&at| (self.blocks[at as usize].len as usize) < BLOCK),
        };
        let at = at.unwrap_or_else(|| {
            let block = Block {
                dues: [due; BLOCK],
                len: 0,
                next: first,
            };
            let at = match self.free.pop() {
                Some(at) => {
                    self.blocks[at as usize] = block;
                    at
                }
                None => {
                    self.blocks.push(block);
                    u32::try_from(self.blocks.len() - 1).expect("fewer than 2^32 blocks")
                }
            };
            self.wheel[slot] = at;
            at
        });
        let block = &mut self.blocks[at as usize];
        block.dues[block.len as usize] = due;
        block.len += 1;
    }

    /// Moves slot `slot`'s entries to `ready`, freeing its blocks.
    fn take_slot(&mut self, slot: usize, ready: &mut Vec<Due>) {
        let mut at = std::mem::replace(&mut self.wheel[slot], NO_BLOCK);
        while at != NO_BLOCK {
            let block = &self.blocks[at as usize];
            ready.extend_from_slice(&block.dues[..block.len as usize]);
            self.free.push(at);
            at = block.next;
        }
    }

    /// Queues `due`. It has started.
    pub(crate) fn push(&mut self, due: Due) {
        self.queued += 1;
        let next = self.next.expect("started before queueing");
        if due.until < next {
            self.late.push(due);
        } else if due.until < next + WHEEL {
            self.slot(due);
        } else {
            self.later.push(Reverse(due));
        }
    }

    /// Appends the entries due by tick `tick` to `ready`, sorted by tick then ID, and turns the
    /// wheel to the tick after.
    pub(crate) fn take_due(&mut self, tick: u64, ready: &mut Vec<Due>) {
        let Some(next) = self.next else { return };
        let before = ready.len();
        ready.append(&mut self.late);
        for at in next..=tick.min(next + WHEEL - 1) {
            self.take_slot((at % WHEEL) as usize, ready);
        }
        while let Some(Reverse(due)) = self.later.peek().filter(|due| due.0.until <= tick) {
            ready.push(*due);
            self.later.pop();
        }
        // A second take at a tick turns nothing.
        let next = next.max(tick + 1);
        self.next = Some(next);
        while let Some(Reverse(due)) = self.later.peek().filter(|due| due.0.until < next + WHEEL) {
            let due = *due;
            self.later.pop();
            self.slot(due);
        }
        self.queued -= ready.len() - before;
        ready[before..].sort_unstable();
    }
}

/// What [`wake_due`] knows of a world's sleepers: those with a tick to wake at.
///
/// Each call takes its due entries and wakes those still asleep until then.
#[derive(Default)]
struct Sleepers {
    /// The serial of the world looked at, and its change tick when last looked.
    seen: Option<(u64, u64)>,
    wheel: Wheel,
    /// A call's due entries, kept for their room.
    ready: Vec<Due>,
}

/// Empty: a copy looks at every sleeper afresh.
impl Clone for Sleepers {
    fn clone(&self) -> Self {
        Self::default()
    }

    fn clone_from(&mut self, _: &Self) {
        self.wheel.stop();
        self.seen = None;
    }
}

impl Sleepers {
    /// Queues the sleepers of `world` that fell asleep or changed since it last looked, or all of
    /// them for another world or an earlier tick than the last. Returns whether it looked at any.
    fn update(&mut self, world: &World, asleep: ComponentId, tick: u64) -> bool {
        let now = world.change_tick();
        let mut since = match self.seen {
            Some((serial, seen)) if serial == world.serial() => Some(seen),
            _ => None,
        };
        // Stale entries pile up as sleepers wake by events; past twice the sleepers, start again.
        let sleeping: usize = (world.tables().iter())
            .filter(|rows| rows.has(asleep))
            .map(|rows| rows.entities().len())
            .sum();
        // The wheel turns only on: a tick before the last call's starts again.
        let wheel = &mut self.wheel;
        if wheel.queued() > 2 * sleeping + 1024 || wheel.next().is_none_or(|next| tick + 1 < next) {
            since = None;
        }
        if since.is_none() {
            wheel.start(tick);
        }
        let mut looked = since.is_none();
        for rows in world.tables().iter().filter(|rows| rows.has(asleep)) {
            let marks = [rows.joined(), rows.changed(asleep).expect("it has them")];
            if since.is_some_and(|tick| !marks.iter().any(|marks| marks.since(tick))) {
                continue;
            }
            looked = true;
            let sleepers = rows.column::<Asleep>(asleep).expect("it has them");
            let entities = rows.entities();
            let queue = |row: usize| {
                let entity = entities[row];
                if let Some(until) = sleepers[row].until {
                    let id = world.id(entity).expect("a row's entity is alive");
                    wheel.push(Due { until, id, entity });
                }
            };
            match since {
                Some(tick) => marked_since(&marks, entities.len(), tick).for_each(queue),
                None => (0..entities.len()).for_each(queue),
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

    /// Sleeps shorter and longer than the wheel, ticks skipped past it, a second call at a tick
    /// and a tick before the last each wake every sleeper due, and none early.
    #[test]
    fn sleepers_wake_when_due_however_far_and_however_ticks_go() {
        let mut world = World::default();
        let workers: Vec<Entity> = (0..300).map(|_| world.spawn(Worker::default())).collect();
        wake_due(&mut world, tick(0));
        let mut bits = 5u64;
        let mut sleep_all = |world: &mut World, from: u64| {
            for &worker in &workers {
                bits = crate::tile_gen::mix(bits);
                world.sleep(worker, Some(from + bits % 400)).expect("alive");
            }
        };
        let due = |world: &World, number: u64| {
            let asleep = world.query::<&Asleep>();
            asleep.filter(|asleep| asleep.until <= Some(number)).count()
        };
        sleep_all(&mut world, 1);
        for number in [1, 2, 3, 50, 51, 300, 301, 302, 450] {
            let left = world.query::<&Asleep>().count();
            let woken = wake_due(&mut world, tick(number));
            assert_eq!(due(&world, number), 0, "tick {number}");
            assert_eq!(left - woken, world.query::<&Asleep>().count());
            // One queued mid-tick and due already wakes at a second call at the tick.
            world.sleep(workers[0], Some(number)).expect("alive");
            assert_eq!(wake_due(&mut world, tick(number)), 1, "tick {number}");
        }
        assert_eq!(world.query::<&Asleep>().count(), 0);
        sleep_all(&mut world, 10);
        for number in [5, 20, 15, 600] {
            wake_due(&mut world, tick(number));
            assert_eq!(due(&world, number), 0, "tick {number}");
        }
        assert_eq!(world.query::<&Asleep>().count(), 0);
    }
}
