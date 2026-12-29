//! Belts as transport lines: a line holds its items as gaps along its length, not as entities, so
//! moving a line's items costs about one update for the line, as Factorio's transport lines do.
//!
//! A [`Belt`] is a line along its entity's +X. Its items are gaps front first: each item's distance
//! to the item ahead. Moving the line shrinks one gap, the first that isn't packed, which moves that
//! item and every item behind it at once. A line feeds another at its front, takes and gives items
//! at points ([`Belt::insert`], [`Belt::take`]), and blocks when full. [`step_belts`] steps them,
//! and drawing draws their items as [`ItemLooks`] says.

use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

use gg_renderer::Sprite;

use crate::ecs::{Mut, Writable};
use crate::happenings::{Happening, WorldHappenings, hears};
use crate::{Component, Entity, EntityId, Reflect, World, WorldSleep};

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
///   [`World::wake`](WorldSleep::wake) does: a machine starved of input rests until its input
///   arrives.
/// - **State.** It's a component, so the hash, snapshots, rewinds, peers and scene files carry its
///   items. `moving` is the step's: the items ahead of it are packed. 0 is always right, and a
///   scene may leave it so.
#[derive(Debug, PartialEq, Reflect)]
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
    pub items: BeltItems,
    /// The step's: the items before it are packed.
    pub moving: u32,
}

impl Clone for Belt {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            ..*self
        }
    }

    /// Copies into its own items' memory, so a snapshot into a kept world doesn't allocate.
    fn clone_from(&mut self, source: &Self) {
        // Every field by name, so a field added can't be missed.
        let Self {
            length,
            speed,
            spacing,
            feeds,
            feeds_at,
            wakes,
            items,
            moving,
        } = source;
        self.length = *length;
        self.speed = *speed;
        self.spacing = *spacing;
        self.feeds = *feeds;
        self.feeds_at = *feeds_at;
        self.wakes = *wakes;
        self.items.clone_from(items);
        self.moving = *moving;
    }
}

/// An item on a [`Belt`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub struct BeltItem {
    /// Steps to the item ahead, or to the front for the first.
    pub gap: u32,
    /// What it is: the game's number, which picks its look from the world's [`ItemLooks`]. Where
    /// it's an item of the mods' data, the world's [`ItemNames`](crate::ItemNames) names it.
    pub kind: u32,
}

/// A [`Belt`]'s items, front first: a list of [`BeltItem`]s to everything but the world's hash,
/// which reads them as one sum.
///
/// Most lines' items move each tick, so the hash reads most lines each tick. A list would cost two
/// of the hash's mixes an item; the sum costs a multiply and an add an item, and one mix.
#[derive(Debug, Default)]
pub struct BeltItems {
    items: Vec<BeltItem>,
    cached_sum: AtomicU64,
    sum_valid: AtomicBool,
}

impl Clone for BeltItems {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            cached_sum: AtomicU64::new(self.cached_sum.load(Relaxed)),
            sum_valid: AtomicBool::new(self.sum_valid.load(Relaxed)),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.items.clone_from(&source.items);
        *self.cached_sum.get_mut() = source.cached_sum.load(Relaxed);
        *self.sum_valid.get_mut() = source.sum_valid.load(Relaxed);
    }
}

impl PartialEq for BeltItems {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
    }
}

impl Eq for BeltItems {}

/// The sum's multiplier: odd, so an item's change always changes the sum. It's π's fraction's
/// fourth 64-bit word, which none of the ECS's other constants is.
const ITEMS_SUM: u64 = 0x082e_fa98_ec4e_6c89;

const ITEMS_SUM_POW: [u64; 64] = {
    let mut table = [0u64; 64];
    table[0] = 1;
    let mut i = 1;
    while i < 64 {
        table[i] = table[i - 1].wrapping_mul(ITEMS_SUM);
        i += 1;
    }
    table
};

