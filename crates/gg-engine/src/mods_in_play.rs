//! The record of mods in play, which keeps mods that ended a player's game badly out of the next
//! start, until the player lets them run again.
//!
//! The record, [`FILE`] in the game's `Data` folder, names the installed mods a run played. A run
//! writes it before their code runs, and takes them out again as it ends without an error. So a
//! crash, a kill or a hang leaves them in it, and the next start [asks](ask) the player about them.
//! Mods the player starts without are held: the run refuses each with `mod.held`, and they stay in
//! the record. Where nobody answers, as where no box can show, they're held for that run only.
//!
//! - Only a run that shows errors in a box keeps one ([`fatal::shown`](crate::fatal::shown)), and
//!   only a game with a folder of installed mods. Other runs hold nothing.
//! - A run holds a lock, on [`LOCK`], as long as it has the record. A run beside it, which can't
//!   take the lock, plays without one.
//! - Nothing about the record keeps the game from starting: one that can't be read counts as empty.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::dirs;
use crate::reflect::shown;

/// The record's file: a RON list of mods' names.
const FILE: &str = "mods-in-play.ron";

/// The file whose lock a run holds while it has the record. It's apart from the record, which each
/// write replaces.
const LOCK: &str = "mods-in-play.lock";

/// How long a run started again after a hang waits for the lock: the process before it, which
/// started it, ends at once.
const WAIT: Duration = Duration::from_secs(5);

/// The most names the record keeps, 16 loads' worth. A run's own come before those held.
const MOST: usize = 1024;

/// The most bytes of the record a start reads. [`MOST`] names of the longest a mod may have, each
/// byte escaped, take less.
const MOST_BYTES: u64 = 1 << 20;

/// The most names the box shows.
const ASKED: usize = 8;

/// A run's record, while it holds the lock.
pub(crate) struct Record {
    path: PathBuf,
    /// The mods the run starts without.
    held: BTreeSet<String>,
    /// Whether those held stay in the record as the run ends without an error.
    kept: bool,
    /// The installed mods the run has loaded.
    played: RefCell<BTreeSet<String>>,
    /// Its lock goes as it closes, with the process at the latest.
    _lock: File,
}

impl Record {
    /// The record in the game's folder `dir`, for a run that `restarted` after a hang or not, and
    /// the names in it.
    ///
    /// `None` if another run has it, or the folder can't hold it (`engine.state`).
    pub(crate) fn open(dir: &Path, restarted: bool) -> Option<(Self, BTreeSet<String>)> {
        let lock = dir.join(LOCK);
        let wait = if restarted { WAIT } else { Duration::ZERO };
        let locked = match take_lock(&lock, wait) {
            Ok(Some(locked)) => locked,
            Ok(None) => {
                info!(
                    "Another run of the game keeps the record of mods in play, so this one won't"
                );
                return None;
            }
            Err(error) => {
                warn!(
                    code = "engine.state",
                    path = %lock.display(),
                    "Can't keep a record of the mods in play: {error}; after a crash, the next \
                     start won't ask about them"
                );
                return None;
            }
        };
        let path = dir.join(FILE);
        let names = read(&path).unwrap_or_else(|error| {
            warn!(
                code = "engine.state",
                path = %path.display(),
                "Can't read the record of the mods in play, which counts as empty: {error}"
            );
            BTreeSet::new()
        });
        let record = Self {
            path,
            held: BTreeSet::new(),
            kept: false,
            played: RefCell::default(),
            _lock: locked,
        };
        Some((record, names))
    }

    /// Holds the mods called `names` for this run. They stay in the record past it if `kept`, or if
    /// it ends badly.
    pub(crate) fn hold(&mut self, names: BTreeSet<String>, kept: bool) {
        (self.held, self.kept) = (names, kept);
    }

    /// Whether the run holds the mod called `name`.
    pub(crate) fn holds(&self, name: &str) -> bool {
        self.held.contains(name)
    }

    /// Notes that the run is about to run the code of the installed mods called `names`.
    ///
    /// The record is written whole before it returns: these, those played before and those held.
    /// Without names, it stays as it is.
    pub(crate) fn play(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let mut played = self.played.borrow_mut();
        played.extend(names.iter().cloned());
        let held = self.held.iter().filter(|held| !played.contains(*held));
        self.write(played.iter().chain(held).take(MOST).collect());
    }

    /// Takes the mods the run played out of the record, as it ends without an error. Those held
    /// stay if the player chose so.
    pub(crate) fn ended(&self) {
        self.write(self.held.iter().filter(|_| self.kept).collect());
    }

    /// Writes `names` as the record, or removes it if there are none. Warns `engine.state` if it
    /// can't.
    fn write(&self, names: Vec<&String>) {
        let written = match names.is_empty() {
            true => match fs::remove_file(&self.path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                removed => removed,
            },
            false => ron::to_string(&names)
                .map_err(io::Error::other)
                .and_then(|text| dirs::write(&self.path, text.as_bytes())),
        };
        if let Err(error) = written {
            warn!(
                code = "engine.state",
                path = %self.path.display(),
                "Can't write the record of the mods in play: {error}; the next start may ask about \
                 the wrong ones, or not at all"
            );
        }
    }
}

