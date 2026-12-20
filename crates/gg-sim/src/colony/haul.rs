//! Hauling: items held in stocks, and jobs whose worker carries items from one stock to another.

use super::Walker;
use super::work::Worker;
use crate::ecs::Writable;
use crate::{Component, Entity, PathGrid, Reflect, TileWorld, Transform, World};

/// Items an entity holds: `count` items of kind `kind`. A pile on the ground, a storehouse's stock
/// of a kind, or what a blueprint was brought.
///
/// - **Kinds.** What a kind is, as stone or planks, is the game's: hauls move items only between
///   stocks of one kind.
/// - **Where.** Where it lies is its entity's. A [`Haul`] names the tiles its worker walks to. A
///   load a worker puts down where it stands is a new stock, a child of the worker's grid at the
///   tile's middle, which the game draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub struct Stock {
    /// What kind of item it holds.
    pub kind: u32,
    /// How many it holds.
    pub count: u32,
}

impl Component for Stock {}

impl Writable for Stock {}

/// Makes its entity's [`Job`](crate::Job) a haul: its worker takes up to `count` items from
/// `from`'s [`Stock`] at the job's `at`, carries them to tile `to`, and adds them to `into`'s.
///
/// - **One claim, both ends.** The worker that claims the job holds it from the pick-up to the
///   drop. The job's `touch` holds at both ends, and its `work` is ticks spent putting the load
///   down.
/// - **Picking up.** The worker takes what `from` holds, up to `count`. One that finds none there
///   lets the job go.
/// - **Open.** A haul is open to a claim only while `count` isn't 0, `from` holds items and `into`
///   is a stock of their kind. A worker holding one that stops being so lets it go: before the
///   pick-up if either end goes, after it if `into` goes. The game cancels a haul it no longer
///   wants, as it does a done job.
/// - **Not lost, never doubled.** Items are always in one place: a stock or a worker's load. A
///   worker that lets a job go while it carries puts its load down where it stands, as a new
///   stock. Only a worker despawned with a load takes it away.
/// - **Repeats.** A haul that `repeat`s carries again each time it's done, until `from` runs out,
///   as a standing order to keep a furnace fed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub struct Haul {
    /// The entity whose stock it takes from, at the job's `at`.
    pub from: Option<Entity>,
    /// The entity whose stock it brings to, at `to`.
    pub into: Option<Entity>,
    /// The tile it's brought to, a column and row.
    pub to: [i64; 2],
    /// The most items it carries at once.
    pub count: u32,
}

impl Component for Haul {
    fn cleared() -> &'static [&'static str] {
        &["from", "into"]
    }
}

impl Writable for Haul {}

impl Haul {
    /// Whether it may be claimed: `count` isn't 0, `from` holds items and `into` is a stock of
    /// their kind.
    fn ready(&self, world: &World) -> bool {
        let stock = |end: Option<Entity>| end.and_then(|end| world.get::<Stock>(end));
        let (Some(from), Some(into)) = (stock(self.from), stock(self.into)) else {
            return false;
        };
        self.count > 0 && from.count > 0 && from.kind == into.kind
    }
}

/// Whether `job` isn't a haul, or is one that may be claimed.
pub(crate) fn ready(world: &World, job: Entity) -> bool {
    world.get::<Haul>(job).is_none_or(|haul| haul.ready(world))
}

/// A haul as the board scanned it at the tick's start.
#[derive(Clone, Copy)]
pub(crate) struct Ends {
    pub(crate) to: [i64; 2],
    pub(crate) count: u32,
    /// `from`'s kind and count, if it's a stock.
    pub(crate) from: Option<(u32, u32)>,
    /// `into`'s kind, if it's a stock.
    pub(crate) into: Option<u32>,
}

impl Ends {
    /// The ends of `haul` in `world`.
    pub(crate) fn of(world: &World, haul: &Haul) -> Self {
        let stock = |end: Option<Entity>| end.and_then(|end| world.get::<Stock>(end));
        Self {
            to: haul.to,
            count: haul.count,
            from: stock(haul.from).map(|stock| (stock.kind, stock.count)),
            into: stock(haul.into).map(|stock| stock.kind),
        }
    }