#[inline]
fn items_sum_pow(mut exp: usize) -> u64 {
    if exp < ITEMS_SUM_POW.len() {
        return ITEMS_SUM_POW[exp];
    }
    let mut acc = 1u64;
    let mut base = ITEMS_SUM;
    while exp > 0 {
        if exp & 1 != 0 {
            acc = acc.wrapping_mul(base);
        }
        base = base.wrapping_mul(base);
        exp >>= 1;
    }
    acc
}

impl BeltItems {
    /// The items' sum: each item's gap and kind as a word, the front's multiplied most often by
    /// [`ITEMS_SUM`]. Cached inline on [`BeltItems`] so steady-state hashes avoid chasing per-belt
    /// heap allocations.
    fn sum(&self) -> u64 {
        if self.sum_valid.load(Relaxed) {
            return self.cached_sum.load(Relaxed);
        }
        let sum = self.items.iter().fold(0u64, |sum, item| {
            let word = u64::from(item.gap) | u64::from(item.kind) << 32;
            sum.wrapping_mul(ITEMS_SUM).wrapping_add(word)
        });
        self.cached_sum.store(sum, Relaxed);
        self.sum_valid.store(true, Relaxed);
        sum
    }

    #[inline]
    fn decrease_gap(&mut self, index: usize, by: u32) -> u32 {
        self.items[index].gap -= by;
        if *self.sum_valid.get_mut() {
            let exp = self.items.len() - 1 - index;
            let delta = u64::from(by).wrapping_mul(items_sum_pow(exp));
            let sum = self.cached_sum.get_mut();
            *sum = sum.wrapping_sub(delta);
        }
        self.items[index].gap
    }
}

impl From<Vec<BeltItem>> for BeltItems {
    fn from(items: Vec<BeltItem>) -> Self {
        Self {
            items,
            cached_sum: AtomicU64::new(0),
            sum_valid: AtomicBool::new(false),
        }
    }
}

impl std::ops::Deref for BeltItems {
    type Target = Vec<BeltItem>;

    fn deref(&self) -> &Vec<BeltItem> {
        &self.items
    }
}

impl std::ops::DerefMut for BeltItems {
    fn deref_mut(&mut self) -> &mut Vec<BeltItem> {
        *self.sum_valid.get_mut() = false;
        &mut self.items
    }
}

/// A list of [`BeltItem`]s, except to the hash.
impl Reflect for BeltItems {
    fn describe(types: &mut crate::reflect::Types) -> gg_core::Result<crate::reflect::Type> {
        Vec::<BeltItem>::describe(types)
    }

    fn to_value(&self) -> crate::reflect::Value {
        self.items.to_value()
    }

    fn from_value(value: &crate::reflect::Value) -> gg_core::Result<Self> {
        Vec::from_value(value).map(Self::from)
    }

    fn with_value(&self, value: &crate::reflect::Value) -> gg_core::Result<Self> {
        self.items.with_value(value).map(Self::from)
    }

    fn set_value(&mut self, value: &crate::reflect::Value) -> gg_core::Result<()> {
        *self.sum_valid.get_mut() = false;
        self.items.set_value(value)
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        self.items.part(index)
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        *self.sum_valid.get_mut() = false;
        self.items.part_mut(index)
    }

    /// Its length, then its sum: a list's length tells where it ends. The world's measure counts
    /// those two words and two words an item, as a list of them would write, without summing.
    fn digest(&self, to: &mut crate::reflect::Digest<'_>) {
        if to.measuring() {
            to.count(16 + 16 * self.items.len() as u64);
            return;
        }
        to.word(self.items.len() as u64);
        to.word(self.sum());
    }

    fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
        self.items.entities_mut(each);
    }

    fn placeholder() -> gg_core::Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> gg_core::Result<Self> {
        Ok(self.clone())
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> gg_core::Result<()> {
        let other = crate::reflect::downcast_ref::<Self>(source)?;
        self.clone_from(other);
        Ok(())
    }

    fn as_list_mut(&mut self) -> Option<crate::reflect::ListTarget<'_>> {
        *self.sum_valid.get_mut() = false;
        self.items.as_list_mut()
    }
}

