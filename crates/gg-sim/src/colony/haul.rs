//! Hauling: items held in stocks, and jobs whose worker carries items from one stock to another.

use super::Walker;
use super::work::{Job, Worker};
use crate::ecs::Writable;
use crate::{
    Component, Entity, EntityId, Footprint, Machine, PathGrid, Reflect, TileWorld, Transform, World,
};

/// Items an entity holds: `count` items of kind `kind`. A pile on the ground, a storehouse's stock
/// of a kind, or what a blueprint was brought.
///
/// - **Kinds.** What a kind is, as stone or planks, is the game's: hauls move items only between
///   stocks of one kind. In a world with [`ItemNames`](crate::ItemNames), it's one of those.
/// - **Where.** Where it lies is its entity's. A [`Haul`] names the tiles its worker walks to. A
///   load a worker puts down where it stands merges into an existing pile of its kind on that tile
///   or spawns a new stock, a child of the worker's grid at the tile's middle, which the game
///   draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub struct Stock {
    /// What kind of item it holds.
    pub kind: u32,
    /// How many it holds.
    pub count: u32,
    /// How many items claimed hauls have reserved to pick up.
    #[reflect(default = 0)]
    pub reserved: u32,
}

impl Component for Stock {}

impl Writable for Stock {}

/// Makes its entity's [`Job`] a haul: its worker takes up to `count` items from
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
    /// Whether it may be claimed: `count` isn't 0, `from` holds unreserved items and `into` is a
    /// stock of their kind.
    fn ready(&self, world: &World) -> bool {
        let stock = |end: Option<Entity>| end.and_then(|end| world.get::<Stock>(end));
        let (Some(from), Some(into)) = (stock(self.from), stock(self.into)) else {
            return false;
        };
        self.count > 0 && from.count > from.reserved && from.kind == into.kind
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
    /// `from`'s kind, count and reserved, if it's a stock.
    pub(crate) from: Option<(u32, u32, u32)>,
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
            from: stock(haul.from).map(|stock| (stock.kind, stock.count, stock.reserved)),
            into: stock(haul.into).map(|stock| stock.kind),
        }
    }

    /// Whether a haul with these ends may be claimed: `count` isn't 0, `from` holds unreserved
    /// items and `into` is a stock of their kind.
    pub(crate) fn ready(&self) -> bool {
        match self.from {
            Some((from, count, reserved)) => {
                self.count > 0 && count > reserved && self.into == Some(from)
            }
            None => false,
        }
    }

    /// Whether a worker may go on with it: one carrying a load of `kind` needs `into` a stock of
    /// that kind, and one not carrying needs `from` holding items and `into` of their kind.
    pub(crate) fn hold(&self, carrying: bool, kind: u32) -> bool {
        match (carrying, self.from) {
            (true, _) => self.into == Some(kind),
            (false, Some((from, count, _))) => {
                self.count > 0 && count > 0 && self.into == Some(from)
            }
            (false, None) => false,
        }
    }
}

/// Reserves haul `job`'s `count` on its source stock, returning that stock if `reserved` changed.
pub(crate) fn reserve(world: &mut World, job: Entity) -> Option<Entity> {
    let haul = *world.get::<Haul>(job)?;
    let from = haul.from?;
    if haul.count == 0 {
        return None;
    }
    let stock = world.get_mut::<Stock>(from)?;
    let prev = stock.reserved;
    stock.reserved = stock.reserved.saturating_add(haul.count);
    (stock.reserved != prev).then_some(from)
}

/// Releases haul `job`'s `count` from its source stock's `reserved`, returning that stock if
/// `reserved` changed.
pub(crate) fn unreserve(world: &mut World, job: Entity) -> Option<Entity> {
    let haul = *world.get::<Haul>(job)?;
    let from = haul.from?;
    if haul.count == 0 {
        return None;
    }
    let stock = world.get_mut::<Stock>(from)?;
    let prev = stock.reserved;
    stock.reserved = stock.reserved.saturating_sub(haul.count);
    (stock.reserved != prev).then_some(from)
}

/// What [`take`] took from a haul's source stock, and the source entity if its stock changed.
pub(crate) struct Taken {
    pub(crate) load: Stock,
    /// The source entity if taking changed its stock's count or reserved.
    pub(crate) from: Option<Entity>,
}

