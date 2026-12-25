//! A layer's ticker: what runs at each tick, apart from the layer's frames.

use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gg_core::Result;
use gg_core::math::Vec2;
#[cfg(feature = "dev")]
use subsecond::HotFn;

use super::{Commands, LookMotion};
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

    /// Takes in what the layer pushed since the last tick, with all the motion it looks by, for a
    /// tick that isn't one of a frame's.
    pub(crate) fn receive_whole(&mut self) {
        if let Some(commands) = self.0.commands() {
            commands.receive();
            commands.share(1.0);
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

/// How the ticks of a frame's batch share the motion the layers look by ([`Queue::look`]), in ticks'
/// time.
///
/// Motion comes in with the frame that runs the ticks, as if evenly since the frame before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Share {
    /// The time from the frame before to the frame. 0 has the first tick take all the motion.
    pub(crate) frame: f64,
    /// The time from the end of the batch's last tick to the frame.
    pub(crate) after: f64,
}

impl Share {
    /// The part of the frame's motion not yet taken that a tick takes, with `left` ticks of the
    /// batch to come after it: that of the time up to its end.
    pub(crate) fn part(self, left: u64) -> f32 {
        let rest = left as f64 + self.after;
        // The batch's first tick starts before the frame before, where earlier motion covers it.
        let covered = self.frame.min(rest + 1.0);
        match covered > 0.0 {
            true => (1.0 - rest / covered).clamp(0.0, 1.0) as f32,
            false => 1.0,
        }
    }
}

/// Commands a layer queues for its ticks.
///
/// The layer pushes them in its frames, in `update` and `event`, while ticks run on their own
/// thread. Its ticker holds the queue's [`Queued`] end, and each tick applies what was pushed
/// before it started. A clone pushes to the same queue.
pub struct Queue<C> {
    pushed: Arc<Mutex<Pushed<C>>>,
}

/// What a layer pushed since its ticker last took it in.
struct Pushed<C> {
    commands: Vec<C>,
    /// The motion looked by since the last command, and what makes a command of it.
    motion: Vec2,
    look: Option<fn(Vec2) -> C>,
    /// The motion that `commands` hold.
    held: Vec2,
}

impl<C> Queue<C> {
    /// An empty queue.
    pub fn new() -> Self {
        Self {
            pushed: Arc::new(Mutex::new(Pushed {
                commands: Vec::new(),
                motion: Vec2::ZERO,
                look: None,
                held: Vec2::ZERO,
            })),
        }
    }

    /// Queues `command` for the next tick to start.
    ///
    /// All the motion looked by before it ([`look`](Self::look)) goes in that tick too, ahead of
    /// it. So a shot goes where the player was looking as they fired.
    pub fn push(&self, command: C) {
        let mut pushed = lock(&self.pushed);
        let motion = mem::take(&mut pushed.motion);
        if let Some(look) = pushed.look.filter(|_| motion != Vec2::ZERO) {
            pushed.held += motion;
            pushed.commands.push(look(motion));
        }
        pushed.commands.push(command);
    }

    /// Queues the mouse's motion `by` ([`Grab::Motion`](crate::Grab::Motion)) as commands `look`
    /// makes, for ticks to turn the world's looks by ([`turn_looks`](crate::turn_looks)).
    ///
    /// Frames and ticks come at different rates, so the engine gives each tick the motion of the
    /// time it simulates. The view then turns evenly, up to a tick later than if the next tick took
    /// all of it. A frame draws a [`Look`](crate::Look) that turns its entity whole, or a
    /// first-person eye ([`CameraFollow::turn_with_look`](crate::CameraFollow::turn_with_look)),
    /// turned by the motion no tick has taken yet, so it isn't late at all. An eye whose offset
    /// swings about its target ([`turn_with_target`](crate::CameraFollow::turn_with_target)) waits
    /// for the ticks. So have each tick turn the looks by every such command, or don't queue the
    /// motion.
    pub fn look(&self, by: Vec2, look: fn(Vec2) -> C) {
        let mut pushed = lock(&self.pushed);
        pushed.motion += by;
        pushed.look = Some(look);
    }

    /// Runs `edit` on the commands pushed since a frame last took them in for its ticks.
    ///
    /// A layer merges a command into the one before it this way, or finds whether it pushed one
    /// already. Where frames come faster than ticks, a tick may yet have commands of earlier
    /// frames to apply, which aren't among them. Nor is motion looked by since the last command.
    pub fn with_pending<R>(&self, edit: impl FnOnce(&mut Vec<C>) -> R) -> R {
        edit(&mut lock(&self.pushed).commands)
    }

    /// The queue's end for the layer's ticker, which applies what's pushed.
    pub fn queued(&self) -> Queued<C> {
        Queued {
            pushed: Arc::clone(&self.pushed),
            taken: Vec::new(),
            look: None,
            earlier: Vec2::ZERO,
            now: Vec2::ZERO,
            held: Vec2::ZERO,
            ticked: Vec2::ZERO,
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
    pushed: Arc<Mutex<Pushed<C>>>,
    taken: Vec<C>,
    look: Option<fn(Vec2) -> C>,
    /// The motion no tick has: what frames before the latest left, and the latest's.
    earlier: Vec2,
    now: Vec2,
    /// The motion that `taken` holds.
    held: Vec2,
    /// The motion the latest tick took.
    ticked: Vec2,
}

impl<C> Queued<C> {
    /// Queues a command of the motion `by`, if there's any.
    fn turn(&mut self, by: Vec2) {
        if let Some(look) = self.look.filter(|_| by != Vec2::ZERO) {
            self.held += by;
            self.taken.push(look(by));
        }
    }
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
        let shared = Arc::clone(&self.pushed);
        let mut pushed = lock(&shared);
        self.look = pushed.look.or(self.look);
        self.earlier += mem::replace(&mut self.now, mem::take(&mut pushed.motion));
        if !pushed.commands.is_empty() {
            // The commands came after the motion that earlier frames left.
            let earlier = mem::take(&mut self.earlier);
            self.turn(earlier);
        }
        self.held += mem::take(&mut pushed.held);
        if self.taken.is_empty() {
            mem::swap(&mut self.taken, &mut pushed.commands);
        } else {
            self.taken.append(&mut pushed.commands);
        }
    }

    fn share(&mut self, part: f32) {
        let now = self.now * part;
        self.now -= now;
        let earlier = mem::take(&mut self.earlier);
        self.turn(earlier + now);
        self.ticked = mem::take(&mut self.held);
    }

    fn motion(&self) -> LookMotion {
        LookMotion {
            ticked: self.ticked,
            waiting: self.earlier + self.now,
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
fn lock<C>(pushed: &Mutex<Pushed<C>>) -> MutexGuard<'_, Pushed<C>> {
    pushed.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Reflect)]
    enum Does {
        Look(Vec2),
        Fire,
    }

    /// Each tick takes its share of the motion, and a command all the motion before it, in order.
    /// None is lost.
    #[test]
    fn ticks_share_the_motion_and_commands_follow_all_before_them() {
        let queue = Queue::new();
        let mut queued = queue.queued();
        let look = |x: f32| queue.look(Vec2::new(x, 0.0), Does::Look);
        let looks = |x: f32| Does::Look(Vec2::new(x, 0.0));
        let tick = |queued: &mut Queued<Does>, part| {
            queued.share(part);
            queued.drain().collect::<Vec<_>>()
        };
        // Two and a half ticks in a frame.
        let share = Share {
            frame: 2.5,
            after: 0.5,
        };
        look(3.0);
        look(2.0);
        queued.receive();
        assert_eq!(tick(&mut queued, share.part(1)), [looks(2.0)]);
        assert_eq!(tick(&mut queued, share.part(0)), [looks(2.0)]);
        assert_eq!(queued.motion().waiting.x, 1.0);
        // A frame of half a tick that ends on one: the motion left, then this frame's.
        look(4.0);
        queued.receive();
        let ends = Share {
            frame: 0.5,
            after: 0.0,
        };
        assert_eq!(tick(&mut queued, ends.part(0)), [looks(5.0)]);
        assert_eq!(tick(&mut queued, 1.0), []);
        // A shot between two motions, in a frame whose tick takes half of the second.
        look(1.0);
        queued.receive();
        look(2.0);
        queue.push(Does::Fire);
        look(6.0);
        queued.receive();
        let shot = [looks(1.0), looks(2.0), Does::Fire, looks(3.0)];
        assert_eq!(tick(&mut queued, 0.5), shot);
        let motion = queued.motion();
        assert_eq!((motion.ticked.x, motion.waiting.x), (6.0, 3.0));
    }
}
