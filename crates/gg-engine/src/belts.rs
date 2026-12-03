//! Belts as transport lines: a line holds its items as gaps along its length, not as entities, so
//! moving a line's items costs about one update for the line, as Factorio's transport lines do.
//!
//! A [`Belt`] is a line along its entity's +X. Its items are gaps front first: each item's distance
//! to the item ahead. Moving the line shrinks one gap, the first that isn't packed, which moves that
//! item and every item behind it at once. A line feeds another at its front, takes and gives items
//! at points ([`Belt::insert`], [`Belt::take`]), and blocks when full. [`step_belts`] steps them,
//! and drawing draws their items as [`ItemLooks`] says.

use std::sync::Mutex;

use gg_renderer::Sprite;

use crate::ecs::Writable;
use crate::happenings::Happening;
use crate::{Component, Entity, EntityId, Reflect, World};

/// Steps in a unit along a belt. Lengths, speeds and gaps are whole steps, so every platform moves
/// items alike.
pub const BELT_STEPS: u32 = 256;

/// A transport line: items moving along its entity's +X from its start, at its origin, to its
/// front, `length` steps on ([`BELT_STEPS`] a unit).
///
/// - **Items.** `items` are front first. Each item's `gap` is its distance in steps to the item
///   ahead, or to the front for the first. Items keep `spacing` apart, and the first stops at the
///   front, so a line holds at most `length / spacing + 1`.
/// - **A step.** [`step_belts`] moves the items `speed` steps a tick toward the front. Items stop
///   behind the first that can't go on, packed `spacing` apart. Moving them costs the line about one
///   gap's change, however many items it holds.
/// - **Feeding.** An item at rest at the front moves onto `feeds` at `feeds_at` steps from its
///   start, if it has room there. A line takes at most one item a tick from the lines that feed it,
///   the one of least ID of those waiting. A line whose front can't go on holds its items: a full
///   line blocks the lines feeding it.
/// - **Points.** [`insert`](Self::insert) and [`take`](Self::take) give and take items at any point,
///   as an inserter does, where there's room or an item.
/// - **Waking.** As an item comes to rest at the front, the step wakes `wakes`, as
///   [`World::wake`](crate::World::wake) does: a machine starved of input rests until its input
///   arrives.
/// - **State.** It's a component, so the hash, snapshots, rewinds, peers and scene files carry its
///   items. `moving` is the step's: the items ahead of it are packed. 0 is always right, and a
///   scene may leave it so.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Belt {
    /// Its length, in steps: 2,048 is 8 units.
    #[reflect(default = 2048)]
    pub length: u32,
    /// Steps a tick its items move: 8 is 2 units a second.
    #[reflect(default = 8)]
    pub speed: u32,
    /// The fewest steps between two items' middles: 64, a quarter unit, packs 4 a unit.
    #[reflect(min = 1, default = 64)]
    pub spacing: u32,
    /// The line its front feeds, if any.
    pub feeds: Option<Entity>,
    /// Where items enter `feeds`, in steps from its start: 0 is its start, and a point on is a
    /// side-load. Points nearer its front than its spacing take nothing.
    pub feeds_at: u32,
    /// What an item coming to rest at its front wakes, if anything.
    pub wakes: Option<Entity>,
    /// Its items, front first.
    pub items: Vec<BeltItem>,
    /// The step's: the items before it are packed.
    pub moving: u32,
}

/// An item on a [`Belt`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub struct BeltItem {
    /// Steps to the item ahead, or to the front for the first.
    pub gap: u32,
    /// What it is: the game's number, which picks its look from the world's [`ItemLooks`].
    pub kind: u32,
}

impl Component for Belt {
    fn cleared() -> &'static [&'static str] {
        &["feeds", "wakes"]
    }

    fn heap_bytes(&self) -> usize {
        self.items.capacity() * size_of::<BeltItem>()
    }
}

impl Writable for Belt {}

impl Default for Belt {
    fn default() -> Self {
        Self {
            length: 2048,
            speed: 8,
            spacing: 64,
            feeds: None,
            feeds_at: 0,
            wakes: None,
            items: Vec::new(),
            moving: 0,
        }
    }
}

impl Belt {
    /// How many items it holds.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Each item's place, in steps from its start, and kind, front first.
    pub fn places(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        let mut ahead = 0u64;
        self.items.iter().map(move |item| {
            ahead += u64::from(item.gap);
            let at = u64::from(self.length).saturating_sub(ahead);
            (at as u32, item.kind)
        })
    }

    /// The kind of the item at rest at its front, if one is.
    pub fn front(&self) -> Option<u32> {
        let first = self.items.first()?;
        (first.gap == 0).then_some(first.kind)
    }

