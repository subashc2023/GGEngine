//! The files an app keeps for its user, such as saves and settings, so that a bad read loses none.
//!
//! | File | What it holds |
//! |---|---|
//! | `<name>` | What the app last kept |
//! | `<name>.backup` | What it held as a run found it and could read it. The run's first write makes it |
//! | `<name>.unread` | One that couldn't be read. It's moved there as the app next writes the file, never over another: `<name>.unread-2` is the next |
//!
//! - A file that another program holds for a moment is tried again, and left as it is until the app
//!   writes it. So a run that keeps nothing costs nothing.
//! - A file that isn't there has no backup read in its place, because its user may have deleted it.
//! - A thread of its own writes them, because a flush to the disk can take longer than a frame. It
//!   lives while there's something to write. Reads, and the run's end, wait for it.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tracing::warn;

use crate::codes;
use crate::dirs;

/// How often a file that can't be read is tried, and how long after the last time. Virus scanners
/// and cloud folders hold a file for about as long.
const TRIES: u32 = 5;
const BETWEEN: Duration = Duration::from_millis(50);

/// An app's files in one folder, and what the run knows of them. Dropped, it waits until they're
/// written.
#[derive(Debug)]
pub(crate) struct Store {
    files: Arc<Files>,
    /// The thread last started to write them.
    thread: RefCell<Option<JoinHandle<()>>>,
}

/// What a [`Store`] and its thread share.
#[derive(Debug)]
struct Files {
    dir: PathBuf,
    work: Mutex<Work>,
}

#[derive(Debug, Default)]
struct Work {
    /// What to preserve on the next write, including whether the run already replaced a file.
    found: HashMap<String, Found>,
    /// Each file to write, the one asked for first in front, and the last bytes asked for.
    waiting: VecDeque<(String, Vec<u8>)>,
    /// Whether a thread takes what waits. It ends once nothing does.
    writes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    /// It was read, so the next write backs it up.
    Good,
    /// It couldn't be read, so the next write moves it aside.
    Bad,
    /// Later reads of our own writes must leave the start-of-run backup alone.
    Written,
}

/// What a [`Store`] gave of a file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Kept<T> {
    /// There's no such file.
    None,
    Read(T),
    /// The file couldn't be read, and why. What its backup held, if that could.
    Bad(String, Option<T>),
}

impl Store {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            files: Arc::new(Files {
                dir,
                work: Mutex::default(),
            }),
            thread: RefCell::default(),
        }
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.files.path(name)
    }

    /// The bytes of file `name`, as last written. `None` if there's no such file.
    pub(crate) fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        self.wait();
        let read = read(&self.path(name));
        match &read {
            Ok(Some(_)) => self.files.find(name, Found::Good),
            Ok(None) => {}
            Err(_) => self.files.find(name, Found::Bad),
        }
        read
    }

    /// File `name` as `take` reads its bytes, or its backup if it can't be read.
    pub(crate) fn load<T>(&self, name: &str, take: impl Fn(&[u8]) -> Result<T, String>) -> Kept<T> {
        let why = match self.read(name) {
            Ok(None) => return Kept::None,
            Ok(Some(bytes)) => match take(&bytes) {
                Ok(value) => return Kept::Read(value),
                Err(why) => why,
            },
            Err(error) => error.to_string(),
        };
        self.files.find(name, Found::Bad);
        let backup = read(&self.files.backup(name)).ok().flatten();
        Kept::Bad(why, backup.and_then(|bytes| take(&bytes).ok()))
    }

    /// Has the thread write `data` as file `name`, whole or not at all, in place of what still
    /// waits to be written there.
    ///
    /// It warns `engine.state` if the file can't be written. One that couldn't be read and can't be
    /// moved aside is such a file, and stays as it was.
    pub(crate) fn write(&self, name: &str, data: Vec<u8>) {
        let mut work = self.files.work();
        match work.waiting.iter_mut().find(|(waits, _)| waits == name) {
            Some((_, waits)) => *waits = data,
            None => work.waiting.push_back((name.to_owned(), data)),
        }
        if std::mem::replace(&mut work.writes, true) {
            return;
        }
        drop(work);
        let files = self.files.clone();
        let thread = thread::Builder::new().name("gg-state".to_owned());
        match thread.spawn(move || files.write_all()) {
            Ok(thread) => drop(self.thread.replace(Some(thread))),
            Err(_) => self.files.write_all(),
        }
    }

    /// Waits until every file is written.
    pub(crate) fn wait(&self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        if thread.join().is_err() {
            // It panicked, so what's left is written here.
            self.files.write_all();
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.wait();
    }
}

