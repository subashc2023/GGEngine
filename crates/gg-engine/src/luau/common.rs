//! What the context's VMs hold in common, such as the modules' texts and the mods' data.
//!
//! A host and what it shares move to the tick thread together, so they're `Send`: `Arc` and
//! `Mutex` in place of `Rc` and `RefCell`. A host holds `RefCell`s, so it isn't `Sync`, and a
//! `Mutex` is the lock that needs only `Send`.
//!
//! One thread runs the VMs at a time, so a lock never waits. A value borrowed while borrowed, on
//! the same thread, panics, as a `RefCell`'s borrowed mutably does. Unlike a `RefCell`, two reads at
//! once panic too.

use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};

/// A value several hosts share.
pub(crate) struct Common<T>(Arc<Mutex<T>>);

impl<T> Common<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Arc::new(Mutex::new(value)))
    }

    /// Reads the value.
    ///
    /// # Panics
    ///
    /// - While it's borrowed.
    pub(crate) fn borrow(&self) -> MutexGuard<'_, T> {
        match self.0.try_lock() {
            Ok(guard) => guard,
            // A panic while it was borrowed left it as the panic found it, as a `RefCell`'s would
            // be.
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => panic!("a value the hosts share is already borrowed"),
        }
    }

    /// Writes the value, as [`borrow`](Self::borrow) reads it.
    ///
    /// # Panics
    ///
    /// - While it's borrowed.
    pub(crate) fn borrow_mut(&self) -> MutexGuard<'_, T> {
        self.borrow()
    }

    /// The value, if no other handle keeps it.
    #[cfg(test)]
    pub(crate) fn into_inner(self) -> Option<T> {
        let mutex = Arc::try_unwrap(self.0).ok()?;
        Some(
            mutex
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// A handle that doesn't keep the value.
    pub(crate) fn downgrade(&self) -> Gone<T> {
        Gone(Arc::downgrade(&self.0))
    }
}

impl<T> Clone for Common<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: Default> Default for Common<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

/// A [`Common`] handle that doesn't keep its value, like `rc::Weak`.
pub(crate) struct Gone<T>(Weak<Mutex<T>>);

impl<T> Gone<T> {
    /// The value, while a [`Common`] keeps it.
    pub(crate) fn upgrade(&self) -> Option<Common<T>> {
        self.0.upgrade().map(Common)
    }

    /// How many [`Common`]s keep the value.
    pub(crate) fn strong_count(&self) -> usize {
        self.0.strong_count()
    }

    /// Whether this handle is of `common`'s value.
    pub(crate) fn is(&self, common: &Common<T>) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&common.0))
    }
}

impl<T> Clone for Gone<T> {
    fn clone(&self) -> Self {
        Self(Weak::clone(&self.0))
    }
}
