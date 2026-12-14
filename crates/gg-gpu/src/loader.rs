//! A lock that keeps the Vulkan loader's lists of drivers and devices whole while a thread walks
//! them.
//!
//! The loader keeps each instance's drivers, and each driver's devices, in lists. Some calls walk
//! every instance's lists, whatever instance or device they're for: naming an object, making a
//! swapchain, and finding a device's function the loader hasn't cached (`loader_get_icd_and_device`
//! in its `loader.c`). Others change them:
//!
//! - Making a device adds it to its driver's list, and destroying one takes it out.
//! - An instance's first `vkEnumeratePhysicalDevices` unloads the drivers that found no GPU, such as
//!   Mesa's for GPUs the machine lacks.
//! - Making or destroying an instance changes the list of instances.
//!
//! Loaders up to at least 1.4.309, Debian 13's, walk the lists under one mutex and change them under
//! another. So a walk can read what another thread just freed, and crash. Two renderers can do that
//! to each other: the editor's thumbnails make and destroy one while the game's renderer names its
//! objects, and the cooker's tests bake on several threads at once. gg-gpu makes every such call
//! under [`changing`] or [`walking`], so none overlaps a call that changes the lists.
//!
//! A call holds the lock through the driver's work. So it mustn't wait on another thread that takes
//! the lock meanwhile, or the two wait on each other. Calls that wait on the GPU or the window
//! system, such as acquiring and presenting images, walk no lists and stay outside it.

use std::sync::{PoisonError, RwLock};

/// Held to write while a call changes the loader's lists, and to read while one walks them.
static LISTS: RwLock<()> = RwLock::new(());

/// Runs `call`, which changes the loader's lists, while no other thread walks or changes them.
///
/// `call` mustn't run [`changing`] or [`walking`] itself: the thread holds the lock.
pub(crate) fn changing<T>(call: impl FnOnce() -> T) -> T {
    let _held = LISTS.write().unwrap_or_else(PoisonError::into_inner);
    call()
}

/// Runs `call`, which walks the loader's lists, while no other thread changes them.
///
/// `call` mustn't run [`changing`] or [`walking`] itself: a thread that reads the lock twice can
/// wait on a writer queued between.
pub(crate) fn walking<T>(call: impl FnOnce() -> T) -> T {
    let _held = LISTS.read().unwrap_or_else(PoisonError::into_inner);
    call()
}
