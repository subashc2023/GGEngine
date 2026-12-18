//! Best-effort cleanup helpers for files and child processes.

use std::fs;
use std::path::Path;
use std::process::Child;

/// Removes `path` if it exists, ignoring any error.
pub(crate) fn remove_if_present(path: &Path) {
    #[expect(clippy::let_underscore_must_use, reason = "best-effort cleanup")]
    let _ = fs::remove_file(path);
}

/// Kills `child` if it is still running, ignoring any error.
pub(crate) fn kill_if_running(child: &mut Child) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the child is being stopped, and it may have ended already"
    )]
    let _ = child.kill();
}

/// Kills `child` and waits for it to exit, ignoring any errors.
pub(crate) fn kill_and_wait(child: &mut Child) {
    kill_if_running(child);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the child is being stopped, and it may have ended already"
    )]
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_if_present_deletes_existing_and_ignores_missing() {
        let path = std::env::temp_dir().join(format!("gg-ops-remove-{}.tmp", std::process::id()));
        fs::write(&path, b"temp").expect("written");
        assert!(path.exists());
        remove_if_present(&path);
        assert!(!path.exists());
        remove_if_present(&path);
    }
}