impl Files {
    fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn find(&self, name: &str, found: Found) {
        // Reading the bytes can't establish that the app understood them. A failed read of
        // even our own write still needs preserving.
        let mut work = self.work();
        if found == Found::Bad || !work.found.contains_key(name) {
            work.found.insert(name.to_owned(), found);
        }
    }

    /// Writes what waits, until nothing does.
    fn write_all(&self) {
        while let Some((name, data)) = self.next() {
            if let Err(error) = self.write(&name, &data) {
                warn!(
                    code = codes::ENGINE_STATE.as_str(),
                    file = name,
                    "can't keep what the app keeps in {}: {error}",
                    self.path(&name).display()
                );
            }
        }
    }

    /// What to write next. If nothing waits, a write asked for from then on starts a thread.
    fn next(&self) -> Option<(String, Vec<u8>)> {
        let mut work = self.work();
        let next = work.waiting.pop_front();
        work.writes = next.is_some();
        next
    }

    fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let _zone = gg_core::zone!("write state");
        let path = self.path(name);
        let found = self.work().found.get(name).copied();
        match found {
            Some(Found::Good) => self.back_up(name, &path),
            Some(Found::Bad) => self.set_aside(name, &path)?,
            Some(Found::Written) | None => {}
        }
        dirs::write(&path, data)?;
        self.work().found.insert(name.to_owned(), Found::Written);
        Ok(())
    }

    fn backup(&self, name: &str) -> PathBuf {
        self.path(&format!("{name}.backup"))
    }

    /// Copies the file at `path`. The app goes on without a new backup if it can't, because what
    /// it's about to write is worth more.
    fn back_up(&self, name: &str, path: &Path) {
        let copied = match read(path) {
            Ok(Some(bytes)) => dirs::write(&self.backup(name), &bytes),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = copied {
            warn!(
                code = codes::ENGINE_STATE.as_str(),
                "can't back up {}: {error}",
                path.display()
            );
        }
    }

    fn set_aside(&self, name: &str, path: &Path) -> io::Result<()> {
        let free = |at: &PathBuf| at.symlink_metadata().is_err();
        let asides = (1..).map(|n| match n {
            1 => self.path(&format!("{name}.unread")),
            _ => self.path(&format!("{name}.unread-{n}")),
        });
        let aside = asides.into_iter().find(free).expect("some name is free");
        match std::fs::rename(path, &aside) {
            Ok(()) => {
                warn!(
                    code = codes::ENGINE_STATE.as_str(),
                    "{} couldn't be read, so it's now {}",
                    path.display(),
                    aside.display()
                );
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                let message = format!(
                    "it couldn't be read, so it isn't written over, and it can't be moved: {error}"
                );
                Err(io::Error::new(error.kind(), message))
            }
        }
    }
}

/// The most bytes a state file may hold: 1 GiB, matching the world and pipeline-cache ceiling so
/// multi-save `scripts.saves` files with escaping load cleanly while runaway files are refused.
const MOST_BYTES: u64 = 1 << 30;

/// The bytes of the file at `path`, tried again while something else may hold it. `None` if there's
/// no such file.
fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_capped(path, MOST_BYTES)
}

