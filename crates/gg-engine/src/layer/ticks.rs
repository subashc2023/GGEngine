//! A layer's ticker: what runs at each tick, apart from the layer's frames.

use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gg_core::Result;
#[cfg(feature = "dev")]
use subsecond::HotFn;

use super::Commands;
#[cfg(doc)]
use super::{Context, Layer};
use crate::reflect::{Reflect, Value};
use crate::{Tick, World};

/// What a layer runs at each tick, [64 a second](Tick::DT) at any frame rate.
///
/// A layer hands the engine its ticker as the run starts ([`Layer::ticks`]). The ticker then runs
/// on the tick thread, apart from the layer, so a tick never holds up a frame. It gets only the
/// world. So a tick goes by the world, the tick, its commands and what the ticker holds, never by
/// a frame's time, input or drawing.
///
/// In a development build the engine calls each method through subsecond's `HotFn`, as it calls a
/// layer's ([`Layer`]). So a patch reaches `tick` and what it calls directly.
pub trait Ticker: Send {
    /// Applies the commands queued since the last tick, in queue order, then runs the layer's
    /// systems in order.
    fn tick(&mut self, world: &mut World, tick: Tick);

    /// The commands the next tick applies.
    ///
    /// A recording keeps them, read just before each tick. A replay gives them back in place of
    /// what the layer queued, and a session's peers carry them. `None`, the default, is for a
    /// ticker that applies none. A layer queues them on a [`Queue`], whose [`Queued`] end the
    /// ticker holds.
    fn commands(&mut self) -> Option<&mut dyn Commands> {
        None
    }

    /// Called when a SyncTest (`--sync-test`) runs a tick again, as a copy of the world from the
    /// tick's start replaces the world, and again as the world comes back.
    ///
    /// The ticker moves what it keeps by a world's [serial](World::serial) to `world`, so its tick
    /// goes the same on the copy and on the world after. What it keeps by entity IDs holds in
    /// both. The default does nothing, for a ticker that keeps nothing by a world's serial.
    fn swapped(&mut self, world: &World) {
        let _ = world;
    }

    /// Called as another world takes the world's place between ticks, after each layer has picked
    /// up from it ([`Layer::restored`]).
    ///
    /// That is the tool API's `stop`, `scene new` and `scene open`, and a lockstep joiner's world
    /// giving way to its host's. The ticker finds again what it keeps of the world, such as
    /// entities it found by name. The default does nothing.
    fn restored(&mut self, world: &World) {
        let _ = world;
    }
}

/// A layer's ticker, as [`Layer::ticks`] hands it to the engine.
pub struct Ticks(pub(crate) Box<dyn Ticker>);

impl Ticks {
    /// Hands `ticker` to the engine.
    pub fn new<T: Ticker + 'static>(ticker: T) -> Self {
        #[cfg(feature = "dev")]
        let ticks = Self(Box::new(Hot(ticker)));
        #[cfg(not(feature = "dev"))]
        let ticks = Self(Box::new(ticker));
        ticks
    }

    /// A ticker that runs `tick` at each tick and applies no commands, for a layer whose tick
    /// only runs systems.
    ///
    /// `gg run` restarts the game in place for an edit inside `tick`, because [`Layer::ticks`]
    /// makes it. A named [`Ticker`]'s `tick` takes a patch instead.
    pub fn each<F: FnMut(&mut World, Tick) + Send + 'static>(tick: F) -> Self {
        Self::new(Each(tick))
    }

    pub(crate) fn tick(&mut self, world: &mut World, tick: Tick) {
        self.0.tick(world, tick);
    }

    pub(crate) fn commands(&mut self) -> Option<&mut dyn Commands> {
        self.0.commands()
    }

    pub(crate) fn swapped(&mut self, world: &World) {
        self.0.swapped(world);
    }

    pub(crate) fn restored(&mut self, world: &World) {
        self.0.restored(world);
    }

    /// Takes in what the layer pushed since the last tick ([`Commands::receive`]).
    pub(crate) fn receive(&mut self) {
        if let Some(commands) = self.0.commands() {
            commands.receive();
        }
    }
}

/// [`Ticks::each`]'s ticker.
struct Each<F>(F);

impl<F: FnMut(&mut World, Tick) + Send> Ticker for Each<F> {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        (self.0)(world, tick);
    }
}

/// A ticker in a development build, each of its methods called through subsecond's `HotFn`.
///
/// [`Ticks::new`] is generic, so the game's crate makes `Hot<T>` for its own `T`, as it makes the
/// stack's `Hot<L>` for its layers. A patch then finds `T::tick` in its jump table.
#[cfg(feature = "dev")]
struct Hot<T>(T);