    /// Whether a haul with these ends may be claimed: `count` isn't 0, `from` holds items and
    /// `into` is a stock of their kind.
    pub(crate) fn ready(&self) -> bool {
        self.hold(false, 0)
    }

    /// Whether a worker may go on with it: one carrying a load of `kind` needs `into` a stock of
    /// that kind, and one not carrying needs the haul ready to pick up.
    pub(crate) fn hold(&self, carrying: bool, kind: u32) -> bool {
        match (carrying, self.from) {
            (true, _) => self.into == Some(kind),
            (false, Some((from, count))) => self.count > 0 && count > 0 && self.into == Some(from),
            (false, None) => false,
        }
    }
}

/// What [`take`] took from a haul's source stock, and whether that emptied it.
pub(crate) struct Taken {
    pub(crate) load: Stock,
    /// The source entity if taking emptied its stock.
    pub(crate) emptied: Option<Entity>,
}

/// Takes from haul `job`'s source what its worker carries: up to its `count` items, if both ends
/// are stocks of one kind. Returns the load, whose count may be 0, and whether its source emptied.
pub(crate) fn take(world: &mut World, job: Entity) -> Option<Taken> {
    let haul = *world.get::<Haul>(job)?;
    let from_entity = haul.from?;
    let kind = world.get::<Stock>(haul.into?)?.kind;
    let from = world.get_mut::<Stock>(from_entity)?;
    if from.kind != kind {
        return None;
    }
    let count = haul.count.min(from.count);
    if count > 0 {
        from.count -= count;
    }
    let emptied = (count > 0 && from.count == 0).then_some(from_entity);
    Some(Taken {
        load: Stock { kind, count },
        emptied,
    })
}

/// Whether [`deliver`] placed the worker's load, and whether it refilled an empty destination.
pub(crate) struct Delivered {
    pub(crate) ok: bool,
    /// The destination entity if delivery refilled it from empty.
    pub(crate) refilled: Option<Entity>,
}

/// Adds `worker`'s load to haul `job`'s destination, if `job` is a haul. Returns whether the load
/// went in and whether that refilled an empty stock: `ok` is true for a job that isn't a haul,
/// false for a destination that isn't a stock of the load's kind or would pass `u32::MAX` items.
pub(crate) fn deliver(world: &mut World, worker: Entity, job: Entity) -> Delivered {
    let Some(&Haul { into, .. }) = world.get::<Haul>(job) else {
        return Delivered {
            ok: true,
            refilled: None,
        };
    };
    let held = world.get::<Worker>(worker).expect("a worker");
    let (count, kind) = (held.load, held.load_kind);
    let Some(into_entity) = into else {
        return Delivered {
            ok: false,
            refilled: None,
        };
    };
    let Some(into_stock) = world
        .get_mut::<Stock>(into_entity)
        .filter(|into| into.kind == kind)
    else {
        return Delivered {
            ok: false,
            refilled: None,
        };
    };
    let Some(sum) = into_stock.count.checked_add(count) else {
        return Delivered {
            ok: false,
            refilled: None,
        };
    };
    let was_empty = into_stock.count == 0;
    into_stock.count = sum;
    let refilled = (was_empty && sum > 0).then_some(into_entity);
    world.get_mut::<Worker>(worker).expect("a worker").load = 0;
    Delivered { ok: true, refilled }
}

/// Puts down what `worker` carries, if anything, as a new [`Stock`] on the tile its walker is on:
/// a child of its grid, `default`'s for a walker without one, at the tile's middle.
///
/// A worker without a [`Walker`] has no tile to put its load on and keeps what it carries.
pub(crate) fn put_down(world: &mut World, worker: Entity, default: Entity) {
    let Some(walker) = world.get::<Walker>(worker) else {
        return;
    };
    let (grid, tile) = (walker.grid.unwrap_or(default), walker.tile);
    let Some(held) = world.get_mut::<Worker>(worker).filter(|held| held.load > 0) else {
        return;
    };
    let stock = Stock {
        kind: held.load_kind,
        count: held.load,
    };
    held.load = 0;
    let middle = TileWorld::middle(tile).extend(0.0);
    let pile = world.spawn((stock, Transform::from_translation(middle)));
    if world.get::<PathGrid>(grid).is_some() {
        world
            .set_parent(pile, Some(grid))
            .expect("a grid takes children");
    }
}
