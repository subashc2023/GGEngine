//! Keeps the asset database current as the asset root changes.
//!
//! It runs in development runs that serve the tool API. The `gg-assets` thread scans the root every
//! [`LOOK`], or at once when the API's `assets` asks. It takes findings that hold across two scans
//! into the database, like a run's start does ([`assets::scanned`]). A run that writes ID files
//! also writes missing ones. It moves a rename's orphaned ID file beside its asset, matching by the
//! assets' prints. The thread caches the prints for the next run's start. The main thread takes the
//! database the thread sends as a frame starts.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gg_api::asset::{self as asset_files, Scan};
use gg_core::{Error, Result};

use crate::assets::{self, Catalog, Prints};
use crate::codes;

/// How long the thread waits between scans while nothing changes.
///
/// A rename is taken within about this plus [`SETTLE`]. A scan walks the whole root and reads every
/// ID file: about 70 ms for 1,000 assets on Windows. That sets a ceiling of tens of thousands of
/// files. OS change notifications would lift the ceiling.
const LOOK: Duration = Duration::from_secs(1);

/// The wait before the next scan, after a scan that found a change.
///
/// It lets a copy or a rename's two steps settle first.
const SETTLE: Duration = Duration::from_millis(100);

/// How many scans in a row a change waits to hold before it's taken anyway.
const MOST_SETTLING: u32 = 10;

/// How long the run's end waits for a scan under way.
///
/// The wait keeps the run from ending mid-write of an ID file. That would leave the first-written
/// file beside it.
const STOP: Duration = Duration::from_secs(1);

/// The thread, from the main thread's side. Dropping it ends the thread.
pub(crate) struct AssetWatch {
    /// How many looks the main thread has asked for. A scan reads it as the scan begins.
    asked: Arc<AtomicU64>,
    /// Wakes the thread for a look. `None` once dropping.
    wake: Option<Sender<()>>,
    looked: Receiver<Looked>,
    /// The thread has answered the looks up to this one.
    answered: u64,
    /// When the last scan that held began, in ms since the Unix epoch. The thread stores it once
    /// it has sent the scan's database.
    held: Arc<AtomicU64>,
    /// `held` as [`take`](Self::take) last found it. `None` once the thread has ended.
    scanned: Option<u64>,
}

/// What the thread sends: the looks answered so far, and the database if it changed.
struct Looked {
    asked: u64,
    catalog: Option<Catalog>,
}

impl AssetWatch {
    /// Starts the thread watching `root` from `catalog` (the database after the run's start) and
    /// `prints`. That database's scan began at `scanned`. If the run `writes`, the thread writes ID
    /// files and moves renames' orphaned ones. It caches the prints in the `cache` file, if any.
    ///
    /// Fails with `engine.asset_watch` if it can't start.
    pub(crate) fn start(
        root: PathBuf,
        (catalog, scanned): (Catalog, SystemTime),
        prints: Prints,
        writes: bool,
        cache: Option<PathBuf>,
    ) -> Result<Self> {
        let asked = Arc::new(AtomicU64::new(0));
        let scanned = ms(scanned);
        let held = Arc::new(AtomicU64::new(scanned));
        let (wake, woken) = mpsc::channel();
        let (back, looked) = mpsc::channel();
        let (asking, holds) = (Arc::clone(&asked), Arc::clone(&held));
        let mut watched = Watched {
            root,
            catalog,
            prints,
            writes,
            cache,
        };
        thread::Builder::new()
            // Within the 15 bytes Linux keeps of a thread's name.
            .name("gg-assets".to_owned())
            .spawn(move || watch(&mut watched, (&asking, &holds), &woken, &back))
            .map_err(|error| {
                let message = "can't start the thread that watches the asset root";
                Error::new(codes::ENGINE_ASSET_WATCH, message).with_source(error)
            })?;
        Ok(Self {
            asked,
            wake: Some(wake),
            looked,
            answered: 0,
            held,
            scanned: Some(scanned),
        })
    }

    /// Asks the thread to look now, and returns the look's number.
    ///
    /// [`answered`](Self::answered) reaches that number once a scan begun after the ask has held.
    pub(crate) fn ask(&self) -> u64 {
        let look = self.asked.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(wake) = &self.wake {
            // The thread runs until this side drops or the thread panics. The log records a panic.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the thread has ended only at shutdown or a panic the log records"
            )]
            let _ = wake.send(());
        }
        look
    }

    /// The looks answered, as [`take`](Self::take) last found. All count as answered once the
    /// thread has ended.
    pub(crate) fn answered(&self) -> u64 {
        self.answered
    }

    /// When the scan began whose database [`take`](Self::take) last took, or that left it as it
    /// was. `None` once the thread has ended.
    pub(crate) fn scanned(&self) -> Option<SystemTime> {
        let since = self.scanned.map(Duration::from_millis);
        since.map(|since| SystemTime::UNIX_EPOCH + since)
    }

    /// The database the thread sent since, if it changed.
    pub(crate) fn take(&mut self) -> Option<Catalog> {
        // Read before taking, so everything that scan sent is taken.
        self.scanned = Some(self.held.load(Ordering::Acquire));
        let mut latest = None;
        loop {
            match self.looked.try_recv() {
                Ok(looked) => {
                    self.answered = looked.asked;
                    latest = looked.catalog.or(latest);
                }
                Err(TryRecvError::Empty) => return latest,
                Err(TryRecvError::Disconnected) => {
                    self.answered = u64::MAX;
                    self.scanned = None;
                    return latest;
                }
            }
        }
    }
}