#[cfg(feature = "dev")]
impl<T: Ticker> Ticker for Hot<T> {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        HotFn::current(T::tick).call((&mut self.0, world, tick));
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        HotFn::current(T::commands).call((&mut self.0,))
    }

    fn swapped(&mut self, world: &World) {
        HotFn::current(T::swapped).call((&mut self.0, world));
    }

    fn restored(&mut self, world: &World) {
        HotFn::current(T::restored).call((&mut self.0, world));
    }
}

/// Commands a layer queues for its ticks.
///
/// The layer pushes them in its frames, in `update` and `event`, while ticks run on their own
/// thread. Its ticker holds the queue's [`Queued`] end, and each tick applies what was pushed
/// before it started. A clone pushes to the same queue.
pub struct Queue<C> {
    pushed: Arc<Mutex<Vec<C>>>,
}

impl<C> Queue<C> {
    /// An empty queue.
    pub fn new() -> Self {
        Self {
            pushed: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Queues `command` for the next tick to start.
    pub fn push(&self, command: C) {
        lock(&self.pushed).push(command);
    }

    /// Runs `edit` on the commands pushed since a tick last took them in.
    ///
    /// A layer merges a command into the one before it this way, such as the mouse's motion into
    /// the turn already queued, so each tick turns once by the motion since the tick before.
    pub fn with_pending<R>(&self, edit: impl FnOnce(&mut Vec<C>) -> R) -> R {
        edit(&mut lock(&self.pushed))
    }

    /// The queue's end for the layer's ticker, which applies what's pushed.
    pub fn queued(&self) -> Queued<C> {
        Queued {
            pushed: Arc::clone(&self.pushed),
            taken: Vec::new(),
        }
    }
}

impl<C> Default for Queue<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C> Clone for Queue<C> {
    fn clone(&self) -> Self {
        Self {
            pushed: Arc::clone(&self.pushed),
        }
    }
}

/// A ticker's end of a [`Queue`]: the commands its next tick applies.
///
/// As each tick starts, the engine takes in what the layer pushed since the last
/// ([`Commands::receive`]). The tick then drains them. A recording, a replay and a session's peers
/// read and fill them as they would a `Vec`'s.
pub struct Queued<C> {
    pushed: Arc<Mutex<Vec<C>>>,
    taken: Vec<C>,
}

impl<C> Queued<C> {
    /// Takes the tick's commands, in the order queued.
    pub fn drain(&mut self) -> std::vec::Drain<'_, C> {
        self.taken.drain(..)
    }

    /// The tick's commands, in the order queued.
    pub fn iter(&self) -> std::slice::Iter<'_, C> {
        self.taken.iter()
    }

    /// How many commands the tick has.
    pub fn len(&self) -> usize {
        self.taken.len()
    }

    /// Whether the tick has none.
    pub fn is_empty(&self) -> bool {
        self.taken.is_empty()
    }
}

impl<C: Reflect + Send> Commands for Queued<C> {
    fn len(&self) -> usize {
        self.taken.len()
    }

    fn value(&self, i: usize) -> Value {
        self.taken[i].to_value()
    }

    fn push(&mut self, value: &Value) -> Result<()> {
        self.taken.push(C::from_value(value)?);
        Ok(())
    }

    /// Fails, saying where, for a command that holds something opaque: no value makes it.
    fn check(&self, value: &Value) -> Result<()> {
        C::from_value(value).map(drop)
    }

    /// Takes in what the layer pushed since, after what the tick already has. Swapping the two
    /// lists keeps both memories, so a steady stream allocates nothing.
    fn receive(&mut self) {
        let mut pushed = lock(&self.pushed);
        if self.taken.is_empty() {
            mem::swap(&mut self.taken, &mut *pushed);
        } else {
            self.taken.append(&mut pushed);
        }
    }

    /// Empties the tick's commands. What the layer pushes meanwhile is the next tick's, so it
    /// stays: [`receive`](Commands::receive) first to empty both.
    fn clear(&mut self) {
        self.taken.clear();
    }
}

/// Locks `pushed`. Pushing, swapping and appending leave a `Vec` whole even as they panic, so a
/// poisoned lock is taken as it is.
fn lock<C>(pushed: &Mutex<Vec<C>>) -> MutexGuard<'_, Vec<C>> {
    pushed.lock().unwrap_or_else(PoisonError::into_inner)
}