    /// Takes the item at rest at its front, and returns its kind.
    pub fn take_front(&mut self) -> Option<u32> {
        self.front()?;
        Some(self.remove(0))
    }

    /// Whether an item put at its start would go on: whether the last item is `spacing` or more
    /// from the start.
    pub fn room_at_start(&self) -> bool {
        self.room(0).is_some()
    }

    /// Puts an item of `kind` at `at` steps from its start, if it's at most `length` and the items
    /// either side are `spacing` or more away. Returns whether it went on.
    pub fn insert(&mut self, at: u32, kind: u32) -> bool {
        let Some((index, ahead)) = self.room(at) else {
            return false;
        };
        let from_front = self.length - at;
        let gap = from_front - ahead;
        if let Some(behind) = self.items.get_mut(index) {
            behind.gap -= gap;
        }
        // Room for as many as it holds at most, once, so a line's ticks don't allocate however its
        // items come and go.
        if self.items.len() == self.items.capacity() {
            let most = (self.length / self.spacing.max(1)) as usize + 1;
            self.items
                .reserve_exact(most.saturating_sub(self.items.len()).max(1));
        }
        self.items.insert(index, BeltItem { gap, kind });
        self.moving = self.moving.min(index as u32);
        true
    }

    /// Takes the item nearest `at` steps from its start within `reach` steps of it, the one nearer
    /// the front of two as near, and returns its kind.
    pub fn take(&mut self, at: u32, reach: u32) -> Option<u32> {
        let from_front = u64::from(self.length.checked_sub(at)?);
        let mut ahead = 0u64;
        let mut nearest: Option<(usize, u64)> = None;
        for (index, item) in self.items.iter().enumerate() {
            ahead += u64::from(item.gap);
            let off = ahead.abs_diff(from_front);
            if off <= u64::from(reach) && nearest.is_none_or(|(_, best)| off < best) {
                nearest = Some((index, off));
            }
            if ahead > from_front + u64::from(reach) {
                break;
            }
        }
        Some(self.remove(nearest?.0))
    }

    /// Where an item at `at` steps from its start would go: its index, and the distance from the
    /// front of the item that would be ahead of it, or 0 for none. `None` without room there.
    fn room(&self, at: u32) -> Option<(usize, u32)> {
        let from_front = self.length.checked_sub(at)?;
        let mut ahead = 0u32;
        for (index, item) in self.items.iter().enumerate() {
            let next = ahead.saturating_add(item.gap);
            if next > from_front {
                let fits = (index == 0 || from_front - ahead >= self.spacing)
                    && next - from_front >= self.spacing;
                return fits.then_some((index, ahead));
            }
            ahead = next;
        }
        let fits = self.items.is_empty() || from_front - ahead >= self.spacing;
        fits.then_some((self.items.len(), ahead))
    }

    /// Takes item `index` away, its gap going to the item behind, and returns its kind.
    fn remove(&mut self, index: usize) -> u32 {
        let item = self.items.remove(index);
        if let Some(behind) = self.items.get_mut(index) {
            behind.gap = behind.gap.saturating_add(item.gap);
        }
        self.moving = self.moving.min(index as u32);
        item.kind
    }

    /// Moves its items `speed` steps toward the front, as far as they go. Returns whether an item
    /// came to rest at the front.
    fn advance(&mut self) -> bool {
        let len = self.items.len() as u32;
        let mut moving = self.moving.min(len);
        let was_resting = self.items.first().is_some_and(|first| first.gap == 0);
        let mut left = self.speed;
        while left > 0 && moving < len {
            let item = &mut self.items[moving as usize];
            let least = if moving == 0 { 0 } else { self.spacing };
            if item.gap > least {
                let by = left.min(item.gap - least);
                item.gap -= by;
                left -= by;
                if item.gap > least {
                    break;
                }
            }
            moving += 1;
        }
        self.moving = moving;
        !was_resting && self.items.first().is_some_and(|first| first.gap == 0)
    }
}

/// How items on belts look, by kind. The world's are the one of least ID.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct ItemLooks {
    /// An item's side, in units of its line's space.
    #[reflect(min = 0.0, default = 0.25)]
    pub size: f32,
    /// Each kind's sprite, by kind. Items of a kind past the last don't draw.
    pub sprites: Vec<Sprite>,
}

impl Default for ItemLooks {
    fn default() -> Self {
        Self {
            size: 0.25,
            sprites: vec![Sprite::default()],
        }
    }
}