impl Component for Belt {
    fn cleared() -> &'static [&'static str] {
        &["feeds", "wakes"]
    }

    fn heap_bytes(&self) -> usize {
        self.items.capacity() * size_of::<BeltItem>()
    }

    /// The room [`insert`](Self::insert) keeps for as many items as it holds at most, 8 bytes
    /// each: so a line made long counts its room before an item takes it.
    fn made_bytes(&self, _world: &World) -> u64 {
        let most = u64::from(self.length / self.spacing.max(1)) + 1;
        most * 8
    }

    fn makes() -> bool {
        true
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
            items: BeltItems::default(),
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

    /// Whether an item put at its start would go on.
    pub(crate) fn has_room_at_start(&self) -> bool {
        self.room_at_start()
    }

    /// Minimum spacing in steps between consecutive items on this belt.
    pub(crate) fn spacing(&self) -> u32 {
        self.spacing
    }

    /// Whether the frontmost item sits past `length`, so taking the front item can open start room
    /// even while the belt stays non-empty.
    pub(crate) fn first_gap_exceeds_length(&self) -> bool {
        self.items
            .first()
            .is_some_and(|item| item.gap > self.length)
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
        // Room for up to what it holds at most, grown in steps so a huge length doesn't reserve
        // gigabytes for one item while normal lines stop allocating once warmed.
        if self.items.len() == self.items.capacity() {
            let most = ((self.length / self.spacing.max(1)) as usize).saturating_add(1);
            let grown = self.items.capacity().saturating_mul(2).max(64);
            let target = if self.items.capacity() < most {
                grown.min(most)
            } else {
                grown
            };
            let more = target.saturating_sub(self.items.len()).max(1);
            self.items.reserve_exact(more);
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

    /// Whether [`advance`](Self::advance) would change it: it has items still moving and a speed,
    /// or a `moving` past its items to bring back. A line that doesn't change brings no item to
    /// rest.
    fn moves(&self) -> bool {
        let len = self.items.len() as u32;
        self.moving > len || (self.speed > 0 && self.moving < len)
    }

    /// Moves its items `speed` steps toward the front, as far as they go. Returns whether an item
    /// came to rest at the front.
    fn advance(&mut self) -> bool {
        let len = self.items.len() as u32;
        let mut moving = self.moving.min(len);
        let was_resting = self.items.first().is_some_and(|first| first.gap == 0);
        let mut left = self.speed;
        while left > 0 && moving < len {
            let cur_gap = self.items.items[moving as usize].gap;
            let least = if moving == 0 { 0 } else { self.spacing };
            if cur_gap > least {
                let by = left.min(cur_gap - least);
                let remaining = self.items.decrease_gap(moving as usize, by);
                left -= by;
                if remaining > least {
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

/// Steps every [`Belt`] once: moves each line's items, then hands each item at rest at a front to
/// the line it feeds, then wakes what the arrivals wake.
///
/// Lines move on the job system's threads. Hand-offs go a line at a time, in ID order, and their
/// outcome doesn't depend on the order: a line takes at most one item a tick, from the waiting line
/// of least ID, and a hand-off at a line's front doesn't change its room at its start or points.
/// Wakes go in ID order, and so do arrivals that scripts' `arrived` hooks hear in the next tick. So
/// every run and peer steps alike. Steady ticks allocate nothing.
pub fn step_belts(world: &mut World) {
    let _zone = gg_core::zone!();
    let Some(belt) = world.component::<Belt>() else {
        return;
    };
    if world.resource::<Lines>().is_none() {
        world.insert_resource(Lines::default());
    }
    let hears = hears(world);
    let lines = world.rows_of(belt) as usize;
    world.resource_scope(|world, lines_kept: &mut Lines| {
        let (arrived, feeding) = (&mut lines_kept.arrived, &mut lines_kept.feeding);
        arrived.start(lines);
        feeding.start(lines);
        let (arrived, feeding, rested) = (&*arrived, &*feeding, &lines_kept.rested);
        // A line whose items all rest, full or empty, isn't written, so it isn't hashed again.
        world
            .query_mut::<(Entity, Mut<Belt>)>()
            .par_for_each(|(entity, mut belt)| {
                let came = belt.moves() && belt.advance();
                if belt.feeds.is_some() && belt.front().is_some() {
                    feeding.push(entity);
                }
                if !came {
                    return;
                }
                if hears && let Some(kind) = belt.front() {
                    rested
                        .lock()
                        .expect("no step panicked")
                        .push((entity, kind));
                }
                if let Some(wakes) = belt.wakes {
                    arrived.push(wakes);
                }
            });
        // Heard in ID order, before hand-offs move the items on.
        let rested = lines_kept.rested.get_mut().expect("no step panicked");
        rested.sort_unstable_by_key(|&(line, _)| world.id(line));
        for &(line, kind) in rested.iter() {
            world.happened(Happening::Arrived { line, kind });
        }
        rested.clear();
        lines_kept.hand_off(world);
        let mut woken = std::mem::take(&mut lines_kept.woken);
        lines_kept.arrived.by_id(world, &mut woken);
        woken.dedup();
        for &(_, entity) in &woken {
            world.wake(entity).expect("alive");
        }
        woken.clear();
        lines_kept.woken = woken;
    });
}

/// Entities that a step's jobs push, in any order, without a lock.
#[derive(Default)]
struct Pushed {
    /// Each entity's bits, `count` of them.
    entities: Vec<AtomicU64>,
    count: AtomicUsize,
}

impl Pushed {
    /// Empties it, with room for `most`.
    fn start(&mut self, most: usize) {
        if self.entities.len() < most {
            self.entities.resize_with(most, AtomicU64::default);
        }
        *self.count.get_mut() = 0;
    }

    /// Pushes `entity`. At most the room [`start`](Self::start) made are pushed.
    fn push(&self, entity: Entity) {
        let at = self.count.fetch_add(1, Relaxed);
        self.entities[at].store(entity.to_bits(), Relaxed);
    }

    /// Puts those pushed and alive in `world` into `into`, with their IDs, sorted by ID.
    fn by_id(&mut self, world: &World, into: &mut Vec<(EntityId, Entity)>) {
        let count = *self.count.get_mut();
        let pushed = self.entities[..count]
            .iter_mut()
            .map(|bits| *bits.get_mut());
        let entities = pushed.filter_map(Entity::from_bits);
        into.extend(entities.filter_map(|entity| Some((world.id(entity)?, entity))));
        into.sort_unstable();
    }
}

/// What [`step_belts`] keeps between ticks, for its memory.
#[derive(Default)]
struct Lines {
    /// By target's slot: the least ID of the lines waiting to hand it an item, or `u64::MAX`.
    claims: Vec<u64>,
    /// The lines with an item at rest at the front and a line to feed: each, its ID's bits, and
    /// the line it feeds.
    waiting: Vec<(Entity, u64, Entity)>,
    /// The lines with an item at rest at the front and a line to feed, as the jobs find them.
    feeding: Pushed,
    /// What this tick's arrivals wake, as the jobs find them, then by ID.
    arrived: Pushed,
    woken: Vec<(EntityId, Entity)>,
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
    /// Hands each item at rest at a front to the line it feeds, where it has room, in the feeding
    /// lines' ID order.
    fn hand_off(&mut self, world: &mut World) {
        self.claims.resize(world.slots(), u64::MAX);
        let mut feeding = std::mem::take(&mut self.woken);
        self.feeding.by_id(world, &mut feeding);
        self.waiting.clear();
        for &(id, entity) in &feeding {
            let belt = world.get::<Belt>(entity).expect("a line");
            let feeds = belt.feeds.expect("feeding");
            if world.get::<Belt>(feeds).is_none() {
                continue;
            }
            let claim = &mut self.claims[feeds.slot()];
            *claim = (*claim).min(id.get());
            self.waiting.push((entity, id.get(), feeds));
        }
        feeding.clear();
        self.woken = feeding;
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