impl Drop for AssetWatch {
    /// Ends the thread, waiting up to [`STOP`] for a scan under way.
    fn drop(&mut self) {
        drop(self.wake.take());
        let until = Instant::now() + STOP;
        // Waits until the thread ends and lets go of its side.
        while (self.looked)
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .is_ok()
        {}
    }
}

/// `at` in ms since the Unix epoch.
fn ms(at: SystemTime) -> u64 {
    let since = at.duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// What the thread keeps; fields as in [`AssetWatch::start`].
struct Watched {
    root: PathBuf,
    catalog: Catalog,
    prints: Prints,
    writes: bool,
    cache: Option<PathBuf>,
}

/// The thread's body: scans `watched`'s root every [`LOOK`] or when woken.
///
/// It runs until the main thread's side drops. It takes findings once they hold ([`settled`]). It
/// sends `back` the database when the database changes, before reading prints ([`printed`]).
///
/// It answers the looks `asked` for only after reading prints. A rename pairs by the print read
/// before it, so an asset renamed once its look is answered keeps its ID. It stores in `held` when
/// each scan that held began, before reading prints.
fn watch(
    watched: &mut Watched,
    (asked, held): (&AtomicU64, &AtomicU64),
    woken: &Receiver<()>,
    back: &Sender<Looked>,
) {
    // The last scan, and how many in a row found a change.
    let mut last: Option<Scan> = None;
    let mut settling = 0;
    let mut answered = 0;
    loop {
        // A look wakes the thread, but not before a found change settles.
        let until = Instant::now() + if settling > 0 { SETTLE } else { LOOK };
        loop {
            match woken.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(()) if settling > 0 => {}
                Ok(()) | Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        // The scan answers every look asked before it begins, even those with wakes waiting.
        while woken.try_recv().is_ok() {}
        let asking = asked.load(Ordering::Acquire);
        let began = SystemTime::now();
        let found = {
            let _zone = gg_core::zone!("scan the asset root");
            asset_files::scan(&watched.root)
        };
        if last.as_ref() != Some(&found) && settling < MOST_SETTLING {
            settling += 1;
            last = Some(found);
            continue;
        }
        settling = 0;
        // The database goes first, so reading prints doesn't delay it. It answers no look.
        if let Some(catalog) = settled(watched, &found) {
            let looked = Looked {
                asked: answered,
                catalog: Some(catalog),
            };
            if back.send(looked).is_err() {
                return;
            }
        }
        held.store(ms(began), Ordering::Release);
        printed(watched, &found);
        if asking > answered {
            answered = asking;
            let looked = Looked {
                asked: asking,
                catalog: None,
            };
            if back.send(looked).is_err() {
                return;
            }
        }
        last = Some(found);
    }
}

/// Takes `found` into `watched`'s database ([`assets::scanned`]).
///
/// `found` has held since the scan before. Returns the database if it changed.
fn settled(watched: &mut Watched, found: &Scan) -> Option<Catalog> {
    let _zone = gg_core::zone!();
    let next = assets::scanned(&watched.catalog, found, &mut watched.prints, watched.writes);
    if let Some(next) = &next {
        watched.catalog.clone_from(next);
    }
    next
}

/// Updates `found`'s prints ([`Prints::update`]) and caches them if changed.
///
/// It does so only in a run that writes ID files, because only those runs pair renames. A clone's
/// first run reads all prints.
fn printed(watched: &mut Watched, found: &Scan) {
    let _zone = gg_core::zone!();
    let Watched {
        root,
        catalog,
        prints,
        writes,
        cache,
    } = watched;
    if *writes
        && prints.update(catalog, found)
        && let Some(cache) = cache
    {
        prints.save(cache, root);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gg_api::asset::Meta;

    use super::*;
    use crate::dirs::tests::Scratch;

    /// Takes `watch`'s databases into `catalog` until look `look` is answered.
    fn answered(watch: &mut AssetWatch, look: u64, catalog: &mut Catalog) {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(next) = watch.take() {
                *catalog = next;
            }
            if watch.answered() >= look {
                return;
            }
            assert!(Instant::now() < until, "look {look} answered in time");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The thread takes a new asset and a rename by the next look.
    ///
    /// It writes the new asset's ID file and moves the ID file a rename left behind. It caches the
    /// prints. It ends at once between scans when its side drops.
    #[test]
    fn the_watcher_takes_what_changed_by_the_look_asked_for_after_it() {
        let scratch = Scratch::new("asset-watch");
        let root = scratch.0.join("game");
        fs::create_dir_all(&root).expect("a directory");
        fs::write(root.join("a.png"), "alpha").expect("an asset");
        let cache = scratch.0.join("cache").join("prints.json");
        let mut catalog = Catalog::default();
        let started = AssetWatch::start(
            root.clone(),
            (catalog.clone(), SystemTime::now()),
            Prints::default(),
            true,
            Some(cache.clone()),
        );
        let mut watch = started.expect("started");
        let look = watch.ask();
        answered(&mut watch, look, &mut catalog);
        let a = catalog.id("a.png").expect("an ID written");
        let held = |name: &str| Meta::read(&root.join(name)).expect("an ID file").id;
        assert_eq!(held("a.png.meta"), a);

        fs::rename(root.join("a.png"), root.join("b.png")).expect("renamed");
        let look = watch.ask();
        answered(&mut watch, look, &mut catalog);
        assert_eq!(catalog.id("b.png"), Some(a));
        assert_eq!(
            (held("b.png.meta"), root.join("a.png.meta").exists()),
            (a, false)
        );
        let kept = fs::read_to_string(&cache).expect("the cache");
        assert!(kept.contains(&a.to_string()), "{kept}");

        let stopping = Instant::now();
        drop(watch);
        assert!(stopping.elapsed() < STOP, "{:?}", stopping.elapsed());
    }
}
