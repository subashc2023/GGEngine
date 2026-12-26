//! What the engine asks of KosmicKrisp, the driver on macOS, before it loads.

/// KosmicKrisp's variable for the ways round Metal's faults it leaves out, by their numbers in
/// [its list](https://docs.mesa3d.org/drivers/kosmickrisp/workarounds.html).
const WORKAROUNDS_LEFT_OUT: &str = "MESA_KK_DISABLE_WORKAROUNDS";

/// Has KosmicKrisp's shaders load from buffers as fast as Metal does, unless the environment
/// already says which ways round Metal's faults to leave out.
///
/// On macOS 26, a kernel can miss what it wrote to a buffer itself, or its workgroup did, earlier in
/// the same dispatch. So KosmicKrisp marks every load and store of every shader `coherent` (its
/// workaround 6), which keeps them out of the nearest cache. Without it, Bistro's GPU frame takes 5%
/// less on an M5 Max, its rays' hits and its shading most.
///
/// Only a few of the engine's kernels read back what their dispatch wrote. They do so by volatile
/// loads and stores, which Metal neither keeps nor drops: `reread` in gg-renderer's
/// `shaders/trace.slang`. A new kernel that reads its own writes has to do the same.
///
/// # Safety
///
/// No other thread may exist yet, because it sets the environment.
pub unsafe fn quicken_loads() {
    if cfg!(target_os = "macos") && std::env::var_os(WORKAROUNDS_LEFT_OUT).is_none() {
        // SAFETY: the caller guarantees that no other thread exists yet to read the environment.
        unsafe { std::env::set_var(WORKAROUNDS_LEFT_OUT, "6") };
    }
}
