//! What the engine asks of KosmicKrisp, the driver on macOS, before it loads.

/// The environment variable that has KosmicKrisp's shaders load from buffers as fast as Metal does,
/// and its value. None on other systems.
///
/// A program sets it before its first [`Instance`](crate::Instance), unless it's set already.
///
/// It names, by their numbers in [the driver's
/// list](https://docs.mesa3d.org/drivers/kosmickrisp/workarounds.html), the ways round Metal's faults
/// to leave out. On macOS 26, a kernel can miss what it wrote to a buffer itself, or its workgroup did,
/// earlier in the same dispatch. So KosmicKrisp marks every load and store of every shader `coherent`
/// (its workaround 6), which keeps them out of the nearest cache. Without it, Bistro's GPU frame takes
/// 5% less on an M5 Max, its rays' hits and its shading most.
///
/// Only a few of the engine's kernels read back what their dispatch wrote. They do so by volatile
/// loads and stores, which Metal neither keeps nor drops: `reread` in gg-renderer's
/// `shaders/trace.slang`. A new kernel that reads its own writes has to do the same, and a test of
/// gg-renderer's (`kernels_that_load_what_they_write_are_known`) asks about each that might.
pub const QUICK_LOADS: Option<(&str, &str)> = if cfg!(target_os = "macos") {
    Some(("MESA_KK_DISABLE_WORKAROUNDS", "6"))
} else {
    None
};
