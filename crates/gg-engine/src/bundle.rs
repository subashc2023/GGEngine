//! What a run sets in its environment before any thread starts, for Vulkan on macOS.
//!
//! - An app bundle's Vulkan loader searches only the bundle, however the bundle starts. `gg ship`'s
//!   Info.plist sets `VK_LOADER_SEARCH_ONLY_IN_BUNDLE` through `LSEnvironment`, which Launch Services
//!   applies only to Finder and `open` launches. A bundle's executable run from a terminal, a script
//!   or a launcher would otherwise find the system's drivers and implicit layers too, such as
//!   MoltenVK from the SDK, and run unlike the same bundle opened from Finder.
//! - KosmicKrisp loads from buffers as fast as Metal does ([`gg_renderer::QUICK_LOADS`]).

use std::path::Path;

/// The loader's variable that keeps its search to the bundle.
const VARIABLE: &str = "VK_LOADER_SEARCH_ONLY_IN_BUNDLE";

/// Sets `variable`, if it's unset, on macOS alone.
fn set(variable: &str, value: &str) {
    if !cfg!(target_os = "macos") || std::env::var_os(variable).is_some() {
        return;
    }
    // SAFETY: setting a variable races only with another thread reading the environment.
    // `crate::run` and `crate::run_args` require the caller not to have spawned background threads
    // yet, and this runs before the engine starts any thread of its own. With gg-core's `tracy`,
    // Tracy's thread is there already, and reads its variables by `getenv`. macOS 26's `getenv` and
    // `setenv` take one lock, and what `getenv` gave stays, because nothing here replaces a value.
    unsafe { std::env::set_var(variable, value) };
}

/// Has the driver load from buffers quickly ([`gg_renderer::QUICK_LOADS`]), unless the environment
/// says which ways round Metal's faults to leave out.
///
/// Call it first thing in [`crate::run`] and [`crate::run_args`], before any background thread has
/// started.
pub(crate) fn quicken_loads() {
    if let Some((variable, value)) = gg_renderer::QUICK_LOADS {
        set(variable, value);
    }
}

/// Sets [`VARIABLE`] to 1 if the executable is in an app bundle and the variable is unset.
///
/// Call it first thing in [`crate::run`] and [`crate::run_args`], before any background thread has
/// started.
pub(crate) fn search_only_in_bundle() {
    if std::env::current_exe().is_ok_and(|exe| in_bundle(&exe)) {
        set(VARIABLE, "1");
    }
}

/// Whether `exe` is an app bundle's executable: `<NAME>.app/Contents/MacOS/<exe>`.
fn in_bundle(exe: &Path) -> bool {
    let mut up = exe.ancestors().skip(1).map(Path::file_name);
    let named = |name: Option<&std::ffi::OsStr>, wanted: &str| name.is_some_and(|n| n == wanted);
    let (macos, contents, app) = (
        up.next().flatten(),
        up.next().flatten(),
        up.next().flatten(),
    );
    named(macos, "MacOS")
        && named(contents, "Contents")
        && app.is_some_and(|app| Path::new(app).extension().is_some_and(|ext| ext == "app"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_app_bundle_s_executable_is_in_a_bundle() {
        assert!(in_bundle(Path::new(
            "/Applications/Shards.app/Contents/MacOS/Shards"
        )));
        for outside in [
            "/Users/ada/dev/target/release/shards",
            "/Applications/Shards.app/Contents/Resources/Shards",
            "/Applications/Shards/Contents/MacOS/Shards",
            "Contents/MacOS/Shards",
            "Shards",
        ] {
            assert!(!in_bundle(Path::new(outside)), "{outside}");
        }
    }
}