/// The file at `path`, locked by this process, or `None` if another holds its lock for `wait`.
///
/// Makes the file, and its folder.
fn take_lock(path: &Path, wait: Duration) -> io::Result<Option<File>> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let file = (File::options().read(true).write(true).create(true))
        .truncate(false)
        .open(path)?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if started.elapsed() < wait => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// The names in the record at `path`, none if there's no record.
///
/// Fails if it can't be read, isn't a regular file, is past [`MOST_BYTES`] or isn't a list of
/// names.
fn read(path: &Path) -> io::Result<BTreeSet<String>> {
    let bytes = match dirs::read_file(path, MOST_BYTES + 1) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    if bytes.len() as u64 > MOST_BYTES {
        let why = format!("it's past the most it may have, {MOST_BYTES} bytes");
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    // Where, not what: RON's error quotes the text.
    let names: Vec<String> = ron::de::from_bytes(&bytes).map_err(|error| {
        let why = format!("it isn't a list of names, at {}", error.span.start);
        io::Error::new(io::ErrorKind::InvalidData, why)
    })?;
    Ok(names.into_iter().take(MOST).collect())
}

/// What a player answers [`ask`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Start without the mods, and ask again at the next start.
    Without,
    /// Start with them.
    With,
    /// The box was closed, or can't show, as on Linux without `zenity`. The run starts without the
    /// mods, and the next one with them if this one ends well. Else a player who is never asked
    /// would lose their mods for good.
    None,
}

/// Asks the player whether `app` starts without the mods called `names`, which ran as it last ended
/// badly.
///
/// It blocks until the player answers. It runs on the main thread before the window's event loop is
/// made, as [`fatal`](crate::fatal)'s box does for a run that fails as early.
pub(crate) fn ask(app: &str, names: &BTreeSet<String>) -> Answer {
    // `zenity` gives a closed box as No where No is its last button, so there it has a Cancel.
    let buttons = match cfg!(any(target_os = "windows", target_os = "macos")) {
        true => rfd::MessageButtons::YesNo,
        false => rfd::MessageButtons::YesNoCancel,
    };
    let answer = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title(app)
        .set_description(question(app, names))
        .set_buttons(buttons)
        .show();
    match answer {
        rfd::MessageDialogResult::Yes => Answer::Without,
        rfd::MessageDialogResult::No => Answer::With,
        _ => {
            info!("Nobody said whether to start without the last run's mods, so this run does");
            Answer::None
        }
    }
}

/// The box's text: `app`, the first [`ASKED`] of `names`, how many more there are, and what each
/// button does.
///
/// Names are a stranger's text. So each shows by its first bytes ([`shown`]) and without the
/// characters that would break its line or turn the text around.
fn question(app: &str, names: &BTreeSet<String>) -> String {
    let mut text = format!("{app} ended badly last time, while these mods ran:\n");
    for name in names.iter().take(ASKED) {
        text.push_str("\n- ");
        text.extend(shown(name).chars().filter(|&c| !hidden(c)));
    }
    if names.len() > ASKED {
        text.push_str(&format!("\n- and {} more", names.len() - ASKED));
    }
    text.push_str(
        "\n\nStart without them?\n\nYes: start without them, and ask again next time.\nNo: start \
         with them.",
    );
    text
}

