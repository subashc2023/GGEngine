//! One process at a time on the GPU, on machines whose GPU goes down under several.
//!
//! On a Mac, under KosmicKrisp, games and GPU tests that drew at once have hung the GPU and lost the
//! display. So what may draw for minutes takes a turn first: the GPU tests' harness, `gg`'s render
//! lab and its gates. Elsewhere every turn comes at once, because CI's shards share a CPU's cores.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// Whether this machine's GPU takes one process at a time.
pub const ONE_AT_A_TIME: bool = cfg!(target_os = "macos");

/// The lock's file. It isn't in the user's own temporary directory, which a sandbox may move.
const LOCK: &str = "/tmp/gg-gpu.lock";

/// The GPU's turn. The next process's comes as this drops, or as this one ends, however it ends.
#[derive(Debug)]
#[must_use = "the turn ends as this drops"]
pub struct GpuTurn(#[expect(dead_code, reason = "held for its lock")] Option<File>);

impl GpuTurn {
    /// Waits for the turn, after a call of `waits` if another holds it.
    ///
    /// Another may be of the same process, which then waits for itself: take one turn for all that
    /// a process draws at once.
    ///
    /// # Errors
    ///
    /// - The lock's file can't be opened or locked.
    pub fn take(waits: impl FnOnce()) -> io::Result<Self> {
        let lock = ONE_AT_A_TIME.then(|| locked(Path::new(LOCK), waits));
        lock.transpose().map(Self)
    }
}

/// The file at `path`, locked.
fn locked(path: &Path, waits: impl FnOnce()) -> io::Result<File> {
    // Another user's file opens only for reading, which is enough to lock it. Windows locks no file
    // opened only to append.
    let mut options = OpenOptions::new();
    let made = options.read(true).append(true).create(true).open(path);
    let file = made.or_else(|_| File::open(path))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            waits();
            file.lock()?;
        }
        Err(TryLockError::Error(error)) => return Err(error),
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    /// A second taker waits, says so once, and goes on as the first ends.
    #[test]
    fn a_turn_comes_as_the_one_before_ends() {
        let path = std::env::temp_dir().join(format!("gg-turn-{}", std::process::id()));
        let first = locked(&path, || panic!("no one else has it")).expect("locked");
        let (said, says) = mpsc::channel();
        thread::scope(|scope| {
            let second = scope.spawn(|| locked(&path, || said.send(()).expect("heard")));
            says.recv().expect("it waits");
            assert!(!second.is_finished());
            drop(first);
            drop(second.join().expect("no panic").expect("locked"));
        });
        assert!(says.try_recv().is_err(), "it says so once");
        std::fs::remove_file(&path).expect("removed");
    }
}
