//! What the engine's tests share: the world's ([`crate::test_support`]), a ticker for test layers'
//! commands, values a layer and its ticker share, and the shapes an egui pass paints, in
//! development builds, which have the UI.

#[cfg(feature = "dev")]
use egui::Shape;
#[cfg(feature = "dev")]
use egui::epaint::ClippedShape;

use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use crate::{Commands, Tick, Ticker, Ticks, World};

pub(crate) use crate::test_support::*;

/// A ticker whose tick has `apply` apply `commands`, for a test layer's [`Layer::ticks`].
///
/// `commands` is a [`Queued`](crate::Queued) the layer pushes to from its frames, or a `Vec` that
/// only the test, a replay or a session's peers fill.
///
/// [`Layer::ticks`]: crate::Layer::ticks
pub(crate) fn applying<Q, F>(commands: Q, apply: F) -> Ticks
where
    Q: Commands + Send + 'static,
    F: FnMut(&mut World, Tick, &mut Q) + Send + 'static,
{
    Ticks::new(Applying { commands, apply })
}

/// [`applying`]'s ticker.
struct Applying<Q, F> {
    commands: Q,
    apply: F,
}

impl<Q, F> Ticker for Applying<Q, F>
where
    Q: Commands + Send,
    F: FnMut(&mut World, Tick, &mut Q) + Send,
{
    fn tick(&mut self, world: &mut World, tick: Tick) {
        (self.apply)(world, tick, &mut self.commands);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// A value that a test, a layer and the layer's ticker share, borrowed like a `RefCell`'s.
///
/// A ticker is `Send`, so it can't hold an `Rc`. A borrow while another is out panics, as a
/// `RefCell`'s mutable borrow does, instead of waiting forever.
#[derive(Debug, Default)]
pub(crate) struct Shared<T>(Arc<Mutex<T>>);

impl<T> Shared<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Arc::new(Mutex::new(value)))
    }

    pub(crate) fn borrow(&self) -> MutexGuard<'_, T> {
        match self.0.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => panic!("a shared value is already borrowed"),
        }
    }

    pub(crate) fn borrow_mut(&self) -> MutexGuard<'_, T> {
        self.borrow()
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// The shapes a pass's `shapes` paint, in painting order, each [`Shape::Vec`] flattened in place.
#[cfg(feature = "dev")]
pub(crate) fn painted(shapes: &[ClippedShape]) -> Vec<&Shape> {
    fn add<'a>(shape: &'a Shape, painted: &mut Vec<&'a Shape>) {
        match shape {
            Shape::Vec(shapes) => {
                for shape in shapes {
                    add(shape, painted);
                }
            }
            shape => painted.push(shape),
        }
    }
    let mut painted = Vec::new();
    for clipped in shapes {
        add(&clipped.shape, &mut painted);
    }
    painted
}