/// Like [`read`], refusing a file longer than `most` bytes.
fn read_capped(path: &Path, most: u64) -> io::Result<Option<Vec<u8>>> {
    let mut tries = 1;
    loop {
        match dirs::read_file(path, most.saturating_add(1)) {
            Ok(bytes) if bytes.len() as u64 > most => {
                let message = format!("it's over {most} bytes");
                return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
            }
            Ok(bytes) => return Ok(Some(bytes)),
            Err(error) => match error.kind() {
                io::ErrorKind::NotFound => return Ok(None),
                // It isn't a file, or doesn't fit in memory.
                io::ErrorKind::InvalidInput | io::ErrorKind::OutOfMemory => return Err(error),
                _ if tries == TRIES => return Err(error),
                _ => {}
            },
        }
        tries += 1;
        thread::sleep(BETWEEN);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::dirs::tests::Scratch;

    const NAME: &str = "scores";

    /// Takes a number, as an app's reader takes its own format.
    fn number(bytes: &[u8]) -> Result<u32, String> {
        let text = str::from_utf8(bytes).map_err(|error| error.to_string())?;
        text.parse().map_err(|_| format!("{text:?} is no number"))
    }

    fn bad(text: &str, backup: Option<u32>) -> Kept<u32> {
        Kept::Bad(format!("{text:?} is no number"), backup)
    }

    /// Each file in `dir` and its text, in order.
    fn files(dir: &Path) -> Vec<(String, String)> {
        let mut files: Vec<_> = (fs::read_dir(dir).expect("listed"))
            .map(|file| {
                let file = file.expect("an entry");
                let text = fs::read_to_string(file.path()).expect("text");
                (file.file_name().into_string().expect("UTF-8"), text)
            })
            .collect();
        files.sort_unstable();
        files
    }

    fn held(files: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |&(name, text): &(&str, &str)| (name.to_owned(), text.to_owned());
        files.iter().map(owned).collect()
    }

    /// A run's first write keeps what the run found, and its later ones don't replace that.
    #[test]
    fn a_run_backs_up_what_it_found() {
        let dir = Scratch::new("state-backup");
        let first = Store::new(dir.0.clone());
        assert_eq!(first.load(NAME, number), Kept::None);
        first.write(NAME, b"1".to_vec());
        first.write(NAME, b"2".to_vec());
        first.wait();
        assert_eq!(files(&dir.0), held(&[("scores", "2")]));

        let next = Store::new(dir.0.clone());
        assert_eq!(next.load(NAME, number), Kept::Read(2));
        assert_eq!(files(&dir.0), held(&[("scores", "2")]), "nothing written");
        next.write(NAME, b"3".to_vec());
        assert_eq!(next.load(NAME, number), Kept::Read(3));
        next.write(NAME, b"4".to_vec());
        next.wait();
        let both = held(&[("scores", "4"), ("scores.backup", "2")]);
        assert_eq!(files(&dir.0), both);
    }

    /// A file that its reader refuses gives its backup. It stays until the next write, which moves
    /// it aside, over no other, and keeps the backup.
    #[test]
    fn a_file_that_doesnt_read_is_never_written_over() {
        let dir = Scratch::new("state-unread");
        fs::create_dir_all(&dir.0).expect("made");
        fs::write(dir.0.join(NAME), "torn").expect("written");
        let first = Store::new(dir.0.clone());
        assert_eq!(first.load(NAME, number), bad("torn", None));
        assert_eq!(files(&dir.0), held(&[("scores", "torn")]));
        first.write(NAME, b"1".to_vec());
        first.wait();
        first.write(NAME, b"2".to_vec());
        first.wait();
        let aside = held(&[("scores", "2"), ("scores.unread", "torn")]);
        assert_eq!(files(&dir.0), aside);

        let second = Store::new(dir.0.clone());
        assert_eq!(second.load(NAME, number), Kept::Read(2));
        second.write(NAME, b"3".to_vec());
        drop(second);
        fs::write(dir.0.join(NAME), "worn").expect("written");
        let third = Store::new(dir.0.clone());
        assert_eq!(third.load(NAME, number), bad("worn", Some(2)));
        assert_eq!(third.read(NAME).expect("raw bytes"), Some(b"worn".to_vec()));
        third.write(NAME, b"5".to_vec());
        third.wait();
        let all = held(&[
            ("scores", "5"),
            ("scores.backup", "2"),
            ("scores.unread", "torn"),
            ("scores.unread-2", "worn"),
        ]);
        assert_eq!(files(&dir.0), all);
    }

    /// Each file ends as it was last written, however the writes and the thread meet. A read has
    /// what was written before it.
    #[test]
    fn the_last_write_of_each_file_holds() {
        let dir = Scratch::new("state-last");
        let store = Store::new(dir.0.clone());
        for n in 0..200_u32 {
            store.write(NAME, n.to_string().into_bytes());
            store.write("other", (n * 2).to_string().into_bytes());
            if n % 9 == 0 {
                assert_eq!(store.load(NAME, number), Kept::Read(n));
            }
        }
        drop(store);
        let next = Store::new(dir.0.clone());
        assert_eq!(next.load(NAME, number), Kept::Read(199));
        assert_eq!(next.load("other", number), Kept::Read(398));
    }

    /// A file that can't be written keeps no other from being written.
    #[test]
    fn a_failed_write_stops_no_other() {
        let dir = Scratch::new("state-fails");
        fs::create_dir_all(dir.0.join(NAME)).expect("a folder in the file's place");
        let store = Store::new(dir.0.clone());
        store.files.write(NAME, b"1").expect_err("a folder");
        store.write(NAME, b"1".to_vec());
        store.write("other", b"2".to_vec());
        assert_eq!(store.load("other", number), Kept::Read(2));
        assert!(dir.0.join(NAME).is_dir());
    }

    /// A file that the user deleted starts over, whatever its backup holds.
    #[test]
    fn a_deleted_file_stays_deleted() {
        let dir = Scratch::new("state-deleted");
        fs::create_dir_all(&dir.0).expect("made");
        fs::write(dir.0.join("scores.backup"), "7").expect("written");
        let store = Store::new(dir.0.clone());
        assert_eq!(store.load(NAME, number), Kept::None);
    }

    /// A file that can't be opened is tried until it can, and isn't lost if it never can.
    #[cfg(unix)]
    #[test]
    fn a_file_held_for_a_moment_is_read() {
        use std::os::unix::fs::PermissionsExt;

        let dir = Scratch::new("state-held");
        fs::create_dir_all(&dir.0).expect("made");
        let file = dir.0.join(NAME);
        fs::write(&file, "9").expect("written");
        let allow = |mode: u32| {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).expect("set");
        };
        allow(0o000);
        // Root reads any file, as in CI's container.
        if fs::read(&file).is_ok() {
            return;
        }
        let store = Store::new(dir.0.clone());
        let held = store.load(NAME, number);
        assert!(matches!(held, Kept::Bad(_, None)), "{held:?}");
        store.write(NAME, b"1".to_vec());
        store.wait();
        assert_eq!(fs::read(&file).expect("read"), b"1");
        let aside = dir.0.join("scores.unread");
        fs::set_permissions(&aside, fs::Permissions::from_mode(0o600)).expect("set");
        assert_eq!(fs::read(aside).expect("kept"), b"9");

        allow(0o000);
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(BETWEEN);
                allow(0o600);
            });
            assert_eq!(store.load(NAME, number), Kept::Read(1));
        });
    }

    #[test]
    fn a_file_past_its_size_cap_is_refused() {
        let dir = Scratch::new("state-cap");
        fs::create_dir_all(&dir.0).expect("made");
        let file = dir.0.join(NAME);
        fs::write(&file, [b'a'; 64]).expect("written");
        assert_eq!(read_capped(&file, 64).expect("fits"), Some(vec![b'a'; 64]));
        fs::write(&file, [b'a'; 65]).expect("written");
        let error = read_capped(&file, 64).expect_err("past the cap");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("over 64 bytes"), "{error}");
    }
}