/// Takes from haul `job`'s source what its worker carries: up to its `count` items, if both ends
/// are stocks of one kind. Subtracts `haul.count` from `from.reserved` and returns the load, whose
/// count may be 0, and the source entity if its stock changed.
pub(crate) fn take(world: &mut World, job: Entity) -> Option<Taken> {
    let haul = *world.get::<Haul>(job)?;
    let from_entity = haul.from?;
    let kind = world.get::<Stock>(haul.into?)?.kind;
    let from = world.get_mut::<Stock>(from_entity)?;
    if from.kind != kind {
        return None;
    }
    let count = haul.count.min(from.count);
    let prev_reserved = from.reserved;
    if count > 0 {
        from.count -= count;
    }
    from.reserved = from.reserved.saturating_sub(haul.count);
    let changed = count > 0 || from.reserved != prev_reserved;
    Some(Taken {
        load: Stock {
            kind,
            count,
            reserved: 0,
        },
        from: changed.then_some(from_entity),
    })
}

/// Whether [`deliver`] placed the worker's load, and the destination stock if items went in.
pub(crate) struct Delivered {
    pub(crate) ok: bool,
    /// The destination entity if delivery added items to its stock.
    pub(crate) refilled: Option<Entity>,
}

/// Adds `worker`'s load to haul `job`'s destination, if `job` is a haul. Returns whether the load
/// went in and the destination stock if items were added: `ok` is true for a job that isn't a
/// haul, false for a destination that isn't a stock of the load's kind or would pass `u32::MAX`
/// items.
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
    into_stock.count = sum;
    let refilled = (sum > 0 && count > 0).then_some(into_entity);
    world.get_mut::<Worker>(worker).expect("a worker").load = 0;
    Delivered { ok: true, refilled }
}

/// Puts down what `worker` carries, if anything, on the tile its walker is on: merges into an
/// eligible pile of the same kind on that tile, or spawns a new [`Stock`] child of its grid
/// (`default`'s for a walker without one) at the tile's middle. Returns the merged stock entity,
/// if any.
///
/// A worker without a [`Walker`] has no tile to put its load on and keeps what it carries.
pub(crate) fn put_down(world: &mut World, worker: Entity, default: Entity) -> Option<Entity> {
    let walker = world.get::<Walker>(worker)?;
    let (grid, tile) = (walker.grid.unwrap_or(default), walker.tile);
    let (load, load_kind) = match world.get::<Worker>(worker) {
        Some(held) if held.load > 0 => (held.load, held.load_kind),
        _ => return None,
    };
    let mut target: Option<(EntityId, Entity)> = None;
    let has_grid = world.get::<PathGrid>(grid).is_some();
    if has_grid && let Ok(children) = world.children(grid) {
        let has_hauls = world.component::<Haul>().is_some();
        for child in children {
            let Some(stock) = world.get::<Stock>(child) else {
                continue;
            };
            if stock.kind != load_kind
                || stock.count == 0
                || stock.count.checked_add(load).is_none()
            {
                continue;
            }
            let Some(transform) = world.get::<Transform>(child) else {
                continue;
            };
            if TileWorld::tile_at(transform.translation.truncate()) != Some(tile) {
                continue;
            }
            if world.get::<Footprint>(child).is_some()
                || world.get::<Machine>(child).is_some()
                || world.get::<Job>(child).is_some()
            {
                continue;
            }
            let Some(id) = world.id(child) else {
                continue;
            };
            if target.is_some_and(|(best_id, _)| id >= best_id) {
                continue;
            }
            let is_haul_into = has_hauls
                && world.query::<(Entity, &Haul)>().any(|(h, haul)| {
                    haul.into == Some(child) && world.get::<Job>(h).is_none_or(|job| !job.done)
                });
            if is_haul_into {
                continue;
            }
            target = Some((id, child));
        }
    }
    world.get_mut::<Worker>(worker).expect("a worker").load = 0;
    if let Some((_, merged)) = target {
        let stock = world.get_mut::<Stock>(merged).expect("an eligible stock");
        stock.count += load;
        return Some(merged);
    }
    let stock = Stock {
        kind: load_kind,
        count: load,
        reserved: 0,
    };
    let middle = TileWorld::middle(tile).extend(0.0);
    let pile = world.spawn((stock, Transform::from_translation(middle)));
    if has_grid {
        world
            .set_parent(pile, Some(grid))
            .expect("a grid takes children");
    }
    None
}