/// Whether `c` is a control character, or one that breaks a line or sets its text's direction.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
        )
        || matches!(c, '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dirs::tests::Scratch;

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    /// Opens the record in `dir`, which no other run has.
    ///
    /// It waits, because a process another test starts holds this one's open files, and so the lock
    /// of a record just dropped, until it runs its own program.
    fn open(dir: &Path) -> (Record, BTreeSet<String>) {
        Record::open(dir, true).expect("the record")
    }

    /// A run that ends badly leaves the mods it played in the record, and one that ends well takes
    /// them out. Mods held stay in it either way.
    #[test]
    fn a_run_that_ends_badly_leaves_its_mods_in_the_record() {
        let dir = Scratch::new("record-ends");
        let (record, found) = open(&dir.0);
        assert!(found.is_empty());
        record.play(&["b".to_owned(), "a".to_owned()]);
        // A second load, as of another layer's, adds its own.
        record.play(&["c".to_owned()]);
        record.play(&[]);
        // Badly: nothing more is written.
        drop(record);
        let (mut record, found) = open(&dir.0);
        assert_eq!(found, names(&["a", "b", "c"]));
        // The player starts without them, and the run ends well, then badly with another.
        record.hold(found.clone(), true);
        assert!(record.holds("b") && !record.holds("d"));
        record.ended();
        drop(record);
        let (mut record, found) = open(&dir.0);
        assert_eq!(found, names(&["a", "b", "c"]));
        record.hold(found, true);
        record.play(&["d".to_owned()]);
        drop(record);
        // The player starts with them, and the run ends well.
        let (record, found) = open(&dir.0);
        assert_eq!(found, names(&["a", "b", "c", "d"]));
        record.play(&["a".to_owned()]);
        record.ended();
        assert!(!dir.0.join(FILE).exists());
        // An end without a record is no failure.
        let logged = crate::testing::logged();
        record.ended();
        assert_eq!(logged.codes.try_iter().count(), 0);
    }

    /// Mods held where nobody answered stay in the record only if the run ends badly. So a player
    /// whose system shows no box gets them back.
    #[test]
    fn mods_held_unasked_come_back_after_a_run_that_ends_well() {
        let dir = Scratch::new("record-unasked");
        let (mut record, _) = open(&dir.0);
        record.hold(names(&["a"]), false);
        assert!(record.holds("a"));
        record.play(&["b".to_owned()]);
        // Badly.
        drop(record);
        let (mut record, found) = open(&dir.0);
        assert_eq!(found, names(&["a", "b"]));
        record.hold(found, false);
        record.ended();
        drop(record);
        assert_eq!(open(&dir.0).1, names(&[]));
    }

    /// Of two runs of a game, only the first has the record. A run started again after a hang waits
    /// for the run before it.
    #[test]
    fn one_run_at_a_time_has_the_record() {
        let dir = Scratch::new("record-lock");
        let (first, _) = open(&dir.0);
        first.play(&["a".to_owned()]);
        assert!(Record::open(&dir.0, false).is_none());
        thread::scope(|scope| {
            let restarted = scope.spawn(|| Record::open(&dir.0, true).map(|(_, found)| found));
            thread::sleep(Duration::from_millis(50));
            drop(first);
            let found = restarted.join().expect("joined");
            assert_eq!(found, Some(names(&["a"])));
        });
    }

    /// A record that can't be read counts as empty, and the next write replaces it. A folder that
    /// can't hold one leaves the run without.
    #[test]
    fn no_record_keeps_the_game_from_starting() {
        let dir = Scratch::new("record-broken");
        fs::create_dir_all(&dir.0).expect("a directory");
        let file = dir.0.join(FILE);
        let long = format!("[\"{}\"]", "x".repeat(2 << 20));
        let nested = "[".repeat(1 << 20);
        let broken: [&[u8]; 7] = [
            b"",
            b"[\"a\", \"b",
            b"(mods: [\"a\"])",
            b"[1, 2]",
            b"[\"\xff\xfe\"]",
            nested.as_bytes(),
            long.as_bytes(),
        ];
        for text in broken {
            fs::write(&file, text).expect("written");
            let logged = crate::testing::logged();
            let (record, found) = open(&dir.0);
            assert!(found.is_empty());
            let codes: Vec<String> = logged.codes.try_iter().collect();
            assert_eq!(codes, ["engine.state"]);
            record.play(&["a".to_owned()]);
            drop(record);
            assert_eq!(open(&dir.0).1, names(&["a"]));
        }
        // A folder in the record's place: neither read nor written, and the game goes on.
        fs::remove_file(&file).expect("removed");
        fs::create_dir_all(file.join("kept")).expect("a directory");
        let logged = crate::testing::logged();
        let (record, found) = open(&dir.0);
        assert!(found.is_empty());
        record.play(&["a".to_owned()]);
        record.ended();
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["engine.state"; 3]);
        assert!(file.join("kept").exists());
        // A file in the folder's place.
        let logged = crate::testing::logged();
        fs::write(dir.0.join("file"), []).expect("written");
        assert!(Record::open(&dir.0.join("file"), false).is_none());
        assert_eq!(
            logged.codes.try_iter().collect::<Vec<_>>(),
            ["engine.state"]
        );
    }

    /// As many names as the record keeps, each as long as a mod's may be and all escapes, read back.
    #[test]
    fn the_longest_record_reads() {
        let dir = Scratch::new("record-longest");
        let (mut record, _) = open(&dir.0);
        // Four digits, then control characters, to 128 bytes.
        let name = |at: usize| format!("{at:04}{}", "\u{1}".repeat(124));
        record.hold((0..2 * MOST).map(name).collect(), true);
        let own = ["zebra".to_owned()];
        record.play(&own);
        drop(record);
        let (_, found) = open(&dir.0);
        assert_eq!(found.len(), MOST);
        // The run's own come before those held.
        assert!(found.contains("zebra"));
    }

    /// The box shows a few names, each cut short and on one line, and counts the rest.
    #[test]
    fn the_box_asks_about_the_mods() {
        assert_eq!(
            question("Shards", &names(&["rainbow", "a\nb\u{202e}c\u{7}"])),
            "Shards ended badly last time, while these mods ran:\n\n- abc\n- rainbow\n\nStart \
             without them?\n\nYes: start without them, and ask again next time.\nNo: start with \
             them."
        );
        let many: BTreeSet<String> = (0..20).map(|at| format!("{at:02}{:0>200}", 0)).collect();
        let text = question("Shards", &many);
        assert_eq!(text.matches("\n- ").count(), ASKED + 1);
        assert!(text.contains("\n- and 12 more\n"), "{text}");
        assert!(text.len() < 1024, "{} bytes", text.len());
    }
}