impl World {
    /// The world's [`ItemLooks`]: the one of least ID, if any.
    pub(crate) fn item_looks(&self) -> Option<&ItemLooks> {
        let looks = self.query::<(Entity, &ItemLooks)>();
        let id = |entity| self.id(entity);
        looks
            .min_by_key(|&(entity, _)| id(entity))
            .map(|(_, looks)| looks)
    }
}

/// Steps every [`Belt`] once: moves each line's items, then hands each item at rest at a front to
/// the line it feeds, then wakes what the arrivals wake.
///
/// Lines move on the job system's threads. Hand-offs go a line at a time, and their outcome doesn't
/// depend on the order: a line takes at most one item a tick, from the waiting line of least ID,
/// and a hand-off at a line's front doesn't change its room at its start or points. Wakes go in ID
/// order, and so do arrivals that scripts' `arrived` hooks hear in the next tick. So every run and
/// peer steps alike. Steady ticks allocate nothing.
pub fn step_belts(world: &mut World) {
    let _zone = gg_core::zone!();
    if world.component::<Belt>().is_none() {
        return;
    }
    if world.resource::<Lines>().is_none() {
        world.insert_resource(Lines::default());
    }
    let hears = world.hears();
    world.resource_scope(|world, lines: &mut Lines| {
        let (arrived, rested) = (&lines.arrived, &lines.rested);
        world
            .query_mut::<(Entity, &mut Belt)>()
            .par_for_each(|(entity, belt)| {
                if !belt.advance() {
                    return;
                }
                if hears && let Some(kind) = belt.front() {
                    rested
                        .lock()
                        .expect("no step panicked")
                        .push((entity, kind));
                }
                if let Some(wakes) = belt.wakes {
                    arrived.lock().expect("no step panicked").push(wakes);
                }
            });
        // Heard in ID order, before hand-offs move the items on.
        let rested = lines.rested.get_mut().expect("no step panicked");
        rested.sort_unstable_by_key(|&(line, _)| world.id(line));
        for &(line, kind) in rested.iter() {
            world.happened(Happening::Arrived { line, kind });
        }
        rested.clear();
        lines.hand_off(world);
        let woken = lines.arrived.get_mut().expect("no step panicked");
        woken.sort_unstable_by_key(|&entity| world.id(entity));
        woken.dedup();
        for &entity in woken.iter() {
            if world.contains(entity) {
                world.wake(entity).expect("alive");
            }
        }
        woken.clear();
    });
}

/// What [`step_belts`] keeps between ticks, for its memory.
#[derive(Default)]
struct Lines {
    /// By target's slot: the least ID of the lines waiting to hand it an item, or `u64::MAX`.
    claims: Vec<u64>,
    /// The lines with an item at rest at the front and a line to feed: each, its ID's bits, and
    /// the line it feeds.
    waiting: Vec<(Entity, u64, Entity)>,
    /// What this tick's arrivals wake.
    arrived: Mutex<Vec<Entity>>,
    /// This tick's arrivals, each line and its item's kind, while scripts hear them.
    rested: Mutex<Vec<(Entity, u32)>>,
}

/// Empty: a copy grows its own memory.
impl Clone for Lines {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Lines {
    /// Hands each item at rest at a front to the line it feeds, where it has room.
    fn hand_off(&mut self, world: &mut World) {
        self.claims.resize(world.slots(), u64::MAX);
        self.waiting.clear();
        for (entity, belt) in world.query::<(Entity, &Belt)>() {
            let Some(feeds) = belt.feeds.filter(|_| belt.front().is_some()) else {
                continue;
            };
            if world.get::<Belt>(feeds).is_none() {
                continue;
            }
            let id = world.id(entity).map_or(u64::MAX, EntityId::get);
            let claim = &mut self.claims[feeds.slot()];
            *claim = (*claim).min(id);
            self.waiting.push((entity, id, feeds));
        }
        for &(entity, id, feeds) in &self.waiting {
            if self.claims[feeds.slot()] != id {
                continue;
            }
            let belt = world.get::<Belt>(entity).expect("waiting");
            let (kind, at) = (belt.front().expect("waiting"), belt.feeds_at);
            let fed = world.get::<Belt>(feeds).expect("waiting");
            // A point nearer the front than the spacing takes nothing, so an item handed on is
            // never at rest at the front in the tick it arrives.
            if at > fed.length.saturating_sub(fed.spacing) || fed.room(at).is_none() {
                continue;
            }
            let fed = world.get_mut::<Belt>(feeds).expect("waiting");
            fed.insert(at, kind);
            let belt = world.get_mut::<Belt>(entity).expect("waiting");
            belt.take_front();
        }
        for &(_, _, feeds) in &self.waiting {
            self.claims[feeds.slot()] = u64::MAX;
        }
    }
}

#[cfg(test)]
mod tests;
