//! `gg run`'s patches: building the game with dx and watching its sources.
//!
//! ARCHITECTURE.md's Game code describes the design.
//!
//! - A change to function bodies, functions added, removed or re-signed, `use`s, or constants only
//!   bodies use is built into a patch. The game applies it through the tool API. [`classify`] tells
//!   these changes from others.
//! - Changes to startup code, saved callbacks and hidden types ([`reach`]) need a restart in place,
//!   as do other changes to the game's modules.
//! - The rest rebuilds, as do edits to code only `main` reaches and `gg rebuild`'s asks. The run
//!   then restarts the game from a snapshot.
//!
//! The API's `note` has the game log failed patches, restarts and rebuilds. It also logs edits to
//! code only `attach` reaches, because those edits won't show. Without dx, or where patches can't
//! reach the game's code, gg builds with cargo and each change rebuilds.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};
use std::{iter, mem};

use gg_api::{
    Client, Failure, LogEvents, Note, NoteLevel, Patch, Patched, Pulse, Session, Snapshotted,
    UNBUILT,
};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::build::{self, Package, fit};
use crate::classify::{self, Edit, Uses};
use crate::codes;
use crate::dx::{self, Dx, Fat};
use crate::hotpatch::Restart;
use crate::reach::{self, Code, Prints};
use crate::run::{self, Run, event, millis};
use crate::runs::{self, Asked, MOST_KEPT, State};
use crate::test_code::TestCode;

/// How long the sources must stay the same before a change is acted on.
///
/// An editor's save may write twice (a file, then its rename). A later save while the patch builds
/// supersedes that patch.
const QUIET: Duration = Duration::from_millis(50);

/// How often the files outside the game's modules are scanned.
///
/// They aren't scanned each turn of the run's loop, because an edit to one rebuilds, and a rebuild
/// takes seconds.
const REST: Duration = Duration::from_millis(100);

/// A patch keeps its library and the jump table it replaced until the process ends.
/// 256 libraries cost the sandbox about 38 MB in memory and 384 MB on disk.
/// Each peer builds its own, including for a restart in place.
const MAX_LIBS: usize = 256;

/// How long connecting to the game for a patch may take.
///
/// The game's answer is awaited as long as the process lives. The main thread applies the patch,
/// and a file dialog or the window menu may hold the main thread for minutes. A hung process is
/// ended, which closes the connection.
const CONNECT: Duration = Duration::from_secs(10);

const OUTSIDE: &str = "a change outside the game's modules";

/// Why a game that restarted in place is rebuilt before it restarts from its snapshot.
pub(crate) const OUTDATED: &str = "the game ended having restarted in place, which its build \
                                   predates: it lays out the game's types as they were";

const UNPATCHED: &str =
    "the run builds the game with cargo, without patches, as `patches_off` said";

/// Why a rebuild `gg rebuild` asked for runs.
const ASKED: &str = "`gg rebuild` asked";

/// Why a rebuild `gg rebuild --fresh` asked for runs.
const ASKED_FRESH: &str = "`gg rebuild --fresh` asked";

/// Keep a large `include_bytes!` from blocking the supervisor every 100 ms.
const POLL_BYTES: u64 = 1024 * 1024;

type Stamp = Option<(SystemTime, Check)>;

/// Full scans replace the length with a digest for the game's modules and embedded inputs.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Check {
    Length(u64),
    Content(u64),
    Large {
        len: u64,
        // Even a write that restores the old mtime usually changes ctime on Unix.
        #[cfg(unix)]
        change: (u64, i64, i64),
    },
}

fn stamped(metadata: fs::Metadata) -> Stamp {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt as _;
    let len = metadata.len();
    let check = if len <= POLL_BYTES {
        Check::Length(len)
    } else {
        Check::Large {
            len,
            #[cfg(unix)]
            change: (metadata.ino(), metadata.ctime(), metadata.ctime_nsec()),
        }
    };
    Some((metadata.modified().ok()?, check))
}

type Stamps = BTreeMap<PathBuf, Stamp>;

type Hashes = BTreeMap<PathBuf, u64>;

/// Modules' texts, by path.
type Texts = BTreeMap<PathBuf, String>;

/// The modules patches changed, each with its hash and text as the processes run them.
///
/// A later edit of only doc comments or tests changes nothing the processes run.
type Ran = BTreeMap<PathBuf, (u64, String)>;

/// A run's patches: its builds, the sources it watches, and what the game's processes run.
pub(crate) struct Patches {
    builder: Builder,
    sources: Sources,
    fat: Fat,
    baseline: Baseline,
    /// The sources as the last restart in place built them.
    ///
    /// The process runs these sources since that restart, and edits are compared with them. `None`
    /// while the processes run the build's layouts. Patches stay against the build, carrying every
    /// edit since.
    layout: Option<Baseline>,
    /// The last restart in place's patch in each process, by ID.
    ///
    /// gg's own patches map that patch's functions by name while the process runs the layers it
    /// built ([`Restart`]). Each process loaded its own patch, at its own address. Empty while
    /// `layout` is `None`, under dx, or from an engine that doesn't say where it loaded the patch.
    restarts: BTreeMap<u32, Restart>,
    /// Where a restart in place writes each peer's snapshot, in the peers' order.
    ///
    /// Each is the snapshot the run restarts that peer from, set by
    /// [`restart_into`](Self::restart_into). With none, the game doesn't restart in place.
    snapshots: Vec<PathBuf>,
    /// The snapshots a restart wrote, each with its peer's place, until the run takes them
    /// ([`taken`](Self::taken)).
    taken: Vec<(usize, Snapshotted)>,
    /// When the newest file that a rebuild under way or landed was for was saved.
    ///
    /// Kept until the game the rebuild started serves. The rebuild's outcome's `saved_ms` counts
    /// from this save to then.
    saved: Option<SystemTime>,
    /// The rebuild that succeeded, until the game starts on it.
    ///
    /// Holds its build, its sources, and whether `gg rebuild --fresh` asked for it. If it did, the
    /// game starts afresh.
    rebuilt: Option<(Fat, Baseline, bool)>,
    /// Whether a rebuild failed since the game's build.
    ///
    /// A failed rebuild may have left the packages' libraries unlike the build's, and patches build
    /// with those libraries. Until a rebuild succeeds, a change rebuilds.
    stale: bool,
    started: bool,
    /// The game's processes once all serve (each peer of a lockstep session).
    ///
    /// With them, the modules' hashes as of the code the processes run: the build's plus the
    /// patches they applied, alike in every process.
    processes: Vec<u32>,
    applied: Hashes,
    ran: Ran,
    /// Whether to look at the sources once quiet, changed or not.
    ///
    /// It is set when a process starts serving, or when the run starts waiting for a rebuild.
    fresh: bool,
    /// While idle, `seen` and `looked` share one map. Even comparing all of a game's
    /// dependencies every turn costs more than checking its own modules.
    seen: Arc<Stamps>,
    since: Instant,
    looked: Arc<Stamps>,
    /// First observation of saves that kept or backdated the file's modification time.
    observed: BTreeMap<PathBuf, SystemTime>,
    /// The same times frozen while a patch builds, even as the next save comes in.
    looked_times: BTreeMap<PathBuf, SystemTime>,
    /// The game's modules by time and length, as of the last turn.
    modules: Stamps,
    /// The stamps of the game's integration tests, as scanned at `rested`. Only [`TestCode`]
    /// checks these tests.
    tested: Stamps,
    test_hash: Option<u64>,
    /// `None` in tests, which run no cargo.
    test_code: Option<TestCode>,
    rested: Option<Instant>,
    job: Option<Job>,
    libs: Vec<PathBuf>,
    /// The failure of the last rebuild or patch.
    ///
    /// Kept until a rebuild or patch succeeds, or a look at the sources finds the processes run
    /// what the sources hold.
    failed: Option<Failure>,
    /// The last patch or rebuild that succeeded, for [`State::reload`].
    reload: Option<Value>,
    /// The latest [`MOST_KEPT`] outcomes of patches and rebuilds, failed ones too, oldest first,
    /// for [`State::reloads`].
    reloads: Vec<Value>,
    /// The `gg rebuild`s not yet acted on, merged into one.
    ///
    /// [`Told::asked_to_rebuild`](runs::Told::asked_to_rebuild) gives them.
    asked: Option<Asked>,
    /// The asked rebuild that landed, not yet answered, and its failure.
    answered: Option<(Asked, Option<Failure>)>,
    /// The prints of the build that built the world.
    ///
    /// That is the build the game last started afresh on, when its layers' `attach` built the
    /// world. `None` if gg couldn't read that build's modules.
    world: Option<Prints>,
    /// The code only `attach` reaches whose edits the game was told of, with their prints.
    ///
    /// Each edit is told once.
    told: BTreeMap<Code, u64>,
    /// Whether a restart waits for the game to resume ([`HELD`]).
    ///
    /// The sources are looked at again once no process waits for the user.
    held: bool,
    /// Whether `gg hold` holds the edits ([`runs::hold`]). The sources are looked at again once
    /// it lets go.
    holding: bool,
}

/// What builds the game: dx, which patches build against, or cargo, for a game patches can't
/// reach.
#[derive(Clone)]
enum Builder {
    Dx(Dx),
    Cargo {
        package: String,
        release: bool,
        dir: Option<PathBuf>,
    },
}

impl Builder {
    fn build(&self) -> Result<Fat, Failure> {
        match self {
            Builder::Dx(dx) => dx.build(),
            Builder::Cargo {
                package,
                release,
                dir,
            } => {
                let args: &[&str] = if *release { &["--release"] } else { &[] };
                build::build(package, args, dir.as_deref()).map(|built| Fat::unpatchable(built.exe))
            }
        }
    }
}

/// Makes cargo rebuild the game's crate even if a save preserved the file's timestamp.
///
/// The native builder already removes the binary crate's output, and dx clears its package's
/// fingerprints. For plain cargo remove only this package's generated binary and library markers.
fn invalidate_game(exe: &Path, package: &str) -> Result<(), Failure> {
    let Some(profile) = exe.parent() else {
        return Ok(());
    };
    let fingerprints = profile.join(".fingerprint");
    let entries = fs::read_dir(fingerprints).into_iter().flatten().flatten();
    for entry in entries {
        let name = entry.file_name();
        let Some((name, hash)) = name.to_str().and_then(|name| name.rsplit_once('-')) else {
            continue;
        };
        if name != package
            || hash.len() != 16
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        for file in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if (name.starts_with("bin-") || name.starts_with("lib-")) && !name.contains('.') {
                run::remove(&file.path()).map_err(|error| {
                    let message = format!("can't refresh {}: {error}", file.path().display());
                    Failure::new(codes::GG_BUILD, message)
                })?;
            }
        }
    }
    Ok(())
}

/// A game process: its ID and, once it serves the API, its session.
#[derive(Clone, Copy)]
pub(crate) struct Process<'a> {
    pub(crate) pid: u32,
    pub(crate) session: Option<&'a Session>,
    /// What its frames had paused for at the last ping it answered, such as [`MINIMIZED`].
    pub(crate) waiting: Option<&'a str>,
}

impl Process<'_> {
    fn minimized(&self) -> bool {
        self.waiting == Some(MINIMIZED)
    }

    fn waits_for_user(&self) -> bool {
        self.minimized() || self.waiting.is_some_and(run::blocks_snapshot)
    }
}

/// What `ping` answers while frames pause for a minimized window. A game restarts in place only
/// between frames, so it refuses a restart meanwhile with `api.restart`.
const MINIMIZED: &str = "minimized";

/// Why the edits wait while `gg hold` holds them.
const HOLDING: &str = "`gg hold` holds the edits until `gg release`";

const HELD: &str = "the game is minimized or waiting for the user, so the restart waits for \
                    frames to resume";

impl Patches {
    /// Builds `run`'s game with dx and watches its sources, if patches are on.
    ///
    /// Patches are on when all of these hold:
    ///
    /// - dx is the game's subsecond release.
    /// - The package has no library beside its binary, because subsecond patches only the
    ///   binary's crate.
    /// - [`Run::unpatched`] finds nothing against.
    ///
    /// Otherwise prints `patches_off` with why. Then it builds with cargo and watches, each change
    /// rebuilding. It returns `None` instead if restarts are off or `--no-patch` asks to build the
    /// game itself.
    ///
    /// Fails with `gg.cargo` if cargo can't say what the package is, and `gg.build` if the
    /// workspace has no such package, or it doesn't build.
    pub(crate) fn new(run: &Run) -> Result<Option<Self>, Failure> {
        let off = |code: &str, why: &str| {
            event(&json!({"event": "patches_off", "code": code, "why": why}));
        };
        let watches = run.patches && run.restarts();
        if let Some(why) = run.unpatched()
            && !(watches && run.release)
        {
            off(codes::GG_NO_PATCH.as_str(), why);
            return Ok(None);
        }
        let package = build::package(&run.package, run.dir())?;
        let unpatchable = if run.release {
            run.unpatched()
                .map(|why| (codes::GG_NO_PATCH.as_str().to_owned(), why.to_owned()))
        } else if package.library {
            let why = format!(
                "package `{}` has a library beside its binary, and subsecond patches the binary's \
                 crate alone",
                run.package
            );
            Some((codes::GG_LIBRARY.as_str().to_owned(), why))
        } else {
            match &package.subsecond {
                None => {
                    let why = format!(
                        "package `{}` doesn't build with subsecond, which applies patches",
                        run.package
                    );
                    Some((codes::GG_NO_SUBSECOND.as_str().to_owned(), why))
                }
                Some(subsecond) if dx::own_patches() => {
                    let _ = subsecond;
                    None
                }
                Some(subsecond) => dx::check(subsecond)
                    .err()
                    .map(|failure| (failure.code, failure.message)),
            }
        };
        let builder = match unpatchable {
            None => Builder::Dx(Dx::new(&run.package, &package)),
            Some((code, why)) => {
                off(&code, &why);
                Builder::Cargo {
                    package: run.package.clone(),
                    release: run.release,
                    dir: run.dir().map(Path::to_owned),
                }
            }
        };
        let sources = Sources::new(&package);
        let patches = matches!(builder, Builder::Dx(_));
        let paths = sources.paths(None);
        event(&json!({"event": "watching", "paths": paths, "patches": patches}));
        let previous = Inputs::previous(&sources, &package.bin, run.release);
        let mut baseline = Baseline::new(&sources, previous.as_ref());
        let fat = builder.build().map_err(|failure| {
            let message = match &builder {
                // The hint goes first, because dx's own failures follow pages of the linker's
                // warnings.
                Builder::Dx(_) if !dx::own_patches() => format!(
                    "`--no-patch` builds with cargo, if dx fails where cargo doesn't; {}",
                    failure.message
                ),
                Builder::Dx(_) => format!(
                    "`--no-patch` builds without patch linking, if the patchable build fails \
                     where cargo doesn't; {}",
                    failure.message
                ),
                Builder::Cargo { .. } => failure.message,
            };
            Failure::new(failure.code, message)
        })?;
        baseline.built(&sources, &fat);
        if let Some(inputs) = &baseline.inputs {
            event(&json!({
                "event": "watching",
                "paths": sources.paths(Some(inputs)),
                "read": inputs.files.len(),
                "dep_info": inputs.from,
                "patches": patches,
            }));
        }
        let seen = Arc::new(baseline.stamps());
        Ok(Some(Self {
            builder,
            sources,
            fat,
            rebuilt: None,
            stale: false,
            started: false,
            processes: Vec::new(),
            applied: baseline.modules.clone(),
            ran: Ran::new(),
            fresh: false,
            looked: seen.clone(),
            seen,
            since: Instant::now(),
            observed: BTreeMap::new(),
            looked_times: BTreeMap::new(),
            modules: Stamps::new(),
            tested: Stamps::new(),
            test_hash: None,
            test_code: Some(TestCode::new(&run.package, run.release, run.dir())),
            rested: None,
            job: None,
            libs: Vec::new(),
            failed: None,
            reload: None,
            reloads: Vec::new(),
            asked: None,
            answered: None,
            world: None,
            told: BTreeMap::new(),
            baseline,
            layout: None,
            restarts: BTreeMap::new(),
            snapshots: Vec::new(),
            taken: Vec::new(),
            saved: None,
            held: false,
            holding: false,
        }))
    }

    /// What the run is doing as far as patches tell, as a [`State`].
    ///
    /// The phase is `changed` once the sources changed and the run hasn't acted. Running is
    /// current unless a rebuild or patch failed.
    pub(crate) fn state(&self, games: &[Process]) -> State {
        let mut state = State::new("running");
        state.pids = games.iter().map(|game| game.pid).collect();
        state.error.clone_from(&self.failed);
        state.reload.clone_from(&self.reload);
        state.reloads.clone_from(&self.reloads);
        state.phase = match &self.job {
            Some(Job::Rebuild { why, .. }) => {
                state.why = Some(why.clone());
                "rebuilding"
            }
            Some(Job::Patch { .. }) => "patching",
            None if self.rebuilt.is_some() => "restarting",
            None if games.iter().any(|game| game.session.is_none()) => "starting",
            None if self.holding
                && (!games.is_empty() || self.fresh || self.seen != self.looked) =>
            {
                state.why = Some(HOLDING.to_owned());
                "held"
            }
            None if !self.holding && (self.fresh || self.seen != self.looked) => "changed",
            None if games.is_empty() => "waiting",
            None if self.held => {
                state.why = Some(HELD.to_owned());
                "changed"
            }
            None => "running",
        };
        if state.phase == "changed" {
            state.error = None;
        }
        state.current = Some(state.phase == "running" && self.failed.is_none());
        state.held = self.holding;
        state
    }

    pub(crate) fn exe(&self) -> &Path {
        &self.fat.exe
    }

    /// How long the build of [`exe`](Self::exe) waited for dx's lock.
    pub(crate) fn queued(&self) -> Duration {
        self.fat.queued
    }

    /// How long ago the newest of `files` was saved, by the stamp of the look that patched them.
    ///
    /// This is the wait from a save to the game running it. `None` if none of `files` is left.
    fn saved_ms(&self, files: &[PathBuf]) -> Option<u64> {
        let newest = files.iter().filter_map(|file| self.saved_at(file)).max()?;
        Some(since_ms(newest))
    }

    fn saved_at(&self, path: &Path) -> Option<SystemTime> {
        let (at, _) = self.looked.get(path)?.as_ref()?;
        Some(*self.looked_times.get(path).unwrap_or(at))
    }

    /// When the newest of the files the last look stamped was saved.
    ///
    /// A rebuild that look starts is for this save.
    fn newest_save(&self) -> Option<SystemTime> {
        self.looked
            .keys()
            .filter_map(|file| self.saved_at(file))
            .max()
    }

    /// Notes that the game's processes all serve again after a rebuild.
    ///
    /// The rebuild's outcome gets `saved_ms`: the wait from the save it was for to now. `patched`
    /// and `restarted` have the same field.
    fn served(&mut self) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        let rebuilt = self.reloads.iter_mut().rev();
        let mut rebuilt = rebuilt.filter(|outcome| outcome["event"] == "rebuilt");
        if let Some(outcome) = rebuilt.next() {
            outcome["saved_ms"] = json!(since_ms(saved));
            if self
                .reload
                .as_ref()
                .is_some_and(|reload| reload["at"] == outcome["at"])
            {
                self.reload = Some(outcome.clone());
            }
        }
    }

    /// Notes an outcome, `at` now, for `wait` to list.
    fn outcome(&mut self, mut outcome: Value) {
        outcome["at"] = json!(runs::now_ms());
        if self.reloads.len() == MOST_KEPT {
            self.reloads.remove(0);
        }
        self.reloads.push(outcome);
    }

    /// Notes that a process of the game crashed or hung, for `wait` to list and fail with once.
    ///
    /// `ended` is the outcome, `crashed` or `hung`, without its `at`.
    pub(crate) fn ended(&mut self, ended: Value) {
        self.outcome(ended);
    }

    /// Holds a restart until no process waits for the user. Prints `restart_held` once.
    fn hold(&mut self, pid: Option<u32>, files: &[PathBuf]) {
        if !mem::replace(&mut self.held, true) {
            event(&json!({"event": "restart_held", "pid": pid, "files": files, "why": HELD}));
        }
    }

    /// Notes the warnings of the game's processes that ended to restart from the newest rebuild.
    ///
    /// Those processes started from the rebuild before the newest. `games` holds each process's
    /// events, by its pid. `wait` lists the warnings with the rebuild that started the processes,
    /// because the restart that follows hides them.
    pub(crate) fn warned(&mut self, games: &[(u32, Vec<Box<serde_json::value::RawValue>>)]) {
        let (warnings, _) = runs::about_games_warnings(games, runs::MOST_WARNINGS);
        let rebuilds = self.reloads.iter_mut().rev();
        let mut rebuilds = rebuilds.filter(|outcome| outcome["event"] == "rebuilt");
        if let Some(older) = rebuilds.nth(1)
            && !warnings.is_empty()
        {
            older["warnings"] = Value::Array(warnings);
        }
    }

    /// Holds the edits while `holding`, as `gg hold` asks, or lets go of them ([`runs::hold`]).
    ///
    /// While held, [`tend`](Self::tend) doesn't look at the sources, so it neither patches,
    /// restarts nor rebuilds for them. A `gg rebuild` still rebuilds. Prints `held` or `released`
    /// as the hold changes.
    pub(crate) fn hold_edits(&mut self, holding: bool) {
        if mem::replace(&mut self.holding, holding) != holding {
            let name = if holding { "held" } else { "released" };
            event(&json!({"event": name}));
        }
    }

    /// Notes that `gg rebuild` asked for a rebuild.
    ///
    /// [`tend`](Self::tend) starts the rebuild once no job is under way.
    pub(crate) fn ask(&mut self, asked: Asked) {
        self.asked = Some(self.asked.map_or(asked, |was| was.and(asked)));
    }

    /// The asked rebuild that landed since the last call, if one did, and its failure, if it
    /// failed.
    pub(crate) fn answered(&mut self) -> Option<(Asked, Option<Failure>)> {
        self.answered.take()
    }

    /// Whether the rebuild that succeeded was asked to start the game afresh.
    ///
    /// The game hasn't started on that rebuild yet.
    pub(crate) fn afresh(&self) -> bool {
        self.rebuilt.as_ref().is_some_and(|(_, _, fresh)| *fresh)
    }

    /// Runs one turn of the run's loop.
    ///
    /// - Notes a finished job.
    /// - Scans the sources.
    /// - Once the sources have been quiet for [`QUIET`]: starts a rebuild `gg rebuild` asked for,
    ///   or looks at the sources if they changed or the processes all serve, unless `gg hold`
    ///   holds them.
    ///
    /// `games` is empty while it waits for a rebuild. Returns whether a rebuild succeeded. The run
    /// restarts from a rebuild that succeeded.
    pub(crate) fn tend(&mut self, games: &[Process], now: Instant) -> bool {
        let rebuilt = self.job.as_ref().is_some_and(Job::done) && self.land(games);
        let modules = self.sources.scan_modules();
        let full = self.rested.is_none_or(|at| now.duration_since(at) >= REST);
        if full || modules != self.modules {
            let mut stamps = if full {
                self.rested = Some(now);
                let tests = self.sources.scan_tests();
                if tests != self.tested {
                    self.tested = tests;
                    self.test_hash = None;
                }
                self.sources.scan_rest(self.baseline.inputs.as_ref())
            } else {
                let mut stamps = (*self.seen).clone();
                for path in self.modules.keys() {
                    stamps.remove(path);
                }
                stamps
            };
            stamp_modules(&mut stamps, &modules);
            self.modules = modules;
            if stamps != *self.seen {
                self.observe(&stamps, SystemTime::now());
                (self.seen, self.since) = (Arc::new(stamps), now);
                self.test_hash = None;
            }
        }
        let serving = games.iter().all(|game| game.session.is_some());
        if !games.is_empty()
            && serving
            && !games
                .iter()
                .map(|game| game.pid)
                .eq(self.processes.iter().copied())
        {
            self.processes = games.iter().map(|game| game.pid).collect();
            self.fresh = true;
            // A rebuild's game serves once its processes all do, not before.
            if self.rebuilt.is_none() && !matches!(self.job, Some(Job::Rebuild { .. })) {
                self.served();
            }
        }
        // A held restart goes ahead once frames resume, through a fresh look.
        if self.held && !games.iter().any(Process::waits_for_user) {
            (self.held, self.fresh) = (false, true);
        }
        let due = self.fresh || self.seen != self.looked;
        let quiet = now.duration_since(self.since) >= QUIET;
        if quiet && self.job.is_none() && self.rebuilt.is_none() {
            if let Some(asked) = self.asked.take() {
                self.rebuild_asked(asked);
            } else if due && !self.holding {
                self.look(games);
            }
        }
        self.check_tests();
        rebuilt
    }

    /// When the sources were last all scanned, in ms since the epoch, for a turn that started at
    /// `now`, `turn` ms since the epoch.
    ///
    /// The run tells its state as of this look, and `gg wait` trusts it only for saves before it.
    /// A turn scans the game's modules, and the rest only every [`REST`]. So this is the start of
    /// the turn that last scanned the rest, rounded down to the ms; 0 before the first.
    pub(crate) fn scanned_ms(&self, now: Instant, turn: u64) -> u64 {
        let Some(rested) = self.rested else {
            return 0;
        };
        let ago = now.saturating_duration_since(rested).as_nanos();
        turn.saturating_sub(u64::try_from(ago.div_ceil(1_000_000)).unwrap_or(u64::MAX))
    }

    /// Tends [`TestCode`].
    ///
    /// The test code checks only while the game's code holds every edit, nothing builds, and the
    /// last build or patch didn't fail. After a failure, the test code would repeat its errors.
    fn check_tests(&mut self) {
        let idle = self.job.is_none()
            && self.rebuilt.is_none()
            && self.asked.is_none()
            && self.failed.is_none()
            && !self.fresh
            && !self.held
            && !self.holding
            && self.seen == self.looked;
        let sources = idle.then(|| {
            *self.test_hash.get_or_insert_with(|| {
                let mut hasher = DefaultHasher::new();
                (&self.seen, &self.tested).hash(&mut hasher);
                hasher.finish()
            })
        });
        let test_code = self.test_code.as_mut();
        if let Some(outcome) = test_code.and_then(|test_code| test_code.tend(sources)) {
            event(&outcome);
            self.outcome(outcome);
        }
    }

    /// Notes that the game starts as new processes on the build.
    ///
    /// The build is the succeeded rebuild's, if any, and edits are compared with it from then on.
    /// `afresh` if no process starts from a snapshot, so the build's `attach` builds the world.
    ///
    /// Returns whether the build is new, so the run copies its executable again. Restarts from the
    /// same build run the last copies, because a rebuild under way may be writing the executable.
    pub(crate) fn starting(&mut self, afresh: bool) -> bool {
        let mut built = !std::mem::replace(&mut self.started, true);
        if let Some((fat, baseline, _)) = self.rebuilt.take() {
            (self.fat, self.baseline) = (fat, baseline);
            self.stale = false;
            // The build may have read other files.
            self.rested = None;
            built = true;
        }
        self.processes.clear();
        // A new process looks again once it serves.
        self.held = false;
        // A new process runs the build's layouts.
        self.layout = None;
        self.restarts.clear();
        // A patch still building for an ended process can read its last restart's library.
        // Keep those files until the next process change or the end of the run.
        if !matches!(self.job, Some(Job::Patch { .. })) {
            self.remove_libs();
        }
        self.applied = self.baseline.modules.clone();
        self.ran.clear();
        if afresh {
            self.world = self.baseline.prints.clone();
            self.told.clear();
        }
        built
    }

    /// Notes that the processes ended.
    ///
    /// Once quiet, the sources are looked at, and the game is rebuilt if they differ from what ran.
    pub(crate) fn waiting(&mut self) {
        self.processes.clear();
        (self.fresh, self.held) = (true, false);
    }

    /// Waits for the job under way, so dx removes the environment it wrote and no build outlives
    /// the run's lock.
    pub(crate) fn finish(&mut self) {
        if let Some(test_code) = &mut self.test_code {
            test_code.stop();
        }
        match self.job.take() {
            Some(Job::Rebuild { thread, .. }) => drop(thread.join()),
            Some(Job::Patch { thread, .. }) => {
                if let Ok(patch) = thread.join() {
                    self.libs.extend(patch.libs.into_iter().map(|(_, lib)| lib));
                }
            }
            None => {}
        }
    }

    /// Removes the patch libraries, once the processes that loaded them ended, and what the Windows
    /// linker wrote beside each: import library, exports and PDB (the largest).
    pub(crate) fn remove_libs(&mut self) {
        let mut files = mem::take(&mut self.libs);
        for index in 0..files.len() {
            let lib = &files[index];
            if lib.extension().is_some_and(|ext| ext == "dll") {
                let beside = ["lib", "exp", "pdb"].map(|ext| lib.with_extension(ext));
                files.extend(beside);
            }
        }
        // One deadline for the batch. A locked folder mustn't cost five seconds per file.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a patch left on disk can't affect the next build"
        )]
        let _ = run::retrying(|| {
            let mut result = Ok(());
            files.retain(|path| match run::remove(path) {
                Ok(()) => false,
                Err(error) => {
                    result = Err(error);
                    true
                }
            });
            result
        });
    }

    fn observe(&mut self, stamps: &Stamps, now: SystemTime) {
        self.observed
            .retain(|path, _| stamps.get(path) == self.seen.get(path));
        for (path, stamp) in stamps {
            if let Some(current) = stamp
                && let Some(Some(old)) = self.seen.get(path)
                && current != old
                && current.0 <= old.0
            {
                self.observed.insert(path.clone(), now);
            }
        }
    }

    fn remember(&mut self) {
        self.looked = self.seen.clone();
        self.looked_times.clone_from(&self.observed);
        self.fresh = false;
    }

    fn look(&mut self, games: &[Process]) {
        self.remember();
        let running = self.layout.as_ref().unwrap_or(&self.baseline);
        let diff = diff(&self.sources, running, &self.seen, &self.ran);
        let new = (self.layout.as_ref()).and_then(|layout| {
            let built = self.baseline.prints.as_ref()?;
            Some(layout.prints.as_ref()?.new_layers(built))
        });
        let mapped = !self.processes.is_empty()
            && (self.processes.iter()).all(|pid| self.restarts.contains_key(pid));
        let diff = past_new_layers(diff, &new.unwrap_or_default(), &self.applied, mapped);
        let patches = matches!(self.builder, Builder::Dx(_));
        // The prints and edited modules' texts of the sources as they are.
        let (prints, texts) = match &diff {
            Diff::Bodies(_, _, prints, texts) | Diff::Restart(.., prints, texts) => {
                (prints.clone(), texts.clone())
            }
            Diff::Rebuild(..) => (None, Texts::new()),
        };
        match act(diff, games, &self.applied, self.stale, patches) {
            Act::Nothing => {
                // The processes run what the sources hold, once each serves. After a restart, a
                // rebuild's edits to `attach` are told of here.
                let sessions: Option<Vec<Session>> =
                    games.iter().map(|game| game.session.cloned()).collect();
                if let Some(sessions) = sessions.filter(|sessions| !sessions.is_empty()) {
                    if let Some(failure) = self.failed.take() {
                        event(&recovered(&failure));
                    }
                    let attach = self.attached(prints.as_ref());
                    tell_attach(sessions, &attach);
                }
            }
            Act::Rebuild(file, why) => self.rebuild(&file, &why),
            Act::Patch(files, ..) | Act::Restart(_, _, files, ..) if self.full(games) => {
                // Rebuilding while a dialog or breakpoint holds a peer would kill it without
                // a snapshot. A minimized window would reopen.
                if games.iter().any(Process::waits_for_user) {
                    self.hold(None, &files);
                } else {
                    let why = format!("a rebuild frees the {} patch libraries", self.libs.len());
                    self.rebuild(&files[0], &why);
                }
            }
            Act::Patch(files, hashes, unreadable) => {
                let processes = games
                    .iter()
                    .filter_map(|game| Some((game.pid, game.session?.clone())))
                    .collect();
                let ran = ran_after(&files, &hashes, &texts);
                self.patch(PatchRun {
                    processes,
                    files,
                    hashes,
                    unreadable,
                    prints,
                    ran,
                    restart: None,
                });
            }
            Act::Restart(file, _, _, _, _) if self.snapshots.len() != games.len() => {
                self.rebuild(&file, "restarts are off, which a restart in place needs");
            }
            // Asked now, the game would refuse it, and a rebuild would reopen its window.
            Act::Restart(_, _, files, ..) if games.iter().any(Process::minimized) => {
                self.hold(None, &files);
            }
            Act::Restart(file, why, files, hashes, unreadable) => {
                let processes = games
                    .iter()
                    .filter_map(|game| Some((game.pid, game.session?.clone())))
                    .collect();
                let running = self.layout.as_ref().unwrap_or(&self.baseline);
                let layout = running.restarted(&self.sources, &self.looked, &texts, prints.clone());
                let since = SystemTime::now();
                let restart = Restarting {
                    file,
                    why,
                    layout,
                    since,
                };
                self.patch(PatchRun {
                    processes,
                    files,
                    hashes,
                    unreadable,
                    prints,
                    ran: Ran::new(),
                    restart: Some(Box::new(restart)),
                });
            }
        }
    }

    /// Has restarts in place write each peer's snapshot at that peer's path in `paths`.
    ///
    /// `paths` is in the peers' order. Each is the snapshot the run restarts that peer from.
    pub(crate) fn restart_into(&mut self, paths: Vec<PathBuf>) {
        self.snapshots = paths;
    }

    /// The snapshots a restart wrote, if one did since the last call.
    ///
    /// Each comes with its peer's place. Each is the newest of that peer's world, and the run
    /// restarts the peer from it.
    pub(crate) fn taken(&mut self) -> Vec<(usize, Snapshotted)> {
        mem::take(&mut self.taken)
    }

    fn full(&self, games: &[Process]) -> bool {
        !games.is_empty() && self.libs.len() + games.len() > MAX_LIBS
    }

    /// Waits, as a game's process ends, for a restart in place under way, and notes how it went.
    ///
    /// The restart's failure may have ended the process. Noting how it went lets
    /// [`taken`](Self::taken) give its snapshot.
    pub(crate) fn settle(&mut self) {
        if matches!(
            &self.job,
            Some(Job::Patch {
                restart: Some(_),
                ..
            })
        ) {
            self.land(&[]);
        }
    }

    /// Whether a game's process, which ended to restart from its snapshot, had restarted in place.
    ///
    /// A process that restarted in place runs layouts its build lacks, and the snapshot may hold
    /// them (a new component type, a field's value). If it had, the build is rebuilt first. The
    /// rebuild starts now unless one is under way, and a patch under way lands first. A rebuild
    /// that succeeded since is current, and the restart takes it.
    pub(crate) fn outdated(&mut self) -> bool {
        if self.layout.is_none() || self.rebuilt.is_some() {
            return false;
        }
        if matches!(self.job, Some(Job::Patch { .. })) {
            self.land(&[]);
        }
        if self.job.is_none() {
            event(&json!({"event": "rebuilding", "file": null, "why": OUTDATED}));
            self.start_rebuild(OUTDATED.to_owned(), None);
        }
        true
    }

    /// The code only `attach` reaches that differs, as of `prints`, from what built the world, and
    /// that the game wasn't told of.
    ///
    /// The game counts as told of that code from then on.
    fn attached(&mut self, prints: Option<&Prints>) -> Vec<Code> {
        match (prints, &self.world) {
            (Some(now), Some(world)) => now.attached(world, &mut self.told),
            _ => Vec::new(),
        }
    }

    fn rebuild(&mut self, file: &Path, why: &str) {
        // Only once, even though each peer's failed restart asks.
        if matches!(self.job, Some(Job::Rebuild { .. })) {
            return;
        }
        event(&json!({"event": "rebuilding", "file": file, "why": why}));
        self.start_rebuild(format!("a change to {}: {why}", file.display()), None);
        self.saved = self.newest_save();
    }

    /// Rebuilds the game, as `gg rebuild` asked, with every edit since the last look.
    ///
    /// The build takes the sources as they are.
    fn rebuild_asked(&mut self, asked: Asked) {
        let why = if asked.fresh { ASKED_FRESH } else { ASKED };
        event(&json!({"event": "rebuilding", "file": null, "why": why}));
        self.remember();
        self.start_rebuild(why.to_owned(), Some(asked));
    }

    /// Starts a rebuild for `why`, as `gg rebuild` asked, if it did.
    fn start_rebuild(&mut self, why: String, asked: Option<Asked>) {
        // A save's rebuild sets it after this. An asked or outdated rebuild is for no save.
        self.saved = None;
        let (builder, sources) = (self.builder.clone(), self.sources.clone());
        let mut read = self.baseline.inputs.clone();
        let dep_info = self.fat.dep_info();
        let exe = self.fat.exe.clone();
        let thread = thread::spawn(move || {
            let started = Instant::now();
            // A patch can discover a new input before cargo has seen it.
            if let (Some(read), Some(path)) = (&mut read, dep_info)
                && let Some(embedded) = sources.embedded(&path)
            {
                read.files.extend(embedded);
            }
            // The sources as the build starts, except the lock file. The build itself writes the
            // lock file as a manifest's dependencies change.
            let mut baseline = Baseline::new(&sources, read.as_ref());
            if let Builder::Cargo { package, .. } = &builder {
                invalidate_game(&exe, package)?;
            }
            let fat = builder.build()?;
            baseline.built(&sources, &fat);
            Ok(Built {
                fat,
                baseline,
                elapsed: started.elapsed(),
                backups: Vec::new(),
            })
        });
        self.job = Some(Job::Rebuild { why, asked, thread });
    }

    /// Builds a patch for `run` on its own thread.
    ///
    /// - Each process (ID and session) gets a patch against its own `main`, and the processes apply
    ///   it at once. A lockstep joiner waits for its own at the tick its host's applies before.
    /// - Afterwards the modules' hashes are `run.hashes`, and their functions' prints are
    ///   `run.prints`. The modules the patch changed run as `run.ran` says.
    /// - A patch whose sources changed as it built is dropped. With `run.unreadable`, a patch that
    ///   builds isn't applied.
    /// - With `run.restart`, each process restarts in place with the patch, writing its own
    ///   snapshot first ([`Patch::restart`]). Peers restart before the same tick, and the game's
    ///   warnings since are kept.
    fn patch(&mut self, run: PatchRun) {
        let PatchRun {
            processes,
            files,
            hashes,
            unreadable,
            prints,
            ran,
            restart,
        } = run;
        let Builder::Dx(dx) = &self.builder else {
            let file = files.first().cloned().unwrap_or_default();
            return self.rebuild(&file, UNPATCHED);
        };
        let (dx, fat) = (dx.clone(), self.fat.clone());
        let (sources, inputs, looked, checked) = (
            self.sources.clone(),
            self.baseline.inputs.clone(),
            self.looked.clone(),
            unreadable.is_none(),
        );
        let pids = processes.iter().map(|(pid, _)| *pid).collect();
        // Each process's own snapshot, in the peers' order, the order `games` has.
        let snapshots = self.snapshots.clone();
        let restarting = restart.is_some();
        let snapshot = move |at: usize| snapshots.get(at).cloned().filter(|_| restarting);
        let restarts = self.restarts.clone();
        let thread = thread::spawn(move || {
            let start = Instant::now();
            let mut tables = Vec::new();
            let mut libs = Vec::new();
            let mut failed = None;
            for (at, (pid, session)) in processes.into_iter().enumerate() {
                let table = dx.hotpatch(&fat, session.aslr_reference, restarts.get(&pid));
                let lib = table.as_ref().ok().and_then(|table| table["lib"].as_str());
                libs.extend(lib.map(|lib| (pid, PathBuf::from(lib))));
                match table {
                    Ok(table) => tables.push((pid, session, table, snapshot(at))),
                    Err(error) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            let built = start.elapsed();
            let outcomes = match failed {
                Some(dx::PatchError::Compile(failure)) => vec![(None, Outcome::Failed(failure))],
                Some(dx::PatchError::Rebuild(why)) => vec![(None, Outcome::NeedsRebuild(why))],
                // dx built what the files held when it read them. A later save may differ.
                None if sources.scan(inputs.as_ref()) != *looked => {
                    vec![(None, Outcome::Superseded)]
                }
                None if !checked => vec![(None, Outcome::Unreadable)],
                None if let Some(why) = sources.changed_inputs(&fat, inputs.as_ref()) => {
                    vec![(None, Outcome::NeedsRebuild(why))]
                }
                None => {
                    let applying = tables.into_iter().map(|(pid, session, table, restart)| {
                        let thread = thread::spawn(move || {
                            let start = Instant::now();
                            let restarts = restart.is_some();
                            let applied =
                                Client::connect(&session, "gg", CONNECT).and_then(|mut client| {
                                    client.set_timeout(None)?;
                                    apply(&mut client, table, restart)
                                });
                            match applied {
                                Ok((patched, warned)) => {
                                    Outcome::Applied(patched, start.elapsed(), warned)
                                }
                                // Minimized since the look: it restarts once the window shows.
                                Err(failure)
                                    if restarts
                                        && failure.code == gg_api::codes::API_RESTART.as_str()
                                        && minimized(&session) =>
                                {
                                    Outcome::Held
                                }
                                Err(failure) => Outcome::Failed(failure),
                            }
                        });
                        (pid, thread)
                    });
                    let applying: Vec<_> = applying.collect();
                    let panicked =
                        || Failure::new(codes::GG_PATCH, "the thread sending it panicked");
                    let joined = applying.into_iter().map(|(pid, thread)| {
                        let outcome = thread
                            .join()
                            .unwrap_or_else(|_| Outcome::Failed(panicked()));
                        (Some(pid), outcome)
                    });
                    joined.collect()
                }
            };
            Patching {
                libs,
                built,
                outcomes,
            }
        });
        self.job = Some(Job::Patch {
            pids,
            files,
            hashes,
            unreadable,
            prints,
            ran,
            restart,
            thread,
        });
    }

    /// Notes what the finished job gave; returns whether it was a successful rebuild.
    ///
    /// Has `games` log failures, and edits to code only `attach` reaches that a patch brought in
    /// (see [`note`]).
    fn land(&mut self, games: &[Process]) -> bool {
        // A user may have opened a dialog or stopped at a breakpoint during the build.
        let protect =
            self.full(games) && matches!(self.job, Some(Job::Rebuild { asked: None, .. }));
        if protect
            && games
                .iter()
                .any(|game| game.session.is_none() || game.waits_for_user())
        {
            return false;
        }
        let panicked = || Failure::new(codes::GG_BUILD, "the thread making it panicked");
        // The serving sessions: `pid`'s, or all.
        let serving = |pid: Option<u32>| -> Vec<Session> {
            let games = games
                .iter()
                .filter(|game| pid.is_none_or(|pid| game.pid == pid));
            games.filter_map(|game| game.session.cloned()).collect()
        };
        match self.job.take() {
            Some(Job::Rebuild { thread, why, asked }) => {
                match thread.join().unwrap_or_else(|_| Err(panicked())) {
                    // Before switching to free patch libraries, require a fresh snapshot of every
                    // peer. A refusal keeps the old processes running. The final snapshot and quit
                    // still happen together so they include edits made during these writes.
                    Ok(mut built) if protect && built.backups.is_empty() => {
                        let sessions = serving(None);
                        let paths = self.snapshots.clone();
                        let thread = thread::spawn(move || {
                            if sessions.len() != paths.len() {
                                return Err(Failure::new(
                                    codes::GG_BUILD,
                                    "missing peer snapshot paths",
                                ));
                            }
                            for (session, path) in sessions.iter().zip(paths) {
                                built.backups.push(run::snapshot(session, &path, false)?);
                            }
                            Ok(built)
                        });
                        self.job = Some(Job::Rebuild { thread, why, asked });
                        false
                    }
                    Ok(Built {
                        fat,
                        baseline,
                        elapsed,
                        backups,
                    }) => {
                        if protect {
                            self.taken.extend(backups.into_iter().enumerate());
                        }
                        self.answered = asked.map(|asked| (asked, None));
                        // The wait for dx's lock isn't the build's time.
                        let queued = fat.queued;
                        let ms = millis(elapsed.saturating_sub(queued));
                        let rebuilt = json!({"event": "rebuilt", "exe": fat.exe, "build_ms": ms});
                        event(&run::with_queued(rebuilt, queued));
                        let rebuilt = json!({"event": "rebuilt", "why": why, "build_ms": ms});
                        self.outcome(run::with_queued(rebuilt, queued));
                        self.reload = self.reloads.last().cloned();
                        let fresh = asked.is_some_and(|asked| asked.fresh);
                        self.rebuilt = Some((fat, baseline, fresh));
                        self.failed = None;
                        true
                    }
                    Err(failure) => {
                        self.answered = asked.map(|asked| (asked, Some(failure.clone())));
                        self.saved = None;
                        event(&json!({"event": "rebuild_failed", "error": error(&failure)}));
                        self.outcome(json!({
                            "event": "rebuild_failed",
                            "why": why,
                            "error": error(&failure),
                        }));
                        let message = format!(
                            "A rebuild of the game failed, so it runs on as it was built, and each \
                             change rebuilds it until one succeeds: {}",
                            failure.message
                        );
                        let fields = json!({"error": failure.code});
                        note(
                            serving(None),
                            codes::GG_REBUILD_FAILED.as_str(),
                            &message,
                            &fields,
                        );
                        self.stale = true;
                        self.failed = Some(failure);
                        false
                    }
                }
            }
            Some(Job::Patch {
                pids,
                files,
                prints,
                restart: Some(restart),
                thread,
                ..
            }) => {
                let patching = thread.join().unwrap_or_else(|_| Patching {
                    libs: Vec::new(),
                    built: Duration::ZERO,
                    outcomes: vec![(None, Outcome::Failed(panicked()))],
                });
                let libs = patching.libs;
                let current = self.processes == pids;
                // One outcome per restart, however many processes restarted.
                let mut told = None;
                for (pid, outcome) in patching.outcomes {
                    let lib = (libs.iter()).find(|(of, _)| Some(*of) == pid);
                    let restarted = Restarted {
                        pid,
                        current,
                        prints: prints.as_ref(),
                        restart: &restart,
                        files: &files,
                        lib: lib.map(|(_, lib)| lib.clone()),
                        built: patching.built,
                        to: serving(pid),
                    };
                    self.restarted(outcome, restarted, &mut told);
                }
                self.libs.extend(libs.into_iter().map(|(_, lib)| lib));
                false
            }
            Some(Job::Patch {
                pids,
                files,
                hashes,
                unreadable,
                prints,
                ran,
                restart: None,
                thread,
            }) => {
                let patching = thread.join().unwrap_or_else(|_| Patching {
                    libs: Vec::new(),
                    built: Duration::ZERO,
                    outcomes: vec![(None, Outcome::Failed(panicked()))],
                });
                self.libs
                    .extend(patching.libs.into_iter().map(|(_, lib)| lib));
                let current = self.processes == pids;
                let all = patching.outcomes.len() == pids.len()
                    && (patching.outcomes.iter())
                        .all(|(_, outcome)| matches!(outcome, Outcome::Applied(..)));
                let attach = if all && current {
                    self.applied = hashes;
                    for file in &files {
                        self.ran.remove(file);
                    }
                    self.ran.extend(ran);
                    self.failed = None;
                    self.attached(prints.as_ref())
                } else {
                    Vec::new()
                };
                let attach_files = modules(&attach);
                // One outcome per patch, however many processes applied it.
                let mut told = false;
                for (pid, outcome) in patching.outcomes {
                    let to = serving(pid);
                    // A failure to build is every process's: a lone game's ID.
                    let pid = match (pid, &pids[..]) {
                        (Some(pid), _) => json!(pid),
                        (None, [pid]) => json!(pid),
                        (None, pids) => json!(pids),
                    };
                    match outcome {
                        Outcome::Applied(patched, applied, _) => {
                            let (build_ms, apply_ms) = (millis(patching.built), millis(applied));
                            let saved_ms = self.saved_ms(&files);
                            event(&json!({
                                "event": "patched",
                                "pid": pid,
                                "files": files,
                                "attach": attach_files,
                                "build_ms": build_ms,
                                "apply_ms": apply_ms,
                                "saved_ms": saved_ms,
                                "ticks": patched.ticks,
                            }));
                            if !mem::replace(&mut told, true) {
                                self.outcome(json!({
                                    "event": "patched",
                                    "files": files,
                                    "build_ms": build_ms,
                                    "apply_ms": apply_ms,
                                    "saved_ms": saved_ms,
                                }));
                                self.reload = self.reloads.last().cloned();
                            }
                            tell_attach(to, &attach);
                        }
                        Outcome::Failed(failure)
                            if [gg_api::codes::API_CLOSED, gg_api::codes::API_TIMEOUT]
                                .iter()
                                .any(|&code| code == *failure.code) =>
                        {
                            // The patch was sent, but no answer came. The process may yet apply
                            // it, or may have, so what it runs isn't known. Look again at once,
                            // and patch every edit since the build once each process serves. An
                            // ended process gets those edits as it restarts.
                            if current {
                                self.applied.clear();
                                self.ran.clear();
                                self.fresh = true;
                            }
                            let message = format!(
                                "The patch of {} built, but the game's answer to it never came, so \
                                 it may or may not run it; gg patches it again with every edit \
                                 since its build: {}",
                                listed(&files),
                                failure.message
                            );
                            let lost = Failure::new(codes::GG_PATCH_UNANSWERED, message);
                            event(&json!({
                                "event": "patch_unanswered",
                                "pid": pid,
                                "files": files,
                                "error": error(&lost),
                            }));
                            let fields = json!({"files": files, "error": failure.code});
                            note(to, &lost.code, &lost.message, &fields);
                        }
                        Outcome::Failed(failure) => {
                            event(&json!({
                                "event": "patch_failed",
                                "pid": pid,
                                "files": files,
                                "error": error(&failure),
                            }));
                            self.outcome(json!({
                                "event": "patch_failed",
                                "files": files,
                                "error": error(&failure),
                            }));
                            let message = format!(
                                "A patch of {} failed, so the game runs its code as it was: {}",
                                listed(&files),
                                failure.message
                            );
                            let fields = json!({"files": files, "error": failure.code});
                            note(to, codes::GG_PATCH_FAILED.as_str(), &message, &fields);
                            self.failed = Some(failure);
                        }
                        Outcome::Superseded => self.superseded(),
                        // Only a restart in place is held.
                        Outcome::Held => {}
                        Outcome::NeedsRebuild(why) => {
                            let file = files.first().cloned().unwrap_or_default();
                            self.rebuild(&file, &why);
                        }
                        Outcome::Unreadable => {
                            let file = unreadable.clone().unwrap_or_default();
                            self.rebuild(&file, "an edit gg can't read, which rustc builds");
                        }
                    }
                }
                false
            }
            None => false,
        }
    }
}

impl Patches {
    /// Notes how the restart in place `restarted` went, once its patch built.
    ///
    /// - `restarted.pid` is `None` for a failure to build the patch.
    /// - `restarted.prints` are the functions' prints after the patch.
    /// - `restarted.current` if the processes are still those the restart was for.
    /// - `restarted.to` holds the serving sessions the restart was for. They log what it told.
    ///
    /// Once restarted, the process runs the sources the patch built, and edits are compared with
    /// them from then on. Its snapshot is its peer's newest ([`taken`](Self::taken)). gg's own
    /// patches map the restart's patch's functions from then on, as that process loaded them, if it
    /// said where.
    ///
    /// A failure to build leaves the game as it was, like a patch's failure does. The game's
    /// refusal or failure rebuilds it instead, every peer, restoring the snapshots if the restart
    /// ended it. A refusal while the window is minimized holds the restart instead ([`HELD`]).
    ///
    /// The run's outcomes list a restart once. `told` is set once the outcome is listed. It holds
    /// the edits to code only `attach` reaches that the first answer found, and each process is
    /// told of them.
    fn restarted(
        &mut self,
        outcome: Outcome,
        restarted: Restarted<'_>,
        told: &mut Option<Vec<Code>>,
    ) {
        let Restarted {
            pid,
            current,
            prints,
            restart,
            files,
            lib,
            built,
            to,
        } = restarted;
        let shown = match (pid, &self.processes[..]) {
            (Some(pid), _) | (None, &[pid]) => json!(pid),
            (None, pids) => json!(pids),
        };
        match outcome {
            Outcome::Applied(patched, applied, warned) => {
                let attach = if current {
                    self.layout = Some(restart.layout.clone());
                    let loaded = patched.restarted.as_ref().and_then(|stages| stages.loaded);
                    let mapped = (lib.zip(loaded))
                        .filter(|_| dx::own_patches())
                        .map(|(lib, loaded)| Restart::new(lib, loaded));
                    match (pid, mapped) {
                        (Some(pid), Some(mapped)) => {
                            self.restarts.insert(pid, mapped);
                        }
                        (Some(pid), None) => {
                            self.restarts.remove(&pid);
                        }
                        (None, _) => {}
                    }
                    self.applied = restart.layout.modules.clone();
                    self.ran.clear();
                    self.failed = None;
                    // Found with the first process's answer, and told to each process.
                    match told {
                        Some(attach) => attach.clone(),
                        None => self.attached(prints),
                    }
                } else {
                    Vec::new()
                };
                let (build_ms, restart_ms) = (millis(built), millis(applied));
                let saved_ms = self.saved_ms(files);
                let stages = patched.restarted.as_ref().map(|stages| json!(stages));
                event(&json!({
                    "event": "restarted",
                    "pid": shown,
                    "files": files,
                    "why": restart.why,
                    "attach": modules(&attach),
                    "build_ms": build_ms,
                    "restart_ms": restart_ms,
                    "saved_ms": saved_ms,
                    "stages": stages,
                    "ticks": patched.ticks,
                }));
                let (warnings, more) = runs::about_warnings(&warned, runs::MOST_WARNINGS);
                let mut outcome = json!({
                    "event": "restarted",
                    "files": files,
                    "why": restart.why,
                    "build_ms": build_ms,
                    "restart_ms": restart_ms,
                    "saved_ms": saved_ms,
                });
                if !warnings.is_empty() {
                    outcome["warnings"] = Value::Array(warnings);
                }
                if more > 0 {
                    outcome["more_warnings"] = json!(more);
                }
                if told.is_some() {
                    // This is a later peer's answer. The restart took as long as this peer's own
                    // did, if longer, and this peer's warnings that the first's lacks join them.
                    if let Some(listed) = self.reloads.last_mut() {
                        listed["restart_ms"] = json!(
                            restart_ms.max(listed["restart_ms"].as_u64().unwrap_or_default())
                        );
                        listed["saved_ms"] = json!(saved_ms);
                        if let Some(Value::Array(more)) = outcome.get("warnings").cloned() {
                            let had = listed.get_mut("warnings").and_then(Value::as_array_mut);
                            match had {
                                Some(had) => {
                                    let same = |a: &Value, b: &Value| {
                                        a["code"] == b["code"] && a["message"] == b["message"]
                                    };
                                    for warning in more {
                                        if !had.iter().any(|had| same(had, &warning)) {
                                            had.push(warning);
                                        }
                                    }
                                }
                                None => listed["warnings"] = Value::Array(more),
                            }
                        }
                    }
                } else {
                    self.outcome(outcome);
                    *told = Some(attach.clone());
                }
                self.reload = self.reloads.last().cloned();
                self.take_snapshot(pid, restart.since);
                tell_attach(to, &attach);
            }
            Outcome::Failed(failure) => {
                event(&json!({
                    "event": "restart_failed",
                    "pid": shown,
                    "files": files,
                    "error": error(&failure),
                }));
                self.outcome(json!({
                    "event": "restart_failed",
                    "files": files,
                    "why": restart.why,
                    "error": error(&failure),
                }));
                let fields = json!({"files": files, "error": failure.code});
                // If the patch didn't build, the game runs its code as it was, like after a
                // failed patch.
                if pid.is_none() {
                    let message = format!(
                        "A patch of {} to restart the game in place failed to build, so it runs \
                         its code as it was: {}",
                        listed(files),
                        failure.message
                    );
                    note(to, codes::GG_RESTART_FAILED.as_str(), &message, &fields);
                    self.failed = Some(failure);
                    return;
                }
                let message = format!(
                    "A restart in place with a patch of {} failed, so gg rebuilds the game: {}",
                    listed(files),
                    failure.message
                );
                note(to, codes::GG_RESTART_FAILED.as_str(), &message, &fields);
                // The game ended with its world in the snapshot, written before its layers ended.
                if failure.code == gg_api::codes::API_RESTART_FAILED.as_str() {
                    self.take_snapshot(pid, restart.since);
                }
                let why = format!("{}, after the restart in place failed", restart.why);
                self.rebuild(&restart.file, &why);
            }
            Outcome::Superseded => self.superseded(),
            Outcome::Held => self.hold(pid, files),
            Outcome::NeedsRebuild(why) => self.rebuild(&restart.file, &why),
            Outcome::Unreadable => {
                self.rebuild(&restart.file, "an edit gg can't read, which rustc builds");
            }
        }
    }
}

impl Patches {
    /// The patch's worker saw a save. It may be undone before the next scan, leaving the
    /// sources as we last saw them even though the game never took the patch.
    fn superseded(&mut self) {
        self.rested = None;
        self.fresh = true;
    }

    /// Takes the snapshot process `pid` wrote since `since`, if it did, as its peer's newest
    /// ([`taken`](Self::taken)).
    ///
    /// The process's peer is its place among the processes.
    fn take_snapshot(&mut self, pid: Option<u32>, since: SystemTime) {
        let at = match (pid, &self.processes[..]) {
            (Some(pid), processes) => processes.iter().position(|&of| of == pid),
            (None, [_]) => Some(0),
            (None, _) => None,
        };
        let Some(at) = at else {
            return;
        };
        let written = (self.snapshots.get(at)).and_then(|path| run::written_since(path, since));
        if let Some(written) = written {
            self.taken.retain(|(peer, _)| *peer != at);
            self.taken.push((at, written));
        }
    }
}

/// Milliseconds from `then` to now; 0 if `then` is later.
fn since_ms(then: SystemTime) -> u64 {
    millis(SystemTime::now().duration_since(then).unwrap_or_default())
}

/// What a run watches while it has no build, because its first build failed.
pub(crate) struct Watcher {
    sources: Sources,
    previous: Option<Inputs>,
    seen: Stamps,
    since: Instant,
    changed: bool,
}

impl Watcher {
    /// Watches the sources of `run`'s game.
    ///
    /// Fails with `gg.cargo` if cargo can't say what the package is, and `gg.build` if the
    /// workspace has no such package.
    pub(crate) fn new(run: &Run) -> Result<Self, Failure> {
        let package = build::package(&run.package, run.dir())?;
        let mut sources = Sources::new(&package);
        let previous = Inputs::previous(&sources, &package.bin, run.release);
        // The failure may be a missing include. Creating that file should retry the build.
        for path in sources.scan_modules().keys() {
            if let Ok(text) = fs::read_to_string(path) {
                sources.files.extend(includes(path, &text));
            }
        }
        let seen = Self::scan(&sources, previous.as_ref());
        Ok(Self {
            sources,
            previous,
            seen,
            since: Instant::now(),
            changed: false,
        })
    }

    fn scan(sources: &Sources, previous: Option<&Inputs>) -> Stamps {
        let mut stamps = sources.initial(previous);
        // A failed first build has no dep-info yet. Its literal includes are in `files`.
        stamp_inputs(&mut stamps, &sources.files);
        stamps
    }

    /// Scans the sources at `now`; returns whether they changed since watching began and have
    /// since been quiet for [`QUIET`].
    pub(crate) fn changed(&mut self, now: Instant) -> bool {
        let stamps = Self::scan(&self.sources, self.previous.as_ref());
        if stamps != self.seen {
            (self.seen, self.since, self.changed) = (stamps, now, true);
        }
        self.changed && now.duration_since(self.since) >= QUIET
    }

    /// Whether the sources changed since watching began, including while the change settles.
    pub(crate) fn settling(&self) -> bool {
        self.changed
    }
}

struct Built {
    fat: Fat,
    baseline: Baseline,
    /// Up to the end of the build, excluding any wait for snapshots or user input.
    elapsed: Duration,
    /// One per process before a rebuild to release its libraries. Empty otherwise.
    backups: Vec<Snapshotted>,
}

/// A build or patch on its own thread.
enum Job {
    /// A rebuild, which `gg rebuild` asked for if `asked`.
    ///
    /// It gives the build, and its sources as they were when it started.
    Rebuild {
        why: String,
        asked: Option<Asked>,
        thread: JoinHandle<Result<Built, Failure>>,
    },
    /// A patch of edits to `files` for processes `pids`.
    ///
    /// - `files`, `hashes` and `unreadable` are [`Act::Patch`]'s.
    /// - `prints` are the functions' prints after the patch.
    /// - `ran` is how `files` run after the patch ([`ran_after`]).
    /// - With `restart`, the process restarts in place with the patch.
    Patch {
        pids: Vec<u32>,
        files: Vec<PathBuf>,
        hashes: Hashes,
        unreadable: Option<PathBuf>,
        prints: Option<Prints>,
        ran: Ran,
        restart: Option<Box<Restarting>>,
        thread: JoinHandle<Patching>,
    },
}

/// What [`Patches::patch`] builds a patch from and applies it with.
struct PatchRun {
    processes: Vec<(u32, Session)>,
    files: Vec<PathBuf>,
    hashes: Hashes,
    unreadable: Option<PathBuf>,
    prints: Option<Prints>,
    ran: Ran,
    restart: Option<Box<Restarting>>,
}

/// A restart in place under way.
///
/// Holds the change it's for and why, and the sources its patch built. Its process runs those
/// sources once the restart is done. Also holds when it started, before its snapshot.
struct Restarting {
    file: PathBuf,
    why: String,
    layout: Baseline,
    since: SystemTime,
}

/// A restart in place that built, and the context needed to report its outcome.
struct Restarted<'a> {
    pid: Option<u32>,
    current: bool,
    prints: Option<&'a Prints>,
    restart: &'a Restarting,
    files: &'a [PathBuf],
    lib: Option<PathBuf>,
    built: Duration,
    to: Vec<Session>,
}

impl Job {
    fn done(&self) -> bool {
        match self {
            Job::Rebuild { thread, .. } => thread.is_finished(),
            Job::Patch { thread, .. } => thread.is_finished(),
        }
    }
}

/// How a patch went: a library per process, by its ID, the build time, and the outcomes.
///
/// Each outcome is for one process, or for all with `None`.
struct Patching {
    libs: Vec<(u32, PathBuf)>,
    built: Duration,
    outcomes: Vec<(Option<u32>, Outcome)>,
}

enum Outcome {
    /// Applied. Holds how long the game took to answer and, with a restart in place, its warnings
    /// since.
    Applied(Patched, Duration, Vec<Box<RawValue>>),
    Failed(Failure),
    /// Building the patch was refused for a reason a rebuild fixes, such as TLS or link/stub
    /// refusal. Holds why.
    NeedsRebuild(String),
    /// The sources changed as the patch built. The patch is dropped, and the sources are looked at
    /// again.
    Superseded,
    /// The patch built a module gg can't read. It isn't applied, and the game is rebuilt.
    Unreadable,
    /// The game refused to restart in place while its window is [`MINIMIZED`]. The restart waits
    /// for the window ([`HELD`]).
    Held,
}

/// Whether the game of `session` answers `ping` as [`MINIMIZED`].
fn minimized(session: &Session) -> bool {
    let pulse = Client::connect(session, "gg", CONNECT)
        .and_then(|mut client| client.call_as::<Pulse>("ping", Value::Null));
    pulse.is_ok_and(|pulse| pulse.waiting.as_deref() == Some(MINIMIZED))
}

enum Diff {
    /// A change in what a patch can't carry: a change to a file, for a reason.
    Rebuild(PathBuf, String),
    /// A change in what a patch carries only with a restart in place: a change to a module, for a
    /// reason. The other fields are like `Bodies`.
    Restart(
        PathBuf,
        String,
        Hashes,
        Option<PathBuf>,
        Option<Prints>,
        Texts,
    ),
    /// A change only in function bodies of modules, if any change at all.
    ///
    /// - Each module's hash.
    /// - The module gg can't read, if any.
    /// - The functions' prints, unless a module doesn't parse.
    /// - The texts of the modules that differ from what the processes run.
    Bodies(Hashes, Option<PathBuf>, Option<Prints>, Texts),
}

#[derive(Debug, PartialEq)]
enum Act {
    /// The processes run what the sources hold, or take a patch of it once they serve.
    Nothing,
    /// A patch of these modules, after which each module's hash is as given. Also the module gg
    /// can't read, if any.
    Patch(Vec<PathBuf>, Hashes, Option<PathBuf>),
    /// A patch and a restart in place, for a change to a module and why. The other fields are like
    /// `Patch`.
    Restart(PathBuf, String, Vec<PathBuf>, Hashes, Option<PathBuf>),
    Rebuild(PathBuf, String),
}

/// `diff`, except an edit a patch would carry restarts the game in place after a new layer type.
///
/// This holds once a restart in place gave the game a layer type the build lacks, one of `new`. It
/// doesn't hold if gg's patches map the restart's functions (`mapped`). That type's methods run the
/// restart's code. dx's patches reach that code only through functions the build has (the engine's
/// `patch::compose`), so dx's patches would change nothing it runs. `applied` are the modules'
/// hashes as of the code the processes run.
fn past_new_layers(diff: Diff, new: &[(PathBuf, String)], applied: &Hashes, mapped: bool) -> Diff {
    let Diff::Bodies(hashes, unreadable, prints, texts) = diff else {
        return diff;
    };
    let file = changed(applied, &hashes).into_iter().next();
    match (new.first(), file) {
        (Some((_, layer)), Some(file)) if !mapped => {
            let why = format!(
                "an edit since a restart in place added layer or ticker `{layer}`, whose methods \
                 only another restart in place reaches, as dx builds the patches"
            );
            Diff::Restart(file, why, hashes, unreadable, prints, texts)
        }
        _ => Diff::Bodies(hashes, unreadable, prints, texts),
    }
}

/// What the sources, as `diff` says, call for.
///
/// `games` are the processes, none while the game waits for a rebuild. `applied` are the modules'
/// hashes as of the code they run or last ran. `stale` is whether a rebuild failed since the build.
///
/// - A change a patch can't carry rebuilds.
/// - Processes that all serve take a patch of what changed since what they run. They don't if one
///   can't (its executable exports no `main`) or the build is stale. Until all serve, nothing.
/// - A change a patch carries only with a restart in place restarts a game whose processes all
///   can ([`Session::hot`]). That is a lone process, or lockstep peers, which both restart before
///   the same tick. Another game rebuilds, saying why it can't ([`Session::cold`]).
/// - A game waiting for a rebuild (crashed or hung) gets one at any change since what its
///   processes ran, because a patch made after they restart could come too late.
/// - Without `patches`, such as for a game built with cargo, what a patch would carry rebuilds.
fn act(diff: Diff, games: &[Process], applied: &Hashes, stale: bool, patches: bool) -> Act {
    let (hashes, unreadable, restart) = match diff {
        Diff::Rebuild(file, why) => return Act::Rebuild(file, why),
        Diff::Restart(file, why, hashes, unreadable, ..) => (hashes, unreadable, Some((file, why))),
        Diff::Bodies(hashes, unreadable, ..) => (hashes, unreadable, None),
    };
    let rebuild = |file: &PathBuf, why: &str| Act::Rebuild(file.clone(), why.to_owned());
    let sessions: Option<Vec<&Session>> = games.iter().map(|game| game.session).collect();
    match sessions {
        _ if games.is_empty() => match changed(applied, &hashes).first() {
            Some(file) => rebuild(file, "the game waits for a rebuild"),
            None => Act::Nothing,
        },
        None => Act::Nothing,
        Some(sessions) => {
            let files = changed(applied, &hashes);
            let Some(file) = files.first() else {
                return Act::Nothing;
            };
            if !patches {
                return rebuild(file, UNPATCHED);
            }
            if sessions.iter().any(|session| session.aslr_reference == 0) {
                let why = "the game can't take patches, as its executable exports no `main`";
                return rebuild(file, why);
            }
            if stale {
                let why = "a rebuild failed since the game's build, and patches would build with \
                           what it left";
                return rebuild(file, why);
            }
            match restart {
                None => Act::Patch(files, hashes, unreadable),
                Some((file, why)) if sessions.iter().all(|session| session.hot) => {
                    Act::Restart(file, why, files, hashes, unreadable)
                }
                Some((file, why)) => {
                    let cold = sessions.iter().find_map(|session| session.cold.as_ref());
                    match cold {
                        Some(cold) => Act::Rebuild(file, format!("{why}, and {}", cold.message)),
                        None => Act::Rebuild(file, why),
                    }
                }
            }
        }
    }
}

/// Has the game apply `table` through `client`, restarting in place with its snapshot written at
/// `restart` if given. Returns its answer and, after a restart, what it warned of since.
fn apply(
    client: &mut Client,
    table: Value,
    restart: Option<PathBuf>,
) -> Result<(Patched, Vec<Box<RawValue>>), Failure> {
    let Some(snapshot) = restart else {
        let patched = client.call_as(
            "patch",
            Patch {
                table,
                restart: None,
            },
        )?;
        return Ok((patched, Vec::new()));
    };
    // Where the game's log stands, to read the restart's warnings from.
    let read = client.call_as::<LogEvents>("logs", json!({"last": 0}))?;
    let patch = Patch {
        table,
        restart: Some(snapshot),
    };
    let patched = client.call_as("patch", patch)?;
    let from = json!({"level": "warn", "from": read.next, "run": read.run});
    Ok((patched, runs::read_events(client, from)))
}

/// The modules whose hashes differ from `from` to `to`, and those `to` lacks, which a restart in
/// place removes.
fn changed(from: &Hashes, to: &Hashes) -> Vec<PathBuf> {
    let changed = (to.iter()).filter(|(path, hash)| from.get(*path) != Some(*hash));
    let removed = from.keys().filter(|path| !to.contains_key(*path));
    let mut changed: Vec<PathBuf> = changed
        .map(|(path, _)| path)
        .chain(removed)
        .cloned()
        .collect();
    changed.sort();
    changed
}

/// How the sources, with `stamps`, differ from what the processes run.
///
/// `baseline` is what the processes run: the build's sources, or the sources as of the last
/// restart in place.
///
/// - A file outside the game's modules added, removed or changed needs a rebuild. So does an edit
///   to a function only `main` reaches ([`reach`]). That rebuild is given with the function's
///   module if the module changed, else with the edited constant's module.
/// - A module added or removed, or a change outside function bodies of modules
///   ([`classify::classify`]), needs a restart in place. The first by path is the one given. So
///   does an edit to a constant used outside function bodies of the modules ([`classify::uses`]),
///   given with the constant's module. So do edits to startup code, saved callbacks and code
///   whose hidden types could change layout.
/// - These are no change: a new stamp with the same content; an edit of only doc comments or
///   tests, since the text a patch left in a module (`ran`); and a module added that no module
///   declares ([`undeclared`]).
fn diff(sources: &Sources, baseline: &Baseline, stamps: &Stamps, ran: &Ran) -> Diff {
    let undeclared = undeclared(sources, baseline, stamps);
    let added = (stamps.keys())
        .filter(|path| !baseline.files.contains_key(*path) && !undeclared.contains(*path));
    let removed = (baseline.files.keys()).filter(|path| !stamps.contains_key(*path));
    // The first edit a patch carries only with a restart in place, and why.
    let mut restart: Option<(PathBuf, String)> = None;
    for file in added.chain(removed) {
        if !sources.module(file) {
            return Diff::Rebuild(file.clone(), OUTSIDE.to_owned());
        }
        restart.get_or_insert_with(|| (file.clone(), "a module added or removed".to_owned()));
    }
    let (mut hashes, mut unreadable) = (Hashes::new(), None);
    // The constants whose values differ, by name, with their modules; the edited modules' texts.
    let (mut consts, mut texts) = (Vec::new(), BTreeMap::new());
    for (path, stamp) in stamps {
        let module = sources.module(path);
        let Some(known) = baseline.files.get(path) else {
            if undeclared.contains(path) {
                continue;
            }
            // A module added, which only a restart in place carries.
            let Ok(content) = fs::read(path) else {
                return Diff::Rebuild(path.clone(), "a file gg can't read".to_owned());
            };
            hashes.insert(path.clone(), hash_of(&content));
            texts.insert(path.clone(), String::from_utf8_lossy(&content).into_owned());
            continue;
        };
        let mut hash = known.hash;
        if *stamp != known.stamp {
            let Ok(content) = fs::read(path) else {
                return Diff::Rebuild(path.clone(), "a file gg can't read".to_owned());
            };
            hash = hash_of(&content);
            if hash != known.hash {
                let text = String::from_utf8_lossy(&content).into_owned();
                // Only the game's modules have their text kept.
                let edit = match &known.text {
                    _ if module && tests_only(path, baseline) => Edit::Same,
                    Some(old) => classify::classify(old, &text),
                    None if module => Edit::Rebuild("an edit to a module that isn't UTF-8"),
                    None => Edit::Rebuild(OUTSIDE),
                };
                match edit {
                    // The build's own code is what the game runs: keep its hash.
                    Edit::Same => hash = known.hash,
                    Edit::Bodies { consts: edited } => {
                        consts.extend(edited.into_iter().map(|name| (name, path.clone())));
                        // The processes run what a patch left: keep its hash.
                        if let Some((patched, old)) = ran.get(path)
                            && classify::classify(old, &text) == Edit::Same
                        {
                            hash = *patched;
                        }
                    }
                    Edit::Unreadable => unreadable = Some(path.clone()),
                    Edit::Rebuild(why) if !module => {
                        return Diff::Rebuild(path.clone(), why.to_owned());
                    }
                    Edit::Rebuild(why) => {
                        restart.get_or_insert_with(|| (path.clone(), why.to_owned()));
                    }
                }
                texts.insert(path.clone(), text);
            }
        }
        if module {
            hashes.insert(path.clone(), hash);
        }
    }
    // The game's modules as they are now, except those built only for tests.
    let now: Vec<(&Path, Option<&str>)> = (hashes.keys())
        .filter(|path| !tests_only(path, baseline))
        .map(|path| {
            let known = baseline
                .files
                .get(path)
                .and_then(|known| known.text.as_deref());
            (
                path.as_path(),
                texts.get(path).map(String::as_str).or(known),
            )
        })
        .collect();
    if !consts.is_empty() {
        let names: Vec<String> = consts.iter().map(|(name, _)| name.clone()).collect();
        let modules: Vec<(&Path, &str)> = (now.iter())
            .filter_map(|&(path, text)| Some((path, text?)))
            .collect();
        if let Uses::Rebuild(at, why) = classify::uses(&modules, &names) {
            restart.get_or_insert_with(|| (consts[at].1.clone(), why.to_owned()));
        }
    }
    let prints = match () {
        // A patch hears rustc's errors, and a build of it rebuilds.
        _ if unreadable.is_some() => None,
        _ if texts.is_empty() => baseline.prints.clone(),
        _ => read_prints(&now),
    };
    if let (Some(prints), Some(built)) = (&prints, &baseline.prints) {
        let file = |code: &Code| match consts.first() {
            Some((_, constant)) if !texts.contains_key(&code.module) => constant.clone(),
            _ => code.module.clone(),
        };
        if let Some((code, main)) = prints.started(built) {
            if main {
                let why = format!(
                    "an edit changing `{}`, which `main` calls as the game's process starts",
                    code.name
                );
                return Diff::Rebuild(file(code), why);
            }
            let why = format!(
                "an edit changing `{}`, which runs as the game starts, before the patch",
                code.name
            );
            restart.get_or_insert((file(code), why));
        } else if restart.is_none()
            && let Some((code, why)) = prints.retained(built)
        {
            restart = Some((
                file(code),
                format!("an edit affecting `{}`: {why}", code.name),
            ));
        }
    } else if unreadable.is_none()
        && let Some(file) = texts.keys().next()
    {
        return Diff::Rebuild(
            file.clone(),
            "a module gg can't read may hide a call".to_owned(),
        );
    }
    match restart {
        Some((file, why)) => Diff::Restart(file, why, hashes, unreadable, prints, texts),
        None => Diff::Bodies(hashes, unreadable, prints, texts),
    }
}

/// The game's modules added since `baseline` that no module declares.
///
/// A module's file saved before the `mod` line that makes it a module isn't the crate's yet. The
/// save with that line restarts the game in place. Nothing counts as undeclared where a module
/// can't be read.
fn undeclared(sources: &Sources, baseline: &Baseline, stamps: &Stamps) -> BTreeSet<PathBuf> {
    let added: Vec<&PathBuf> = (stamps.keys())
        .filter(|path| sources.module(path) && !baseline.files.contains_key(*path))
        .collect();
    if added.is_empty() {
        return BTreeSet::new();
    }
    let mut texts = Vec::new();
    for path in stamps.keys().filter(|path| sources.module(path)) {
        match fs::read_to_string(path) {
            Ok(text) => texts.push(text),
            Err(_) => return BTreeSet::new(),
        }
    }
    (added.into_iter())
        .filter(|path| !declared(path, &sources.modules, &texts))
        .cloned()
        .collect()
}

/// Whether some module of `texts` may declare `path`, a module's file under `modules`.
///
/// A module may declare it if the module has `mod` and the name as words, or the file's name, as
/// `#[path]` or `include!` give it. This may match a comment or the wrong parent. That costs a
/// restart for nothing, while missing a declaration would leave a module out. The crate's roots
/// and binaries always count, because cargo finds them itself.
fn declared(path: &Path, modules: &Path, texts: &[String]) -> bool {
    let Some(file) = path.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    let parent = path.parent();
    if (parent == Some(modules) && matches!(file, "main.rs" | "lib.rs"))
        || path.starts_with(modules.join("bin"))
    {
        return true;
    }
    let (name, named) = if file == "mod.rs" {
        let name = parent
            .and_then(Path::file_name)
            .and_then(|name| name.to_str());
        (name, name.map(|name| format!("{name}/mod.rs")))
    } else {
        (file.strip_suffix(".rs"), Some(file.to_owned()))
    };
    let (Some(name), Some(named)) = (name, named) else {
        return true;
    };
    (texts.iter()).any(|text| text.contains(&named) || declares(text, name))
}

/// Whether `text` has the word `mod`, then `name` as a word, raw or not.
fn declares(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices("mod").any(|(at, _)| {
        let rest = &text[at + 3..];
        let after = rest.trim_start();
        let tail = after.strip_prefix("r#").unwrap_or(after).strip_prefix(name);
        text[..at].chars().next_back().is_none_or(|c| !word(c))
            && after.len() < rest.len()
            && tail.is_some_and(|tail| !tail.starts_with(word))
    })
}

/// How `files`, a patch's modules, run once the patch is applied.
///
/// A module whose hash after the patch, in `hashes`, is its text's hash, in `texts`, runs that
/// text. The others run what the build or an earlier patch left, and gg compares edits with that
/// code's own text.
fn ran_after(files: &[PathBuf], hashes: &Hashes, texts: &Texts) -> Ran {
    let ran = files.iter().filter_map(|file| {
        let (hash, text) = (*hashes.get(file)?, texts.get(file)?);
        (hash == hash_of(text.as_bytes())).then(|| (file.clone(), (hash, text.clone())))
    });
    ran.collect()
}

/// The prints of the game's `modules`, each given as its path and text.
///
/// `None` if one has no text because it isn't UTF-8, or one doesn't parse.
fn read_prints(modules: &[(&Path, Option<&str>)]) -> Option<Prints> {
    let modules: Option<Vec<(&Path, &str)>> = (modules.iter())
        .map(|&(path, text)| Some((path, text?)))
        .collect();
    reach::prints(&modules?)
}

/// Whether the module at `path` is built only for tests.
///
/// Such a module is declared apart under `#[cfg(test)]`, as `#[cfg(test)] mod tests;`, in a module
/// of the build's. It is a file of its own, or a file of a module that is built only for tests.
fn tests_only(path: &Path, baseline: &Baseline) -> bool {
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) else {
        return false;
    };
    // `dir/name.rs` and `dir/name/mod.rs` are the module `name`, declared in a file of `dir`'s.
    let (name, dir) = if stem == "mod" {
        match (dir.file_name(), dir.parent()) {
            (Some(name), Some(parent)) => (name, parent),
            _ => return false,
        }
    } else {
        (stem, dir)
    };
    let name = name.to_string_lossy();
    let mut parents: Vec<PathBuf> = ["mod.rs", "main.rs", "lib.rs"]
        .iter()
        .map(|file| dir.join(file))
        .collect();
    if let (Some(up), Some(base)) = (dir.parent(), dir.file_name()) {
        parents.push(up.join(base).with_extension("rs"));
    }
    parents.retain(|parent| parent != path);
    parents.iter().any(|parent| {
        let Some(Known {
            text: Some(text), ..
        }) = baseline.files.get(parent)
        else {
            return false;
        };
        let root = parent
            .file_stem()
            .is_some_and(|stem| stem == "main" || stem == "lib");
        classify::declares_test(text, &name) || (!root && tests_only(parent, baseline))
    })
}

/// What patches watch, as cargo says of the game's package.
///
/// - The game's modules: the `.rs` files under its binary's root module's directory. A patch may
///   carry edits of these.
/// - What rebuilds the game: the workspace's manifest and lock file, the game's manifest and build
///   script, and what the last build read, as its [`Inputs`] list. Before that build, the
///   directories of the path packages the game depends on: the workspace's, and an engine by path.
///
/// [`walk`] says what's skipped.
#[derive(Clone)]
struct Sources {
    modules: PathBuf,
    /// The game's package's directory, which its modules' directory may be.
    game: PathBuf,
    /// Its integration tests' directory.
    tests: PathBuf,
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
    /// The workspace's lock file, among `files`.
    lock: PathBuf,
    /// The directory cargo builds into. Builds write its files rather than read them.
    target: PathBuf,
    /// The name and directory of each package with a build script, as [`Package`]'s.
    scripts: Vec<(String, PathBuf)>,
}

impl Sources {
    fn new(package: &Package) -> Self {
        let lock = package.root.join("Cargo.lock");
        let mut files = vec![
            package.root.join("Cargo.toml"),
            lock.clone(),
            package.manifest.clone(),
        ];
        files.extend(package.build_script.clone());
        files.sort();
        files.dedup();
        let game = package
            .manifest
            .parent()
            .map(Path::to_owned)
            .unwrap_or_default();
        Self {
            modules: package.modules.clone(),
            tests: game.join("tests"),
            game,
            dirs: package.deps.clone(),
            files,
            lock,
            target: package.target.clone(),
            scripts: package.scripts.clone(),
        }
    }

    /// The directories and files watched, with `inputs`, except the files `inputs` list.
    fn paths<'a>(&'a self, inputs: Option<&'a Inputs>) -> Vec<&'a Path> {
        let dirs = inputs.map_or(&self.dirs, |inputs| &inputs.dirs);
        let paths = iter::once(&self.modules).chain(dirs).chain(&self.files);
        paths.map(PathBuf::as_path).collect()
    }

    fn module(&self, path: &Path) -> bool {
        path.starts_with(&self.modules)
            && path.extension().is_some_and(|extension| extension == "rs")
            && !self.files.iter().any(|file| file == path)
    }

    /// The inputs rustc reads for this game outside its modules, even through macros.
    ///
    /// rustc names them relative to the workspace. Cargo's dep-info folds `..` components in
    /// embedded paths such as `src/../level.txt`.
    fn embedded(&self, dep_info: &Path) -> Option<BTreeSet<PathBuf>> {
        let root = self.lock.parent()?;
        let paths = dependencies(&fs::read_to_string(dep_info).ok()?)?;
        let paths = paths.into_iter().map(|path| rooted(root, &path));
        Some(
            paths
                .filter(|path| !self.module(path) && !path.starts_with(&self.target))
                .collect(),
        )
    }

    /// A patch that changes these inputs must rebuild so cargo updates the files gg watches.
    fn changed_inputs(&self, fat: &Fat, inputs: Option<&Inputs>) -> Option<String> {
        let Some(embedded) = fat.dep_info().and_then(|path| self.embedded(&path)) else {
            return Some("gg can't read the patch's dep-info".to_owned());
        };
        let old = inputs.map(|inputs| &inputs.embedded);
        let changed = match old {
            Some(old) => embedded.symmetric_difference(old).next(),
            None => embedded.first(),
        }?;
        Some(format!(
            "the game's embedded files changed ({})",
            changed.display()
        ))
    }

    /// Before a build, scan the packages and what the preceding build read.
    fn initial(&self, previous: Option<&Inputs>) -> Stamps {
        let mut stamps = previous.map_or_else(Stamps::new, |inputs| self.scan_rest(Some(inputs)));
        stamps.extend(self.scan(None));
        stamps
    }

    /// The stamps of the files watched: with `inputs`, those of the build that listed them.
    fn scan(&self, inputs: Option<&Inputs>) -> Stamps {
        let mut stamps = self.scan_rest(inputs);
        stamp_modules(&mut stamps, &self.scan_modules());
        stamps
    }

    /// The stamps of the game's modules, which patches carry the edits of.
    fn scan_modules(&self) -> Stamps {
        let mut stamps = Stamps::new();
        let root = self.modules == self.game;
        walk(
            &self.modules,
            root,
            &|path: &Path| self.module(path),
            &mut stamps,
        );
        stamps
    }

    /// The stamps of the game's integration tests, which no build of the game reads.
    fn scan_tests(&self) -> Stamps {
        let mut stamps = Stamps::new();
        let rust = |path: &Path| path.extension().is_some_and(|extension| extension == "rs");
        walk(&self.tests, false, &rust, &mut stamps);
        stamps
    }

    /// The stamps of the other files watched (see [`scan`](Self::scan)), with the modules the
    /// build read among them.
    fn scan_rest(&self, inputs: Option<&Inputs>) -> Stamps {
        let mut stamps = Stamps::new();
        // A package's directory leaves out what no build reads. A directory a build script watches
        // is read whole, like cargo does.
        let dirs = inputs.map_or(&self.dirs, |inputs| &inputs.dirs);
        for dir in dirs {
            let package = inputs.is_none_or(|inputs| inputs.from.is_none());
            walk(dir, package, &|_: &Path| true, &mut stamps);
        }
        let listed = inputs.map_or(&[][..], |inputs| &inputs.files);
        for file in self.files.iter().chain(listed) {
            if let Ok(metadata) = fs::metadata(file) {
                stamps.insert(file.clone(), stamped(metadata));
            }
        }
        if let Some(inputs) = inputs {
            stamp_inputs(&mut stamps, &inputs.embedded);
        }
        stamps
    }
}

/// A patch must see the same contents before and after it builds. A full scan for `gg wait`
/// must also catch edits that preserved both file size and time.
fn stamp_modules(stamps: &mut Stamps, modules: &Stamps) {
    for (path, stamp) in modules {
        stamps.insert(path.clone(), content_stamp(path, *stamp));
    }
}

fn stamp_inputs<'a>(stamps: &mut Stamps, paths: impl IntoIterator<Item = &'a PathBuf>) {
    for path in paths {
        if let Some(stamp) = stamps.get_mut(path) {
            *stamp = content_stamp(path, *stamp);
        }
    }
}

fn content_stamp(path: &Path, stamp: Stamp) -> Stamp {
    let (at, Check::Length(len)) = stamp? else {
        return stamp;
    };
    // The file can grow between stat and open. Read at most the length we checked.
    let mut bytes = vec![0; usize::try_from(len).ok()?];
    fs::File::open(path).ok()?.read_exact(&mut bytes).ok()?;
    Some((at, Check::Content(hash_of(&bytes))))
}

/// Resolves a rustc path like cargo does, without following symlinks.
fn rooted(root: &Path, path: &Path) -> PathBuf {
    let mut absolute = PathBuf::new();
    for part in root.join(path).components() {
        if part == std::path::Component::ParentDir {
            absolute.pop();
        } else {
            absolute.push(part);
        }
    }
    absolute
}

/// Paths a module includes literally, before rustc reports what the build actually read.
///
/// The tokens cover calls nested in other macros. A path made by expansion comes from dep-info.
fn includes(module: &Path, text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if !text.contains("include") {
        return paths;
    }
    let (Some(dir), Ok(tokens)) = (module.parent(), text.parse()) else {
        return paths;
    };
    let tokens = syn::buffer::TokenBuffer::new2(tokens);
    let mut groups = vec![tokens.begin()];
    while let Some(mut at) = groups.pop() {
        while let Some((_, next)) = at.token_tree() {
            if let Some((inner, ..)) = at.any_group() {
                groups.push(inner);
            } else if let Some((name, _)) = at.ident()
                && (name == "include" || name == "include_str" || name == "include_bytes")
                && let Some((bang, group)) = next.punct()
                && bang.as_char() == '!'
                && let Some((inner, ..)) = group.any_group()
                && let Ok(path) = syn::parse2::<syn::LitStr>(inner.token_stream())
            {
                paths.push(rooted(dir, Path::new(&path.value())));
            }
            at = next;
        }
    }
    paths
}

/// What a build read, as cargo's dep-info beside its executable lists it.
///
/// It holds the files rustc read for each path package the game builds with: the package's modules
/// and what they embed (`include_str!`). It also holds what their build scripts watch. So an edit
/// to a package's docs, or to a module built only for its tests, isn't watched.
///
/// Left out are what builds wrote, under the target directory, and the `src` directories the
/// game's build script watches whole for its source digest (`gg_api::build`). That digest only
/// names the build. A `src` a build script also watches by its own line stays, because the script
/// may generate code from files there ([`watched_by_scripts`]).
#[derive(Clone, Debug, PartialEq)]
struct Inputs {
    /// The dep-info file. Without one, the package directories stay watched whole.
    from: Option<PathBuf>,
    files: Vec<PathBuf>,
    /// Those a build script watches.
    dirs: Vec<PathBuf>,
    /// The binary crate's own inputs outside its modules, for comparison with later patches.
    embedded: BTreeSet<PathBuf>,
}

impl Inputs {
    /// The last build's inputs, even before this run's first build.
    ///
    /// Cargo writes under `target/<profile>`, or `target/<triple>/<profile>` as dx builds do.
    /// A shared target directory can hold a binary of the same name from a different workspace.
    fn previous(sources: &Sources, bin: &str, release: bool) -> Option<Self> {
        let profiles: &[&str] = if release {
            &["release"]
        } else {
            &["debug", "desktop-dev"]
        };
        let target = &sources.target;
        let triples = fs::read_dir(target)
            .into_iter()
            .flatten()
            .flatten()
            .map(|dir| dir.path());
        let dirs = iter::once(target.clone()).chain(triples);
        let mut found = Vec::new();
        for dir in dirs {
            for profile in profiles {
                let exe = dir.join(profile).join(bin);
                if let Ok(at) =
                    fs::metadata(exe.with_extension("d")).and_then(|file| file.modified())
                {
                    found.push((at, exe));
                }
            }
        }
        found.sort();
        found.into_iter().rev().find_map(|(_, exe)| {
            let inputs = Self::read(&exe, sources)?;
            inputs
                .files
                .iter()
                .any(|path| sources.module(path))
                .then_some(inputs)
        })
    }

    /// What the build of the executable at `exe` read; `None` if its dep-info can't be read.
    fn read(exe: &Path, sources: &Sources) -> Option<Self> {
        let from = exe.with_extension("d");
        let paths = dep_info(&fs::read_to_string(&from).ok()?)?;
        let build = from
            .parent()
            .map(|dir| dir.join("build"))
            .unwrap_or_default();
        let own = watched_by_scripts(&build, &sources.scripts);
        let (mut files, mut dirs) = (Vec::new(), Vec::new());
        for path in paths {
            if path.starts_with(&sources.target) {
                continue;
            }
            let digests = path.ends_with("src") && path.with_file_name("Cargo.toml").is_file();
            if !path.is_dir() {
                files.push(path);
            } else if !digests || own.contains(&path) {
                dirs.push(path);
            }
        }
        Some(Self {
            from: Some(from),
            files,
            dirs,
            embedded: BTreeSet::new(),
        })
    }
}

/// The paths that build scripts' own `rerun-if-changed` lines name, except the source digest's.
///
/// Each script's lines are read from its newest run's `output`, in `build/<name>-<hash>`, where
/// `scripts` gives each package's name and directory. A relative path is from that directory.
///
/// A script that sets `GG_SOURCE` ran the digest (`gg_api::build::emit`), which names each `src`
/// once. So one line for each `src` there is the digest's, and any more are the script's own.
/// Files that can't be read name nothing.
fn watched_by_scripts(build: &Path, scripts: &[(String, PathBuf)]) -> BTreeSet<PathBuf> {
    let mut newest: Vec<Option<(SystemTime, PathBuf)>> = vec![None; scripts.len()];
    for entry in fs::read_dir(build).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ran = |(package, _): &(String, PathBuf)| {
            let hash = name.strip_prefix(package.as_str())?.strip_prefix('-')?;
            let hex = hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
            hex.then_some(())
        };
        let Some(index) = scripts.iter().position(|script| ran(script).is_some()) else {
            continue;
        };
        let output = entry.path().join("output");
        let Ok(modified) = fs::metadata(&output).and_then(|metadata| metadata.modified()) else {
            continue;
        };
        if newest[index].as_ref().is_none_or(|(at, _)| modified > *at) {
            newest[index] = Some((modified, output));
        }
    }
    let mut own = BTreeSet::new();
    for ((_, dir), newest) in scripts.iter().zip(newest) {
        let Some(text) = newest.and_then(|(_, output)| fs::read_to_string(output).ok()) else {
            continue;
        };
        let mut watched = Vec::new();
        let mut digest = false;
        for line in text.lines() {
            let Some(line) = (line.strip_prefix("cargo::")).or_else(|| line.strip_prefix("cargo:"))
            else {
                continue;
            };
            if let Some(path) = line.strip_prefix("rerun-if-changed=") {
                watched.push(dir.join(path));
            }
            digest |= line.starts_with("rustc-env=GG_SOURCE=");
        }
        if digest {
            let digests: BTreeSet<PathBuf> = (watched.iter())
                .filter(|path| path.ends_with("src"))
                .cloned()
                .collect();
            for src in digests {
                let first = watched.iter().position(|path| *path == src);
                watched.remove(first.expect("watched"));
            }
        }
        own.extend(watched);
    }
    own
}

/// The paths a dep-info file's first rule depends on.
///
/// cargo writes the rule as `target: path path…`, with a space in a path escaped by a backslash.
/// `None` if the file has no rule, or a path is relative, like cargo's `build.dep-info-basedir`
/// makes them.
fn dep_info(text: &str) -> Option<Vec<PathBuf>> {
    let paths = dependencies(text)?;
    paths.iter().all(|path| path.is_absolute()).then_some(paths)
}

/// The paths in the first rule, including rustc's workspace-relative paths.
fn dependencies(text: &str) -> Option<Vec<PathBuf>> {
    let line = text.lines().next()?;
    let (_, deps) = line.split_once(": ")?;
    let mut paths = Vec::new();
    let mut path = String::new();
    let mut chars = deps.chars().peekable();
    while let Some(char) = chars.next() {
        match char {
            '\\' if chars.peek() == Some(&' ') => path.push(chars.next()?),
            ' ' => paths.extend((!path.is_empty()).then(|| PathBuf::from(mem::take(&mut path)))),
            _ => path.push(char),
        }
    }
    paths.extend((!path.is_empty()).then(|| PathBuf::from(path)));
    Some(paths)
}

/// Adds the stamp of each file under `dir` that `keep` keeps.
///
/// It skips:
///
/// - Hidden entries (an editor's locks).
/// - Backups ending in `~`.
/// - Other packages' directories.
/// - With `root` (`dir` is a package's own), directories no build reads, [`UNBUILT`].
fn walk(dir: &Path, root: bool, keep: &impl Fn(&Path) -> bool, stamps: &mut Stamps) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if name.starts_with('.') || name.ends_with('~') {
            continue;
        }
        if kind.is_dir() {
            let unbuilt = root && UNBUILT.contains(&&*name);
            if !unbuilt && !path.join("Cargo.toml").exists() {
                walk(&path, false, keep, stamps);
            }
        } else if keep(&path) {
            // Not the entry's own metadata: Windows reads it from the directory, which NTFS may
            // update late, so a save could keep its old stamp. On Unix both are a `stat`.
            stamps.insert(path.clone(), fs::metadata(&path).ok().and_then(stamped));
        }
    }
}

/// The sources as of a build's start, which edits are compared with.
#[derive(Clone)]
struct Baseline {
    files: BTreeMap<PathBuf, Known>,
    modules: Hashes,
    /// The prints of the functions of the game's modules, except those built only for tests.
    /// `None` if gg can't read one.
    prints: Option<Prints>,
    /// What the build read, once it [narrowed](Self::narrow) `files` to them.
    inputs: Option<Inputs>,
    /// When the build started, taken before its scan. rustc may have read a file saved since
    /// then before the save, so [`narrow`](Self::narrow) doesn't take that file as built.
    since: SystemTime,
}

#[derive(Clone)]
struct Known {
    stamp: Stamp,
    hash: u64,
    text: Option<String>,
}

impl Baseline {
    /// Takes every file a build might read, before it says what it read.
    ///
    /// These are the files watched before a build, the path packages' directories among them, and
    /// what the last build `read`. Literal includes also cover new inputs before a first build.
    fn new(sources: &Sources, read: Option<&Inputs>) -> Self {
        let since = SystemTime::now();
        let (mut files, mut modules) = (BTreeMap::new(), Hashes::new());
        for (path, mut stamp) in sources.initial(read) {
            let content = fs::read(&path).unwrap_or_default();
            let hash = hash_of(&content);
            // A save between the scan and this read must leave the stamp matching the
            // text we compare edits with. Otherwise an undo can look unchanged.
            if let Some((_, Check::Content(digest))) = &mut stamp {
                *digest = hash;
            }
            let mut text = None;
            if sources.module(&path) {
                modules.insert(path.clone(), hash);
                text = String::from_utf8(content).ok();
            }
            files.insert(path, Known { stamp, hash, text });
        }
        let mut baseline = Self {
            files,
            modules,
            prints: None,
            inputs: None,
            since,
        };
        let modules: Vec<(&Path, Option<&str>)> = (baseline.modules.keys())
            .filter(|path| !tests_only(path, &baseline))
            .map(|path| (path.as_path(), baseline.files[path].text.as_deref()))
            .collect();
        baseline.prints = read_prints(&modules);
        for path in baseline.literals() {
            if !baseline.files.contains_key(&path) && path.is_file() {
                baseline.refresh(&path);
            }
        }
        baseline
    }

    fn literals(&self) -> BTreeSet<PathBuf> {
        self.modules
            .keys()
            .filter(|path| !tests_only(path, self))
            .flat_map(|path| includes(path, self.files[path].text.as_deref().unwrap_or_default()))
            .collect()
    }

    fn built(&mut self, sources: &Sources, fat: &Fat) {
        self.refresh(&sources.lock);
        let embedded = fat.dep_info().and_then(|path| sources.embedded(&path));
        self.narrow(sources, &fat.exe, embedded);
    }

    /// Narrows the files to what the build of the executable at `exe` read, as its [`Inputs`] list
    /// them.
    ///
    /// A module or embedded file missing at the start reads as added. A different new input is
    /// taken as built unless saved since the build started. A removed input stays removed.
    fn narrow(&mut self, sources: &Sources, exe: &Path, embedded: Option<BTreeSet<PathBuf>>) {
        let mut inputs = Inputs::read(exe, sources).unwrap_or_else(|| Inputs {
            from: None,
            dirs: sources.dirs.clone(),
            files: Vec::new(),
            embedded: BTreeSet::new(),
        });
        let embedded = embedded.unwrap_or_else(|| {
            self.literals()
                .into_iter()
                .filter(|path| {
                    !sources.module(path)
                        && !path.starts_with(&sources.target)
                        && (inputs.files.contains(path)
                            || (inputs.from.is_none() && path.is_file()))
                })
                .collect()
        });
        for path in &embedded {
            if !inputs.files.contains(path) {
                inputs.files.push(path.clone());
            }
        }
        inputs.embedded = embedded;
        let stamps = sources.scan(Some(&inputs));
        let watched = |path: &Path| {
            stamps.contains_key(path)
                || sources.module(path)
                || (sources.files.iter().chain(&inputs.files)).any(|file| file == path)
                || inputs.dirs.iter().any(|dir| path.starts_with(dir))
        };
        self.files.retain(|path, _| watched(path));
        for (path, stamp) in stamps {
            if inputs.embedded.contains(&path) {
                // The first scan may have stamped this file by length. Compare the bytes
                // from before the build even if cargo first named the input after it.
                if let Some(known) = self.files.get_mut(&path) {
                    if let Some((at, Check::Length(_) | Check::Content(_))) = known.stamp {
                        known.stamp = Some((at, Check::Content(known.hash)));
                    } else if matches!(stamp, Some((_, Check::Large { .. })))
                        && known.stamp == stamp
                        && !fs::read(&path).is_ok_and(|bytes| hash_of(&bytes) == known.hash)
                    {
                        self.files.remove(&path);
                    }
                }
                continue;
            }
            let saved = stamp.is_some_and(|(at, _)| at >= self.since);
            if !sources.module(&path) && !self.files.contains_key(&path) && !saved {
                let hash = hash_of(&fs::read(&path).unwrap_or_default());
                let text = None;
                self.files.insert(path, Known { stamp, hash, text });
            }
        }
        self.inputs = Some(inputs);
    }

    /// The sources as a restart in place's patch builds them.
    ///
    /// They are these sources, with the game's modules as `stamps` have them. The modules that
    /// differ hold `texts`, and the functions' prints are `prints`. The restart's process runs
    /// these sources once restarted.
    fn restarted(
        &self,
        sources: &Sources,
        stamps: &Stamps,
        texts: &Texts,
        prints: Option<Prints>,
    ) -> Self {
        let mut files = self.files.clone();
        files.retain(|path, _| !sources.module(path) || stamps.contains_key(path));
        for (path, text) in texts {
            let Some(&stamp) = stamps.get(path) else {
                continue;
            };
            let (hash, text) = (hash_of(text.as_bytes()), Some(text.clone()));
            files.insert(path.clone(), Known { stamp, hash, text });
        }
        let modules = (files.iter())
            .filter(|(path, _)| sources.module(path))
            .map(|(path, known)| (path.clone(), known.hash))
            .collect();
        Self {
            files,
            modules,
            prints,
            inputs: self.inputs.clone(),
            since: self.since,
        }
    }

    /// Takes the non-module file at `path` as it is now.
    fn refresh(&mut self, path: &Path) {
        let Ok(metadata) = fs::metadata(path) else {
            return;
        };
        let hash = hash_of(&fs::read(path).unwrap_or_default());
        let (stamp, text) = (stamped(metadata), None);
        self.files
            .insert(path.to_owned(), Known { stamp, hash, text });
    }

    fn stamps(&self) -> Stamps {
        let stamps = (self.files.iter()).map(|(path, known)| (path.clone(), known.stamp));
        stamps.collect()
    }
}

fn hash_of(content: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

fn recovered(failure: &Failure) -> Value {
    json!({"event": "recovered", "was": failure.code})
}

fn error(failure: &Failure) -> Value {
    json!({"code": failure.code, "message": failure.message})
}

/// Has each game of `sessions` log a warning through the API's `note`.
///
/// The warning has `code`, `message` (cut by [`fit`]) and `fields`, an object. A client following
/// the game's logs then learns what `gg run` prints. This runs on its own thread, because an ended
/// game takes a while to refuse the connection on Windows. A game that doesn't take the note
/// (ended, or older than `note`) goes without.
fn note(sessions: Vec<Session>, code: &str, message: &str, fields: &Value) {
    if sessions.is_empty() {
        return;
    }
    let note = Note {
        code: code.to_owned(),
        level: NoteLevel::Warn,
        message: fit(message, gg_api::MOST_NOTE),
        fields: fields.as_object().cloned(),
    };
    let note = serde_json::to_value(note).expect("a note serializes");
    thread::spawn(move || {
        for session in sessions {
            let noted = Client::connect(&session, "gg", CONNECT)
                .and_then(|mut client| client.call("note", note.clone()));
            drop(noted);
        }
    });
}

/// Has each game of `sessions` log `gg.attach_changed` for the edits to `edited`, code only a
/// layer's `attach` reaches, if any.
fn tell_attach(sessions: Vec<Session>, edited: &[Code]) {
    if edited.is_empty() {
        return;
    }
    let files = modules(edited);
    let names: Vec<&str> = edited.iter().map(|code| code.name.as_str()).collect();
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    let message = format!(
        "Edits to {} change code only a layer's `attach` runs ({}), which builds the world as the \
         game starts afresh; this run keeps its world, as its restarts start from snapshots, so \
         `gg rebuild --fresh`, which starts the game afresh, shows the change; run it after `gg \
         scene save`, because a fresh start loses the world's unsaved edits",
        listed(&files),
        quoted.join(", ")
    );
    let fields = json!({"files": files, "functions": names});
    note(
        sessions,
        codes::GG_ATTACH_CHANGED.as_str(),
        &message,
        &fields,
    );
}

/// The modules of `codes`, which come sorted, each once.
fn modules(codes: &[Code]) -> Vec<PathBuf> {
    let mut modules: Vec<PathBuf> = codes.iter().map(|code| code.module.clone()).collect();
    modules.dedup();
    modules
}

fn listed(files: &[PathBuf]) -> String {
    let paths: Vec<String> = (files.iter())
        .map(|file| file.display().to_string())
        .collect();
    paths.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dep-info file's rule as cargo writes it: `target` depends on `deps`.
    fn rule(target: &Path, deps: &[PathBuf]) -> String {
        let escaped = |path: &Path| path.display().to_string().replace(' ', "\\ ");
        let deps: Vec<String> = deps.iter().map(|dep| escaped(dep)).collect();
        format!("{}: {}\n", escaped(target), deps.join(" "))
    }

    /// Writes files under `root`, each write stamped a second past the last.
    ///
    /// So a scan sees every edit, whatever the clock's resolution and whether the edit keeps the
    /// file's length. The times are long past, and stamps are only compared for equality.
    fn writer(root: &Path) -> impl Fn(&str, &str) + '_ {
        use std::sync::atomic::{AtomicU64, Ordering};
        static WRITES: AtomicU64 = AtomicU64::new(0);
        move |path, text| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a directory")).expect("a directory");
            fs::write(&path, text).expect("written");
            let second = 1_000_000_000 + WRITES.fetch_add(1, Ordering::Relaxed);
            let at = SystemTime::UNIX_EPOCH + Duration::from_secs(second);
            let file = fs::File::options().write(true).open(&path).expect("opened");
            file.set_modified(at).expect("stamped");
        }
    }

    #[test]
    fn a_dep_info_file_gives_the_paths_its_first_rule_depends_on() {
        let root = std::env::temp_dir().join("gg dep info");
        let (exe, main, spaced) = (
            root.join("target/game"),
            root.join("src/main.rs"),
            root.join("my levels/one level.txt"),
        );
        let deps = vec![main, spaced];
        let text = rule(&exe, &deps) + &rule(&exe.with_extension("pdb"), &deps[..1]);
        assert_eq!(dep_info(&text), Some(deps));
        let relative = format!("{}: src/main.rs\n", exe.display());
        assert_eq!(dep_info(&relative), None, "a relative path");
        assert_eq!(dep_info("no rule\n"), None);
        assert_eq!(dep_info(""), None);
    }

    /// Once a build says what it read, its docs, a module built only for its tests, and what builds
    /// write aren't watched.
    ///
    /// What it embeds, a directory its build script watches, and a file outside the packages'
    /// directories are watched.
    #[test]
    fn a_build_watches_what_its_dep_info_says_it_read() {
        let root = std::env::temp_dir().join(format!("gg-inputs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let game = "fn main() {\n    run();\n}\n\nfn run() {\n    \
                    show(include_str!(\"level.txt\"));\n}\n";
        let tested = "pub fn tick() {}\n\n#[cfg(test)]\nmod tests;\n";
        for (path, text) in [
            ("Cargo.toml", "[workspace]"),
            ("Cargo.lock", "version = 4"),
            ("rust-toolchain.toml", "[toolchain]"),
            ("game/Cargo.toml", "[package]"),
            ("game/src/main.rs", game),
            ("game/src/level.txt", "a level"),
            ("engine/Cargo.toml", "[package]"),
            ("engine/AGENTS.md", "How to work here."),
            ("engine/src/lib.rs", tested),
            ("engine/src/tests.rs", "#[test]\nfn ticks() {}\n"),
            ("engine/shaders/sprite.slang", "a shader"),
            ("target/debug/build/engine/out/sprite.spv", "SPIR-V"),
            ("target/debug/game", "built"),
        ] {
            write(path, text);
        }
        let files = ["Cargo.toml", "Cargo.lock", "game/Cargo.toml"];
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: vec![root.join("engine")],
            files: files.iter().map(|file| root.join(file)).collect(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut baseline = Baseline::new(&sources, None);
        let exe = root.join("target/debug/game");
        baseline.narrow(&sources, &exe, None);
        assert_eq!(baseline.inputs.as_ref().unwrap().from, None, "no dep-info");
        let listed = [
            "Cargo.lock",
            "Cargo.toml",
            "rust-toolchain.toml",
            "engine/Cargo.toml",
            "engine/shaders",
            "engine/src",
            "engine/src/lib.rs",
            "game/Cargo.toml",
            "game/src",
            "game/src/level.txt",
            "game/src/main.rs",
            "target/debug/build/engine/out/sprite.spv",
        ];
        let listed: Vec<PathBuf> = listed.iter().map(|path| root.join(path)).collect();
        fs::write(exe.with_extension("d"), rule(&exe, &listed)).expect("written");
        baseline.narrow(&sources, &exe, None);
        let inputs = baseline.inputs.clone().expect("inputs");
        assert_eq!(
            inputs.dirs,
            [root.join("engine/shaders")],
            "the digest's `src` left out"
        );
        assert!(
            !inputs
                .files
                .iter()
                .any(|file| file.starts_with(&sources.target))
        );

        let now = || {
            diff(
                &sources,
                &baseline,
                &sources.scan(Some(&inputs)),
                &Ran::new(),
            )
        };
        assert!(matches!(now(), Diff::Bodies(hashes, None, _, _) if hashes == baseline.modules));
        // Not read: docs, a module built only for tests, and what a build wrote. A walk of the
        // engine's directory would have rebuilt for the first two.
        write("engine/AGENTS.md", "How to work here, and why.");
        write("engine/src/tests.rs", "#[test]\nfn ticks_twice() {}\n");
        write("target/debug/build/engine/out/sprite.spv", "SPIR-V, again");
        assert!(matches!(now(), Diff::Bodies(hashes, None, _, _) if hashes == baseline.modules));
        // Read: each rebuilds, until undone.
        for (path, edited, was) in [
            ("game/src/level.txt", "a longer level", "a level"),
            (
                "rust-toolchain.toml",
                "[toolchain]\nchannel = \"1.99\"",
                "[toolchain]",
            ),
            ("engine/src/lib.rs", "pub fn tock() {}\n", tested),
            ("engine/shaders/sprite.slang", "another shader", "a shader"),
        ] {
            write(path, edited);
            let file = root.join(path);
            assert!(
                matches!(now(), Diff::Rebuild(at, why) if at == file && why == OUTSIDE),
                "{path}"
            );
            write(path, was);
            assert!(matches!(now(), Diff::Bodies(..)), "{path} undone");
        }
        // A file added to a directory a build script watches.
        write("engine/shaders/line.slang", "a line");
        let added = root.join("engine/shaders/line.slang");
        assert!(matches!(now(), Diff::Rebuild(at, _) if at == added));
        let _ = fs::remove_dir_all(&root);
    }

    /// A `src` that a build script watches by its own line is watched whole, as the script may
    /// generate code from any file there. The digest's line for each `src` isn't the script's own,
    /// and only each script's newest run counts.
    #[test]
    fn a_src_a_build_script_watches_itself_is_watched_whole() {
        let root = std::env::temp_dir().join(format!("gg-scripts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // The files keep the clock's times, which tell the scripts' runs apart.
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a directory")).expect("a directory");
            fs::write(path, text).expect("written");
        };
        let (game, engine) = (root.join("game"), root.join("engine"));
        let digest = |own: &str| {
            let mut lines = String::new();
            for dir in [&game, &engine] {
                let src = dir.join("src");
                lines += &format!("cargo::rerun-if-changed={}\n", src.display());
            }
            lines + own + "cargo::rustc-env=GG_SOURCE=0123456789abcdef\n"
        };
        let (older, newest) = (
            "target/debug/build/game-00000000000000aa/output",
            "target/debug/build/game-00000000000000cc/output",
        );
        for (path, text) in [
            ("Cargo.toml", "[workspace]"),
            ("Cargo.lock", "version = 4"),
            ("game/Cargo.toml", "[package]"),
            ("game/src/main.rs", "fn main() {}\n"),
            ("game/src/levels.ron", "[]"),
            ("engine/Cargo.toml", "[package]"),
            ("engine/src/lib.rs", "pub fn tick() {}\n"),
            ("engine/src/notes.txt", "notes"),
            ("target/debug/game", "built"),
            // An older run of the game's script, and the engine's, which watches no `src`.
            (older, &digest("")),
            (
                "target/debug/build/engine-00000000000000bb/output",
                "cargo:rerun-if-changed=build.rs\n",
            ),
            (newest, &digest("cargo::rerun-if-changed=src\n")),
        ] {
            write(path, text);
        }
        let file = fs::File::options().write(true).open(root.join(older));
        let before = SystemTime::now() - Duration::from_secs(60);
        (file.expect("there").set_modified(before)).expect("set");
        let scripts = vec![
            ("engine".to_owned(), engine.clone()),
            ("game".to_owned(), game.clone()),
        ];
        let build = root.join("target/debug/build");
        let own = watched_by_scripts(&build, &scripts);
        assert_eq!(own, [engine.join("build.rs"), game.join("src")].into());
        // The older run alone: the digest's lines only.
        fs::remove_file(root.join(newest)).expect("removed");
        let own = watched_by_scripts(&build, &scripts);
        assert_eq!(own, [engine.join("build.rs")].into());
        write(newest, &digest("cargo::rerun-if-changed=src\n"));

        let files = ["Cargo.toml", "Cargo.lock", "game/Cargo.toml"];
        let sources = Sources {
            modules: game.join("src"),
            game: game.clone(),
            tests: game.join("tests"),
            dirs: vec![engine.clone()],
            files: files.iter().map(|file| root.join(file)).collect(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts,
        };
        let mut baseline = Baseline::new(&sources, None);
        let exe = root.join("target/debug/game");
        let listed = [
            "engine/src",
            "engine/src/lib.rs",
            "game/src",
            "game/src/main.rs",
        ];
        let listed: Vec<PathBuf> = listed.iter().map(|path| root.join(path)).collect();
        fs::write(exe.with_extension("d"), rule(&exe, &listed)).expect("written");
        baseline.narrow(&sources, &exe, None);
        let inputs = baseline.inputs.clone().expect("inputs");
        assert_eq!(
            inputs.dirs,
            [game.join("src")],
            "the engine's is the digest's"
        );
        let now = || {
            diff(
                &sources,
                &baseline,
                &sources.scan(Some(&inputs)),
                &Ran::new(),
            )
        };
        assert!(matches!(now(), Diff::Bodies(..)));
        write("engine/src/notes.txt", "more notes");
        assert!(matches!(now(), Diff::Bodies(..)), "not watched");
        write("game/src/levels.ron", "[(name: \"one\")]");
        let levels = game.join("src/levels.ron");
        assert!(matches!(now(), Diff::Rebuild(at, _) if at == levels));
        let _ = fs::remove_dir_all(&root);
    }

    /// A file the build read that the scan before it missed is taken as built only if it wasn't
    /// saved since the build started, because rustc may have read it before the save.
    ///
    /// The engine's files stand for such files here, its directory left out of `dirs`. A rebuild
    /// also stamps what the build before it read, so a save as it runs rebuilds whatever time its
    /// stamp has.
    #[test]
    fn a_file_saved_as_the_build_ran_rebuilds() {
        let root = std::env::temp_dir().join(format!("gg-saved-building-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        for (path, text) in [
            ("game/Cargo.toml", "[package]"),
            ("game/Cargo.lock", "version = 4"),
            ("game/src/main.rs", "fn main() {}\n"),
            ("engine/Cargo.toml", "[package]"),
            ("engine/src/lib.rs", "pub fn tick() {}\n"),
            ("engine/src/draw.rs", "pub fn draw() {}\n"),
            ("game/target/debug/game", "built"),
        ] {
            write(path, text);
        }
        // The game's own workspace, the engine's directory unwatched before the build.
        let files = ["game/Cargo.toml", "game/Cargo.lock"];
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: files.iter().map(|file| root.join(file)).collect(),
            lock: root.join("game/Cargo.lock"),
            target: root.join("game/target"),
            scripts: Vec::new(),
        };
        let exe = root.join("game/target/debug/game");
        let listed = [
            "engine/src/draw.rs",
            "engine/src/lib.rs",
            "game/src/main.rs",
        ];
        let listed: Vec<PathBuf> = listed.iter().map(|path| root.join(path)).collect();
        fs::write(exe.with_extension("d"), rule(&exe, &listed)).expect("written");
        let draw = root.join("engine/src/draw.rs");
        let rebuilds =
            |diff: Diff| matches!(diff, Diff::Rebuild(at, why) if at == draw && why == OUTSIDE);
        // The build starts and rustc reads the engine. `draw.rs` is saved before the build ends.
        let mut built = Baseline::new(&sources, None);
        fs::write(&draw, "pub fn draw() {\n    line();\n}\n").expect("written");
        let file = fs::File::options().write(true).open(&draw).expect("opened");
        file.set_modified(SystemTime::now()).expect("stamped");
        built.narrow(&sources, &exe, None);
        let inputs = built.inputs.clone().expect("inputs");
        let now = |baseline: &Baseline| {
            diff(
                &sources,
                baseline,
                &sources.scan(Some(&inputs)),
                &Ran::new(),
            )
        };
        assert!(rebuilds(now(&built)), "saved as the build ran");
        // The rebuild that follows takes `draw.rs` as built. Saved again as that rebuild runs, it
        // rebuilds again, even stamped before the rebuild started.
        let mut rebuilt = Baseline::new(&sources, built.inputs.as_ref());
        rebuilt.narrow(&sources, &exe, None);
        assert!(matches!(now(&rebuilt), Diff::Bodies(..)), "built");
        let mut again = Baseline::new(&sources, rebuilt.inputs.as_ref());
        write("engine/src/draw.rs", "pub fn draw() {\n    circle();\n}\n");
        again.narrow(&sources, &exe, None);
        assert!(rebuilds(now(&again)), "saved as the rebuild ran");
        let _ = fs::remove_dir_all(&root);
    }

    /// A prior run's dep-info covers even a save with the same timestamp and length.
    #[test]
    fn a_runs_first_build_detects_a_mid_build_edit_to_an_embedded_file() {
        let root = std::env::temp_dir().join(format!("gg-embedded-input-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let main = root.join("src/main.rs");
        let level = root.join("first level.txt");
        let sources = Sources {
            modules: root.join("src"),
            game: root.clone(),
            tests: root.join("tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        write("src/main.rs", "fn main() { show(level!()); }");
        write("first level.txt", "one");
        let rustc = root.join("target/deps/game-abc.d");
        write(
            "target/deps/game-abc.d",
            &rule(
                &rustc,
                &[
                    PathBuf::from("src/main.rs"),
                    PathBuf::from("src/../first level.txt"),
                    PathBuf::from("target/build/game/out/generated.rs"),
                ],
            ),
        );
        let embedded = sources.embedded(&rustc).expect("the patch's inputs");
        assert_eq!(embedded, [level.clone()].into());
        let exe = root.join("target/triple/desktop-dev/gg-game");
        let deps = rule(&exe, &[main, level.clone()]);
        write("target/triple/desktop-dev/gg-game.d", &deps);
        // A newer build of a different game in the same target directory.
        write(
            "target/debug/gg-game.d",
            &rule(&exe, &[root.join("another/src/main.rs")]),
        );
        let read = Inputs::previous(&sources, "gg-game", false).expect("a matching build");
        assert_eq!(read.from, Some(exe.with_extension("d")));
        let mut built = Baseline::new(&sources, Some(&read));
        let (at, _) = built.files[&level].stamp.expect("stamped");
        write("first level.txt", "two");
        let file = fs::File::options()
            .write(true)
            .open(&level)
            .expect("opened");
        file.set_modified(at).expect("stamped");
        let now = |baseline: &Baseline| {
            diff(
                &sources,
                baseline,
                &sources.scan(baseline.inputs.as_ref()),
                &Ran::new(),
            )
        };
        built.narrow(&sources, &exe, Some(embedded.clone()));
        assert!(matches!(now(&built), Diff::Rebuild(at, _) if at == level));
        let mut rebuilt = Baseline::new(&sources, built.inputs.as_ref());
        rebuilt.narrow(&sources, &exe, Some(embedded.clone()));
        assert!(matches!(now(&rebuilt), Diff::Bodies(..)));
        // A file no earlier build named has no reliable timestamp to compare with.
        let mut cold = Baseline::new(&sources, None);
        cold.narrow(&sources, &exe, Some(embedded));
        assert!(matches!(now(&cold), Diff::Rebuild(at, _) if at == level));
        // Even a first build without rustc's own dep-info stamps a literal inside another macro.
        write(
            "src/main.rs",
            r#"fn main() { print!("{}", include_str!("../first level.txt")); }"#,
        );
        let mut plain = Baseline::new(&sources, None);
        plain.narrow(&sources, &exe, None);
        assert!(matches!(now(&plain), Diff::Bodies(..)));
        write("first level.txt", "new");
        assert!(matches!(now(&plain), Diff::Rebuild(at, _) if at == level));
        // A large file gets a cheap poll. A build still checks all its bytes when even
        // the file's change time is too coarse to tell two writes apart.
        let size = usize::try_from(POLL_BYTES).unwrap();
        write("first level.txt", &"a".repeat(size));
        let scan = || sources.scan(plain.inputs.as_ref())[&level];
        assert!(matches!(scan(), Some((_, Check::Content(_)))));
        write("first level.txt", &"b".repeat(size + 1));
        assert!(matches!(scan(), Some((_, Check::Large { .. }))));
        let mut large = Baseline::new(&sources, plain.inputs.as_ref());
        write("first level.txt", &"c".repeat(size + 1));
        large.files.get_mut(&level).unwrap().stamp = scan();
        large.narrow(&sources, &exe, None);
        assert!(matches!(now(&large), Diff::Rebuild(at, _) if at == level));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plain_rebuild_invalidates_only_the_games_cargo_markers() {
        let root = std::env::temp_dir().join(format!("gg-game-markers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let markers = root.join(".fingerprint");
        let game = "my-game-1234567890abcdef";
        let write = writer(&markers);
        for file in ["bin-game", "lib-my_game", "bin-game.json", "test-bin-game"] {
            write(&format!("{game}/{file}"), "marker");
        }
        let other = "other-my-game-1234567890abcdef/bin-game";
        write(other, "marker");
        invalidate_game(&root.join("game"), "my-game").expect("refreshed");
        assert!(markers.join(other).exists());
        for file in ["bin-game", "lib-my_game", "bin-game.json", "test-bin-game"] {
            let kept = file.ends_with(".json") || file.starts_with("test-");
            assert_eq!(markers.join(game).join(file).exists(), kept, "{file}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edits_inside_function_bodies_of_the_games_modules_patch_and_other_changes_rebuild() {
        let root = std::env::temp_dir().join(format!("gg-sources-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let game = "fn main() {\n    title();\n}\n\nfn title() {\n    show(1);\n}\n\n\
                    fn run(_: u32) {\n    step(1);\n}\n\nimpl Layer for Game {\n    fn load(&mut \
                    self) {\n        paint(1);\n    }\n\n    fn attach(&mut self) {\n        \
                    spawn(1);\n    }\n}\n\nimpl Ticker for Play {\n    fn tick(&mut self) {\n        \
                    run(2);\n    }\n}\n";
        write("Cargo.toml", "[workspace]");
        write("Cargo.lock", "version = 4");
        write("game/Cargo.toml", "[package]");
        write("game/src/main.rs", game);
        write("game/src/tests/helper.rs", "fn help() {}\n");
        write("game/assets/logo.png", "a logo");
        write("engine/Cargo.toml", "[package]");
        write("engine/src/lib.rs", "pub fn tick() {}\n");
        write("engine/tests/ticks.rs", "#[test]\nfn ticks() {}\n");
        let files = ["Cargo.toml", "Cargo.lock", "game/Cargo.toml"];
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: vec![root.join("engine")],
            files: files.iter().map(|file| root.join(file)).collect(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let baseline = Baseline::new(&sources, None);
        let (main, lib) = (
            root.join("game/src/main.rs"),
            root.join("engine/src/lib.rs"),
        );
        // Under `src`, a directory a package's root leaves unbuilt still holds modules.
        assert!(
            baseline
                .modules
                .contains_key(&root.join("game/src/tests/helper.rs"))
        );
        let now = || diff(&sources, &baseline, &sources.scan(None), &Ran::new());
        // Not watched: assets, a package's tests, an editor's lock and backup.
        write("game/assets/logo.png", "another logo");
        write("engine/tests/ticks.rs", "#[test]\nfn ticks_twice() {}\n");
        write("game/src/.#main.rs", "user@host.1234");
        write("engine/src/lib.rs~", "pub fn tick() {}\n");
        let Diff::Bodies(hashes, None, prints, _) = now() else {
            panic!("bodies");
        };
        assert_eq!(hashes, baseline.modules);
        assert!(prints.is_some() && prints == baseline.prints);
        // An edit in a function body the running game reaches.
        write("game/src/main.rs", &game.replace("step(1)", "step(22)"));
        let Diff::Bodies(hashes, None, Some(_), _) = now() else {
            panic!("bodies");
        };
        assert_ne!(hashes[&main], baseline.modules[&main]);
        // Once a patch carried it, an edit of only tests and doc comments keeps the patch's hash,
        // and an edit in a body doesn't.
        let Diff::Bodies(patched, None, _, texts) = now() else {
            panic!("bodies");
        };
        let ran = ran_after(std::slice::from_ref(&main), &patched, &texts);
        assert!(ran.contains_key(&main));
        let since = || diff(&sources, &baseline, &sources.scan(None), &ran);
        let stepped = game.replace("step(1)", "step(22)");
        let tested = format!("{stepped}\n/// A probe.\n#[cfg(test)]\nfn probe() {{}}\n");
        write("game/src/main.rs", &tested);
        let Diff::Bodies(hashes, None, _, _) = since() else {
            panic!("bodies");
        };
        assert_eq!(hashes[&main], patched[&main]);
        assert_ne!(hashes[&main], baseline.modules[&main]);
        write("game/src/main.rs", &game.replace("step(1)", "step(333)"));
        let Diff::Bodies(hashes, None, _, _) = since() else {
            panic!("bodies");
        };
        assert_ne!(hashes[&main], patched[&main]);
        // An edit in a layer's `attach`, which only a start afresh runs, is told of against the
        // world.
        let attached = game.replace("step(1)", "step(22)");
        write(
            "game/src/main.rs",
            &attached.replace("spawn(1)", "spawn(333)"),
        );
        let Diff::Bodies(_, None, Some(prints), _) = now() else {
            panic!("bodies");
        };
        let world = baseline.prints.as_ref().expect("prints");
        let told = prints.attached(world, &mut BTreeMap::new());
        let told: Vec<&str> = told.iter().map(|code| code.name.as_str()).collect();
        assert_eq!(told, ["<Game as Layer>::attach"]);
        // Text that doesn't parse.
        write("game/src/main.rs", &game.replace("step(1)", "step(1"));
        assert!(matches!(now(), Diff::Bodies(_, Some(file), _, _) if file == main));
        // A change outside the game's crate outweighs it, until undone.
        write("engine/src/lib.rs", "pub fn tick() {}\npub fn tock() {}\n");
        assert!(matches!(now(), Diff::Rebuild(file, why) if file == lib && why == OUTSIDE));
        write("engine/src/lib.rs", "pub fn tick() {}\n");
        assert!(matches!(now(), Diff::Bodies(..)));
        // A function re-signed patches. An edit outside function bodies, a module added, or an
        // edit in code only the game's start reaches restarts the game in place.
        write("game/src/main.rs", &game.replace("u32", "u128"));
        assert!(matches!(now(), Diff::Bodies(_, None, _, _)));
        write("game/src/main.rs", &game.replace("paint(1)", "paint(4444)"));
        let starts = "an edit to code that runs as the game starts, as a patch comes after";
        assert!(matches!(now(), Diff::Restart(file, why, ..) if file == main && why == starts));
        write(
            "game/src/main.rs",
            &game.replace("fn run(", "struct Ship;\n\nfn run("),
        );
        let outside = "an edit outside function bodies";
        let Diff::Restart(file, why, hashes, None, Some(_), texts) = now() else {
            panic!("a restart");
        };
        assert_eq!((file, why.as_str()), (main.clone(), outside));
        assert_ne!(hashes[&main], baseline.modules[&main]);
        assert!(texts[&main].contains("struct Ship;"));
        // An edit in code only `main` reaches rebuilds, naming the function. It rebuilds even if
        // other things changed, because a restart in place doesn't run that code again.
        write("game/src/main.rs", &game.replace("show(1)", "show(55555)"));
        let main_only = "an edit changing `title`, which `main` calls as the game's process starts";
        assert!(matches!(now(), Diff::Rebuild(file, why) if file == main && why == main_only));
        let ship = game.replace("fn run(", "struct Ship;\n\nfn run(");
        write("game/src/main.rs", &ship.replace("show(1)", "show(666666)"));
        assert!(
            matches!(now(), Diff::Rebuild(_, why) if why == main_only),
            "first"
        );
        // A module's file saved before its `mod` line is no change. The line restarts the game.
        write("game/src/main.rs", game);
        write("game/src/extra.rs", "pub fn more() {}\n");
        let extra = root.join("game/src/extra.rs");
        let Diff::Bodies(hashes, None, _, texts) = now() else {
            panic!("bodies");
        };
        assert!(changed(&baseline.modules, &hashes).is_empty());
        assert!(!texts.contains_key(&extra));
        write("game/src/main.rs", &format!("mod extra;\n\n{game}"));
        let added = "a module added or removed";
        let Diff::Restart(_, why, hashes, ..) = now() else {
            panic!("a restart");
        };
        assert_eq!(why, added);
        assert!(hashes.contains_key(&extra));
        let _ = fs::remove_dir_all(&root);
    }

    /// A cached pointer can still call the old function. A restart gives the ticker a new cache.
    #[test]
    fn a_cached_function_changes_by_restart_and_a_direct_call_by_patch() {
        let root = std::env::temp_dir().join(format!("gg-callback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let path = "game/src/main.rs";
        let game = r#"
struct Play { pace: Option<fn(f32) -> f32> }
fn pace(v: f32) -> f32 { v * 2.0 }
impl Ticker for Play {
    fn tick(&mut self) {
        let _ = self.pace.get_or_insert(pace)(1.0);
    }
}
"#;
        let edited = |game: &str| {
            write(path, game);
            let base = Baseline::new(&sources, None);
            write(path, &game.replace("2.0", "3.25"));
            diff(&sources, &base, &sources.scan(None), &Ran::new())
        };
        let Diff::Restart(file, why, ..) = edited(game) else {
            panic!("a cached pointer needs a restart");
        };
        assert_eq!(file, root.join(path));
        assert!(
            why.contains("`pace`") && why.contains("function pointer"),
            "{why}"
        );
        let direct = game.replace("self.pace.get_or_insert(pace)", "pace");
        assert!(matches!(edited(&direct), Diff::Bodies(..)));
        let hidden = direct.replace("v * 2.0", "(|| v * 2.0)()");
        assert!(matches!(edited(&hidden), Diff::Restart(_, why, ..) if why.contains("layout")));
        let _ = fs::remove_dir_all(&root);
    }

    /// A module's file counts as declared by `mod` and its name, raw or not, or by its file's name.
    ///
    /// A name that merely starts the same doesn't count.
    #[test]
    fn a_module_is_declared_by_its_mod_line_or_its_file_name() {
        let src = Path::new("/game/src");
        let texts = |text: &str| vec![text.to_owned()];
        let wasps = src.join("wasps.rs");
        assert!(declared(&wasps, src, &texts("mod wasps;")));
        assert!(declared(
            &wasps,
            src,
            &texts("pub(crate) mod\n    r#wasps ;")
        ));
        assert!(declared(
            &wasps,
            src,
            &texts("#[path = \"enemy/wasps.rs\"]\nmod enemy;")
        ));
        assert!(!declared(
            &wasps,
            src,
            &texts("mod wasps_old; // model wasps")
        ));
        assert!(!declared(&wasps, src, &texts("fn main() {}")));
        let nested = src.join("enemies/mod.rs");
        assert!(declared(&nested, src, &texts("mod enemies {}")));
        assert!(!declared(&nested, src, &texts("mod wasps;")));
        assert!(declared(&src.join("main.rs"), src, &[]));
        assert!(declared(&src.join("bin/tool.rs"), src, &[]));
    }

    /// After a restart in place, edits are compared with the sources it built.
    ///
    /// An edit inside a function body patches, because the process lays out each type as those
    /// sources do. A new process runs the build's layouts again. Against those layouts, the same
    /// sources restart it in place.
    #[test]
    fn edits_after_a_restart_in_place_are_compared_with_what_it_built() {
        let root = std::env::temp_dir().join(format!("gg-layout-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let game = "fn main() {}\n\nstruct Play {\n    lives: u32,\n}\n\nimpl Ticker for Play {\n    \
                    fn tick(&mut self) {\n        step(1);\n    }\n}\n";
        write("Cargo.toml", "[workspace]");
        write("Cargo.lock", "version = 4");
        write("game/src/main.rs", game);
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: vec![root.join("Cargo.toml"), root.join("Cargo.lock")],
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let baseline = Baseline::new(&sources, None);
        let main = root.join("game/src/main.rs");
        let fielded = game.replace("lives: u32,", "lives: u32,\n    score: u32,");
        let fielded = format!("mod extra;\n\n{fielded}");
        write("game/src/main.rs", &fielded);
        write("game/src/extra.rs", "pub fn more() {}\n");
        let stamps = sources.scan(None);
        let Diff::Restart(_, _, hashes, None, prints, texts) =
            diff(&sources, &baseline, &stamps, &Ran::new())
        else {
            panic!("a restart");
        };
        let layout = baseline.restarted(&sources, &stamps, &texts, prints);
        assert_eq!(layout.modules, hashes);
        // The sources as the restart left them call for nothing. A body edited since patches.
        let since = |layout: &Baseline| diff(&sources, layout, &sources.scan(None), &Ran::new());
        let Diff::Bodies(same, None, Some(_), _) = since(&layout) else {
            panic!("bodies");
        };
        assert_eq!(same, layout.modules);
        write("game/src/main.rs", &fielded.replace("step(1)", "step(22)"));
        let Diff::Bodies(edited, None, Some(_), _) = since(&layout) else {
            panic!("bodies");
        };
        assert_eq!(
            changed(&layout.modules, &edited),
            std::slice::from_ref(&main)
        );
        // Against the build, which a new process runs, the same sources restart it again.
        assert!(matches!(since(&baseline), Diff::Restart(..)));
        // Removing a module the restart added restarts it.
        fs::remove_file(root.join("game/src/extra.rs")).expect("removed");
        let Diff::Restart(_, why, hashes, ..) = since(&layout) else {
            panic!("a restart");
        };
        assert_eq!(why, "a module added or removed");
        let extra = root.join("game/src/extra.rs");
        assert_eq!(changed(&layout.modules, &hashes), [extra, main]);
        let _ = fs::remove_dir_all(&root);
    }

    /// Once a restart in place added a layer type the build lacks, a body edit patches where gg's
    /// own patches map the restart's functions.
    ///
    /// Under dx's patches, the edit restarts in place again. With no new layer, or no edit, the
    /// diff stays.
    #[test]
    fn a_new_layer_takes_patches_only_where_they_map_the_restarts_functions() {
        let main = PathBuf::from("/g/src/main.rs");
        let applied = Hashes::from([(main.clone(), 1)]);
        let edited = || Diff::Bodies(Hashes::from([(main.clone(), 2)]), None, None, Texts::new());
        let new = [(main.clone(), "Hatchery".to_owned())];
        let Diff::Restart(file, why, ..) = past_new_layers(edited(), &new, &applied, false) else {
            panic!("a restart under dx");
        };
        assert_eq!(file, main);
        assert!(why.contains("`Hatchery`"), "{why}");
        let mapped = past_new_layers(edited(), &new, &applied, true);
        assert!(matches!(mapped, Diff::Bodies(..)), "gg's own patches");
        let plain = past_new_layers(edited(), &[], &applied, false);
        assert!(matches!(plain, Diff::Bodies(..)), "no new layer");
        let same = Diff::Bodies(applied.clone(), None, None, Texts::new());
        let same = past_new_layers(same, &new, &applied, false);
        assert!(matches!(same, Diff::Bodies(..)), "no edit");
    }

    /// An edit to a constant patches where only other modules' function bodies use it.
    ///
    /// One such body is a layer's `attach`, and the edit tells of it. A use in a type restarts the
    /// game in place. A use in a function only `main` reaches rebuilds. Each names the constant's
    /// module.
    #[test]
    fn edits_to_constants_patch_where_function_bodies_alone_use_them() {
        let root = std::env::temp_dir().join(format!("gg-consts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let consts = "pub const SPEED: f32 = 2.0;\npub const LANES: usize = 3;\n\
                      pub const START: f32 = 1.0;\npub const NAME: &str = \"Road\";\n";
        let game = "mod consts;\n\nuse consts::*;\n\nstruct Road([f32; LANES]);\n\n\
                    fn main() {\n    show();\n}\n\nfn show() {\n    println!(\"{NAME}\");\n}\n\n\
                    fn steer(x: &mut f32) {\n    *x += SPEED;\n}\n\n\
                    impl Layer for Game {\n    fn attach(&mut self) {\n        spawn(START);\n    \
                    }\n}\n";
        write("Cargo.toml", "[workspace]");
        write("Cargo.lock", "version = 4");
        write("game/Cargo.toml", "[package]");
        write("game/src/main.rs", game);
        write("game/src/consts.rs", consts);
        let files = ["Cargo.toml", "Cargo.lock", "game/Cargo.toml"];
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: files.iter().map(|file| root.join(file)).collect(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let baseline = Baseline::new(&sources, None);
        let path = root.join("game/src/consts.rs");
        let now = || diff(&sources, &baseline, &sources.scan(None), &Ran::new());
        // An edit that keeps the file's length is seen by its time.
        write("game/src/consts.rs", &consts.replace("2.0", "4.5"));
        let Diff::Bodies(hashes, None, Some(_), _) = now() else {
            panic!("bodies");
        };
        assert_ne!(hashes[&path], baseline.modules[&path]);
        write("game/src/consts.rs", &consts.replace("2.0", "3.75"));
        let Diff::Bodies(hashes, None, Some(_), _) = now() else {
            panic!("bodies");
        };
        assert_ne!(hashes[&path], baseline.modules[&path]);
        // A constant `attach` uses, told of against the world.
        write("game/src/consts.rs", &consts.replace("1.0", "-1.5"));
        let Diff::Bodies(_, None, Some(prints), _) = now() else {
            panic!("bodies");
        };
        let world = baseline.prints.as_ref().expect("prints");
        let told = prints.attached(world, &mut BTreeMap::new());
        let told: Vec<&str> = told.iter().map(|code| code.name.as_str()).collect();
        assert_eq!(told, ["<Game as Layer>::attach"]);
        // A constant used in a format string by a function only `main` reaches. It's named with
        // the constant's module, because the function's module is unedited.
        write("game/src/consts.rs", &consts.replace("Road", "Long road"));
        let starts = "an edit changing `show`, which `main` calls as the game's process starts";
        assert!(matches!(now(), Diff::Rebuild(file, why) if file == path && why == starts));
        // A constant a type uses, which a restart in place carries.
        write("game/src/consts.rs", &consts.replace("3;", "12;"));
        let typed = classify::IN_A_TYPE;
        assert!(matches!(now(), Diff::Restart(file, why, ..) if file == path && why == typed));
        let _ = fs::remove_dir_all(&root);
    }

    /// What the game's binary doesn't hold, test code, changes nothing.
    ///
    /// Test code is the module's `mod tests {}` and the files declared apart under `#[cfg(test)]`,
    /// including a file of such a file.
    #[test]
    fn edits_to_test_code_change_nothing() {
        let root = std::env::temp_dir().join(format!("gg-tested-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let game = "mod ship;\n\n#[cfg(test)]\nmod tests;\n\nfn main() {\n    run(1);\n}\n\n\
                    fn run(_: u32) {}\n\n#[cfg(test)]\nmod checks {\n    fn one() {}\n}\n";
        write("Cargo.toml", "[workspace]");
        write("Cargo.lock", "version = 4");
        write("game/Cargo.toml", "[package]");
        write("game/src/main.rs", game);
        write("game/src/ship.rs", "pub fn sail() {}\n");
        write("game/src/tests.rs", "mod deep;\n\nfn test() {}\n");
        write("game/src/tests/deep.rs", "fn deeper() {}\n");
        let files = ["Cargo.toml", "Cargo.lock", "game/Cargo.toml"];
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: files.iter().map(|file| root.join(file)).collect(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let baseline = Baseline::new(&sources, None);
        let now = || diff(&sources, &baseline, &sources.scan(None), &Ran::new());
        let unchanged = |diff: Diff| {
            let Diff::Bodies(hashes, None, _, _) = diff else {
                return false;
            };
            hashes == baseline.modules
        };
        write(
            "game/src/main.rs",
            &game.replace("fn one() {}", "fn one() { two(); }"),
        );
        assert!(unchanged(now()), "an inline module of tests");
        write("game/src/main.rs", game);
        write("game/src/tests.rs", "mod deep;\n\nfn test() { help(); }\n");
        assert!(unchanged(now()), "a file declared under cfg(test)");
        write("game/src/tests/deep.rs", "struct Deeper;\n");
        assert!(
            unchanged(now()),
            "a file of a file declared under cfg(test)"
        );
        // A module the game builds is its own.
        write("game/src/ship.rs", "pub fn sail() { go(); }\n");
        let Diff::Bodies(hashes, None, _, _) = now() else {
            panic!("bodies");
        };
        let ship = root.join("game/src/ship.rs");
        assert_ne!(hashes[&ship], baseline.modules[&ship]);
        write("game/src/ship.rs", "pub struct Sail;\n\npub fn sail() {}\n");
        assert!(matches!(now(), Diff::Restart(file, ..) if file == ship));
        let _ = fs::remove_dir_all(&root);
    }

    /// A watcher reports a change only once it has settled.
    #[test]
    fn a_watcher_tells_a_change_once_it_has_settled() {
        let root = std::env::temp_dir().join(format!("gg-watcher-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let main = root.join("game/src/main.rs");
        fs::write(&main, "fn main() {}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let start = Instant::now();
        let mut watcher = Watcher {
            seen: sources.scan(None),
            sources,
            previous: None,
            since: start,
            changed: false,
        };
        let unchanged = watcher.changed(start + QUIET * 2);
        fs::write(&main, "fn main() { run(); }\n").expect("written");
        let at = start + QUIET * 3;
        let saving = watcher.changed(at);
        let settling = watcher.settling();
        let saved = watcher.changed(at + QUIET);
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            [unchanged, saving, settling, saved],
            [false, false, true, true]
        );
    }

    /// The clock can stay put across several saves, even a save that undoes a patch.
    #[test]
    fn a_run_sees_same_length_saves_with_the_same_time() {
        let root = std::env::temp_dir().join(format!("gg-coarse-clock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = writer(&root);
        let main = root.join("src/main.rs");
        let level = root.join("level.txt");
        let game = r#"fn main() { show(include_str!("../level.txt")); }
fn run() { step(1); }"#;
        write("src/main.rs", game);
        write("level.txt", "one");
        let sources = Sources {
            modules: root.join("src"),
            game: root.clone(),
            tests: root.join("tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        patches
            .baseline
            .narrow(&patches.sources, &patches.fat.exe, None);
        patches.seen = Arc::new(patches.baseline.stamps());
        patches.remember();
        let mut now = Instant::now();
        patches.tend(&[], now);
        let initial = patches.seen.clone();
        let mut save = |path: &Path, text: &str| {
            let metadata = fs::metadata(path).expect("a file");
            let old = patches.saved_at(path);
            assert_eq!(metadata.len(), text.len() as u64);
            fs::write(path, text).expect("written");
            fs::File::options()
                .write(true)
                .open(path)
                .expect("opened")
                .set_modified(metadata.modified().expect("time"))
                .expect("stamped");
            now += REST;
            patches.tend(&[], now);
            assert_eq!(
                patches.saved_at(path),
                old,
                "a patch still uses its own times"
            );
            let observed = patches.observed[path];
            assert!(observed > metadata.modified().expect("the old timestamp"));
            patches.remember();
            assert_eq!(patches.saved_at(path), Some(observed));
            assert_eq!(patches.newest_save(), Some(observed));
            let scanned = patches.sources.scan(patches.baseline.inputs.as_ref());
            assert_eq!(scanned, *patches.seen, "the patch checks the same inputs");
            diff(&patches.sources, &patches.baseline, &scanned, &Ran::new())
        };
        for step in [2, 3, 1] {
            let Diff::Bodies(hashes, None, _, _) =
                save(&main, &game.replace("step(1)", &format!("step({step})")))
            else {
                panic!("a body edit");
            };
            assert_eq!(hashes[&main] == hash_of(game.as_bytes()), step == 1);
        }
        assert!(matches!(save(&level, "two"), Diff::Rebuild(path, _) if path == level));
        assert_ne!(patches.seen, initial);
        let _ = fs::remove_dir_all(&root);
    }

    /// The patches of a game cargo builds, in `root`, whose process 7 runs the build of `sources`
    /// as they are. It builds where cargo can't run, so a rebuild fails at once.
    fn cargo_patches(root: &Path, sources: Sources) -> Patches {
        let baseline = Baseline::new(&sources, None);
        let seen = Arc::new(baseline.stamps());
        Patches {
            builder: Builder::Cargo {
                package: "game".to_owned(),
                release: false,
                dir: Some(root.join("nowhere")),
            },
            sources,
            fat: Fat::unpatchable(root.join("gg-game")),
            rebuilt: None,
            stale: false,
            started: true,
            processes: vec![7],
            applied: baseline.modules.clone(),
            ran: Ran::new(),
            fresh: false,
            looked: seen.clone(),
            seen,
            since: Instant::now(),
            observed: BTreeMap::new(),
            looked_times: BTreeMap::new(),
            modules: Stamps::new(),
            tested: Stamps::new(),
            test_hash: None,
            test_code: None,
            rested: None,
            job: None,
            libs: Vec::new(),
            failed: None,
            reload: None,
            reloads: Vec::new(),
            asked: None,
            answered: None,
            world: None,
            told: BTreeMap::new(),
            baseline,
            layout: None,
            restarts: BTreeMap::new(),
            snapshots: Vec::new(),
            taken: Vec::new(),
            saved: None,
            held: false,
            holding: false,
        }
    }

    /// A full set of libraries costs the next edit a rebuild. Both peers keep their libraries
    /// through a failed rebuild and release them together when the new processes start.
    #[test]
    fn a_long_run_rebuilds_for_the_next_patch_or_restart_and_releases_the_old_libraries() {
        let root = std::env::temp_dir().join(format!("gg-long-run-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let package = Package {
            bin: "game".into(),
            manifest: root.join("Cargo.toml"),
            version: "0.1.0".into(),
            licensed: false,
            modules: root.join("src"),
            build_script: None,
            library: false,
            deps: Vec::new(),
            scripts: Vec::new(),
            subsecond: None,
            engine: None,
            root: root.clone(),
            target: root.join("target"),
        };
        fs::create_dir_all(&package.modules).expect("a directory");
        // The rebuild fails opening the lock, before it could invoke a build tool.
        fs::write(&package.target, "").expect("block the build");
        let main = package.modules.join("main.rs");
        let (mut session, given) = run::faking(None, true);
        let (refusal, _) = run::faking(None, false);
        session.aslr_reference = 26064;
        session.hot = true;
        let peers = |waiting| {
            [7, 8].map(|pid| Process {
                pid,
                session: Some(&session),
                waiting: if pid == 8 { waiting } else { None },
            })
        };
        for (edit, blocked) in [
            ("fn tick() { step(); }", "dialog"),
            ("struct Field;\nfn tick() {}", MINIMIZED),
        ] {
            fs::write(&main, "fn main() {}\nfn tick() {}\n").expect("written");
            let mut patches = cargo_patches(&root, Sources::new(&package));
            patches.builder = Builder::Dx(Dx::new("game", &package));
            patches.restart_into(vec![root.join("a.snapshot"), root.join("b.snapshot")]);
            // One slot left can't fit both peers.
            patches.libs = (1..MAX_LIBS)
                .map(|i| root.join(format!("{i}.dll")))
                .collect();
            let kept = ["1.dll", "1.pdb", "1.lib", "1.exp", "2.dll"].map(|file| root.join(file));
            for file in &kept {
                fs::write(file, "").expect("written");
            }
            let now = Instant::now();
            patches.tend(&peers(None), now);
            patches.tend(&peers(None), now + QUIET);
            assert!(patches.job.is_none(), "no edit");
            fs::write(&main, format!("fn main() {{}}\n{edit}\n")).expect("written");
            patches.tend(&peers(Some(blocked)), now + QUIET * 2);
            patches.tend(&peers(Some(blocked)), now + QUIET * 3);
            assert!(patches.held && patches.job.is_none(), "wait for both peers");
            patches.tend(&peers(None), now + QUIET * 4);
            let state = patches.state(&peers(None));
            assert_eq!(state.phase, "rebuilding", "{edit}");
            assert!(state.why.unwrap().contains("patch libraries"));
            assert!(!patches.land(&[]));
            assert!(patches.stale && kept.iter().all(|file| file.exists()));
            for ready in [false, true] {
                let built = Built {
                    fat: patches.fat.clone(),
                    baseline: patches.baseline.clone(),
                    elapsed: Duration::from_millis(12),
                    backups: Vec::new(),
                };
                patches.job = Some(Job::Rebuild {
                    why: "free libraries".to_owned(),
                    asked: None,
                    thread: thread::spawn(move || Ok(built)),
                });
                let mut games = peers(None);
                if !ready {
                    games[1].session = Some(&refusal);
                }
                assert!(!patches.land(&peers(Some("menu"))));
                assert!(!patches.land(&games), "first ask for snapshots");
                assert!(!patches.land(&peers(Some("breakpoint"))));
                assert_eq!(patches.land(&games), ready, "both peers must snapshot");
                assert_eq!(patches.rebuilt.is_some(), ready);
                assert_eq!(patches.taken().len(), if ready { 2 } else { 0 });
                assert!(kept.iter().all(|file| file.exists()));
            }
            assert!(!patches.afresh());
            assert_eq!(patches.reload.as_ref().unwrap()["build_ms"], 12);
            assert!(patches.starting(false));
            assert!(patches.libs.is_empty() && kept.iter().all(|file| !file.exists()));
            assert!(package.target.is_file(), "leave other outputs alone");
        }
        assert!(given.lock().expect("asked").iter().all(|(method, params)| {
            method != "quit" && (method != "snapshot" || params["quit"] != true)
        }));
        let _ = fs::remove_dir_all(&root);
    }

    /// Each turn scans the game's modules, and the other files watched every [`REST`].
    ///
    /// A module's save is seen at once, and a manifest's within that time. `saved_ms` counts from
    /// the newest save of an outcome's files, as the look stamped them.
    #[test]
    fn modules_are_scanned_each_turn_and_the_rest_less_often() {
        let root = std::env::temp_dir().join(format!("gg-turns-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let (main, manifest) = (root.join("game/src/main.rs"), root.join("game/Cargo.toml"));
        fs::write(&main, "fn main() {}\n").expect("written");
        fs::write(&manifest, "[package]\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: vec![manifest.clone()],
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let keys = |stamps: Stamps| stamps.into_keys().collect::<Vec<_>>();
        assert_eq!(keys(sources.scan_modules()), std::slice::from_ref(&main));
        assert_eq!(
            keys(sources.scan_rest(None)),
            std::slice::from_ref(&manifest)
        );
        assert_eq!(keys(sources.scan(None)), [manifest.clone(), main.clone()]);
        let mut patches = cargo_patches(&root, sources);
        patches.seen = Arc::new(patches.sources.scan(None));
        patches.looked = patches.seen.clone();
        let start = Instant::now();
        // Each turn's change is too fresh to look at, so only the stamps move.
        patches.tend(&[], start);
        let was = patches.seen.clone();
        fs::write(&main, "fn main() { run(); }\n").expect("written");
        fs::write(&manifest, "[package]\nname = \"game\"\n").expect("written");
        patches.tend(&[], start + REST / 4);
        let module_seen = patches.seen[&main] != was[&main];
        let manifest_early = patches.seen[&manifest] != was[&manifest];
        patches.tend(&[], start + REST);
        let manifest_seen = patches.seen[&manifest] != was[&manifest];
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            [module_seen, manifest_early, manifest_seen],
            [true, false, true]
        );
        assert!(patches.job.is_none());
        let ago = Duration::from_millis(1500);
        Arc::make_mut(&mut patches.looked).insert(
            main.clone(),
            Some((SystemTime::now() - ago, Check::Length(1))),
        );
        let saved = patches.saved_ms(&[main, root.join("game/src/gone.rs")]);
        assert!(
            saved.is_some_and(|ms| (1500..11_500).contains(&ms)),
            "{saved:?}"
        );
        assert_eq!(patches.saved_ms(&[root.join("game/src/gone.rs")]), None);
    }

    /// A turn looked at the sources when the turn that last scanned them all started, rounded down
    /// to the ms.
    ///
    /// A turn that didn't scan the files outside the game's modules may miss a save to one just
    /// before a `gg wait`, so the wait can't take that turn's own start.
    #[test]
    fn a_turn_looked_at_the_sources_as_they_were_last_all_scanned() {
        let root = std::env::temp_dir().join(format!("gg-scanned-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        fs::write(root.join("game/src/main.rs"), "fn main() {}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        let start = Instant::now();
        let mut scanned = |after: Duration, turn: u64| {
            patches.tend(&[], start + after);
            patches.scanned_ms(start + after, turn)
        };
        let ms = Duration::from_millis;
        let turns = [
            scanned(Duration::ZERO, 1_000),
            scanned(ms(25), 1_025),
            scanned(Duration::from_micros(50_500), 1_050),
            scanned(REST, 1_100),
        ];
        let _ = fs::remove_dir_all(&root);
        assert_eq!(turns, [1_000, 1_000, 999, 1_100]);
    }

    /// Lockstep peers restarted in place each take their own snapshot as their peer's newest.
    ///
    /// gg's own patches map each peer's restart as that process loaded it. The run lists the
    /// restart once, taking as long as the slower peer's restart took.
    #[test]
    fn peers_restarted_in_place_take_their_own_snapshots_and_maps() {
        let root = std::env::temp_dir().join(format!("gg-peers-restarted-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let main = root.join("game/src/main.rs");
        fs::write(&main, "fn main() {}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        patches.processes = vec![7, 8];
        let snapshots = [root.join("host.snapshot"), root.join("joiner.snapshot")];
        patches.restart_into(snapshots.to_vec());
        let since = SystemTime::now() - Duration::from_secs(5);
        for path in &snapshots {
            fs::write(path, "gg-snapshot 1\nticks 40\nrow 1\nend\n").expect("written");
        }
        let restart = Restarting {
            file: main.clone(),
            why: "a field added".to_owned(),
            layout: patches.baseline.clone(),
            since,
        };
        let files = [main.clone()];
        let mut told = None;
        for (pid, lib, loaded, ms) in [(7, "host.dylib", 16, 100), (8, "joiner.dylib", 32, 300)] {
            let stages = gg_api::Restarted {
                snapshot_ms: 1,
                teardown_ms: 1,
                apply_ms: 1,
                build_ms: 1,
                restore_ms: 1,
                loaded: Some(loaded),
            };
            let patched = Patched {
                ticks: 40,
                restarted: Some(stages),
            };
            let outcome = Outcome::Applied(patched, Duration::from_millis(ms), Vec::new());
            let restarted = Restarted {
                pid: Some(pid),
                current: true,
                prints: None,
                restart: &restart,
                files: &files,
                lib: Some(root.join(lib)),
                built: Duration::from_millis(500),
                to: Vec::new(),
            };
            patches.restarted(outcome, restarted, &mut told);
        }
        let taken = patches.taken();
        let _ = fs::remove_dir_all(&root);
        let peers: Vec<(usize, &Path, u64)> = (taken.iter())
            .map(|(peer, taken)| (*peer, taken.path.as_path(), taken.ticks))
            .collect();
        assert_eq!(
            peers,
            [
                (0, snapshots[0].as_path(), 40),
                (1, snapshots[1].as_path(), 40)
            ]
        );
        assert!(patches.taken().is_empty(), "taken once");
        let restarts = patches.reloads.iter();
        let restarts: Vec<&Value> =
            (restarts.filter(|outcome| outcome["event"] == "restarted")).collect();
        assert_eq!(restarts.len(), 1, "{restarts:?}");
        assert_eq!(restarts[0]["restart_ms"], 300);
        let mapped: Vec<(u32, u64)> = (patches.restarts.iter())
            .map(|(pid, restart)| (*pid, restart.loaded()))
            .collect();
        if dx::own_patches() {
            assert_eq!(mapped, [(7, 16), (8, 32)]);
        } else {
            assert!(mapped.is_empty());
        }
    }

    /// A restart in place refused while the window is minimized waits for the window instead of
    /// rebuilding. The run says why it waits, and looks again once no process is minimized.
    #[test]
    fn a_restart_refused_while_minimized_waits_for_the_window() {
        let root = std::env::temp_dir().join(format!("gg-held-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let main = root.join("game/src/main.rs");
        fs::write(&main, "fn main() {}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        let restart = Restarting {
            file: main.clone(),
            why: "a field added".to_owned(),
            layout: patches.baseline.clone(),
            since: SystemTime::now(),
        };
        let files = [main.clone()];
        let restarted = Restarted {
            pid: Some(7),
            current: true,
            prints: None,
            restart: &restart,
            files: &files,
            lib: None,
            built: Duration::from_millis(500),
            to: Vec::new(),
        };
        let mut told = None;
        patches.restarted(Outcome::Held, restarted, &mut told);
        let session = Session {
            app: "Game".to_owned(),
            pid: 7,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 26064,
            player: None,
            project: None,
            protocol: Some(gg_api::PROTOCOL),
            hot: true,
            cold: None,
        };
        let game = |waiting| Process {
            pid: 7,
            session: Some(&session),
            waiting,
        };
        let state = patches.state(&[game(Some(MINIMIZED))]);
        assert_eq!(
            (state.phase, state.why.as_deref(), state.current),
            ("changed", Some(HELD), Some(false))
        );
        assert!(patches.job.is_none(), "no rebuild");
        assert!(patches.reloads.is_empty(), "not a failure");
        let later = || Instant::now() + QUIET;
        patches.tend(&[game(Some(MINIMIZED))], later());
        assert!(patches.held, "held while minimized");
        patches.tend(&[game(None)], later());
        let _ = fs::remove_dir_all(&root);
        assert!(!patches.held && !patches.fresh, "looked again");
        assert_eq!(patches.state(&[game(None)]).phase, "running");
    }

    /// While `gg hold` holds the edits, a save is seen but not looked at: no patch, restart or
    /// rebuild starts, and the phase says why. Once released, the run looks at every save at once.
    #[test]
    fn a_hold_keeps_saves_from_the_game_until_released() {
        let root = std::env::temp_dir().join(format!("gg-holding-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let main = root.join("game/src/main.rs");
        fs::write(&main, "fn main() {}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        let session = Session {
            app: "Game".to_owned(),
            pid: 7,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 26064,
            player: None,
            project: None,
            protocol: Some(gg_api::PROTOCOL),
            hot: true,
            cold: None,
        };
        let serving = [Process {
            pid: 7,
            session: Some(&session),
            waiting: None,
        }];
        let later = || Instant::now() + QUIET;
        patches.hold_edits(true);
        patches.tend(&serving, later());
        fs::write(&main, "fn main() { let _held = 1; }\n").expect("written");
        fs::write(root.join("game/src/more.rs"), "pub fn more() {}\n").expect("written");
        patches.tend(&serving, later());
        patches.tend(&serving, Instant::now() + QUIET * 2);
        assert!(patches.job.is_none(), "nothing builds while held");
        assert!(patches.seen != patches.looked, "the saves are seen");
        let state = patches.state(&serving);
        assert_eq!(
            (state.phase, state.why.as_deref(), state.held),
            ("held", Some(HOLDING), true)
        );
        patches.hold_edits(false);
        // Quiet since the last save.
        patches.tend(&serving, Instant::now() + QUIET * 3);
        assert_eq!(patches.seen, patches.looked, "looked at both saves at once");
        assert!(!patches.state(&serving).held);
        patches.finish();
        let _ = fs::remove_dir_all(&root);
    }

    /// A rebuild for a save notes when the newest file was saved.
    ///
    /// Its outcome counts `saved_ms` to when its game serves again. An asked rebuild, for no save,
    /// gets none.
    #[test]
    fn a_rebuilds_saved_ms_counts_to_when_its_game_serves() {
        let root = std::env::temp_dir().join(format!("gg-rebuilt-saved-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let main = root.join("game/src/main.rs");
        fs::write(&main, "fn main() {}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        let ago = Duration::from_millis(2500);
        let saved = SystemTime::now() - ago;
        Arc::make_mut(&mut patches.looked).insert(main.clone(), Some((saved, Check::Length(1))));
        patches.rebuild(&main, "a manifest changed");
        assert_eq!(patches.saved, Some(saved));
        // Only once, even though each peer's failed restart asks.
        patches.rebuild(&main, "again");
        assert_eq!(patches.saved, Some(saved));
        patches.finish();
        let _ = fs::remove_dir_all(&root);
        patches.outcome(json!({"event": "rebuilt", "why": "a manifest changed", "build_ms": 9}));
        patches.reload = patches.reloads.last().cloned();
        patches.saved = Some(saved);
        patches.served();
        let ms = patches.reloads[0]["saved_ms"].as_u64();
        assert!(ms.is_some_and(|ms| (2500..12_500).contains(&ms)), "{ms:?}");
        assert_eq!(
            patches.reload.as_ref().map(|reload| &reload["saved_ms"]),
            Some(&json!(ms))
        );
        assert_eq!(patches.saved, None);
        // An asked rebuild is for no save.
        patches.saved = Some(saved);
        patches.start_rebuild(ASKED.to_owned(), None);
        assert_eq!(patches.saved, None);
        patches.finish();
    }

    /// The run's state at each point.
    ///
    /// - Waiting without processes.
    /// - Starting until each serves, then running current.
    /// - Changed once the sources change.
    /// - Not current after a failure, until a look finds the processes run what the sources hold.
    /// - Built with cargo, rebuilding at an edit a patch would carry.
    #[test]
    fn a_runs_state_tells_a_change_and_a_failure_from_current_code() {
        let root = std::env::temp_dir().join(format!("gg-state-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let main = root.join("game/src/main.rs");
        fs::write(&main, "fn main() {}\n\nfn run() {\n    step(1);\n}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        let session = Session {
            app: "Game".to_owned(),
            pid: 7,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 26064,
            player: None,
            project: None,
            protocol: Some(gg_api::PROTOCOL),
            hot: false,
            cold: None,
        };
        let serving = [Process {
            pid: 7,
            session: Some(&session),
            waiting: None,
        }];
        let starting = [Process {
            pid: 7,
            session: None,
            waiting: None,
        }];
        let told = |patches: &Patches, games: &[Process]| {
            let state = patches.state(games);
            (state.phase, state.current, state.error.is_some())
        };
        assert_eq!(told(&patches, &[]), ("waiting", Some(false), false));
        assert_eq!(told(&patches, &starting), ("starting", Some(false), false));
        assert_eq!(told(&patches, &serving), ("running", Some(true), false));
        assert_eq!(patches.state(&serving).pids, [7]);
        let looked = patches.looked.clone();
        patches.seen = Arc::default();
        assert_eq!(told(&patches, &serving), ("changed", Some(false), false));
        patches.seen = looked.clone();
        patches.failed = Some(Failure::new(codes::GG_BUILD, "error: expected `;`"));
        assert_eq!(told(&patches, &serving), ("running", Some(false), true));
        assert_eq!(told(&patches, &[]), ("waiting", Some(false), true));
        // While a fix settles, neither a running nor a waiting run reports the old failure.
        patches.seen = Arc::default();
        assert_eq!(told(&patches, &serving), ("changed", Some(false), false));
        assert_eq!(told(&patches, &[]), ("changed", Some(false), false));
        patches.seen = looked;
        // A look finding the processes run what the sources hold, like when an edit is undone.
        patches.fresh = true;
        patches.look(&serving);
        assert_eq!(told(&patches, &serving), ("running", Some(true), false));
        assert_eq!(
            recovered(&Failure::new(codes::GG_BUILD, "x")),
            json!({"event": "recovered", "was": codes::GG_BUILD.as_str()})
        );
        // An edit a patch would carry rebuilds a cargo-built game. Here the rebuild fails.
        fs::write(&main, "fn main() {}\n\nfn run() {\n    step(22);\n}\n").expect("written");
        patches.seen = Arc::new(patches.sources.scan(None));
        patches.look(&serving);
        let state = patches.state(&serving);
        let why = state.why.unwrap_or_default();
        assert!(
            state.phase == "rebuilding" && why.contains(UNPATCHED),
            "{why}"
        );
        while !patches.job.as_ref().is_some_and(Job::done) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!patches.land(&[]));
        assert_eq!(told(&patches, &serving), ("running", Some(false), true));
        // An unanswered patch isn't a build failure: the run looks again at once. A patch that
        // failed to build is a failure.
        for (code, failed) in [(gg_api::codes::API_CLOSED, false), (codes::GG_BUILD, true)] {
            patches.failed = None;
            let outcome = Outcome::Failed(Failure::new(code, "it went"));
            patches.job = Some(Job::Patch {
                pids: vec![7],
                files: vec![main.clone()],
                hashes: Hashes::new(),
                unreadable: None,
                prints: None,
                ran: Ran::new(),
                restart: None,
                thread: thread::spawn(move || Patching {
                    libs: Vec::new(),
                    built: Duration::ZERO,
                    outcomes: vec![(Some(7), outcome)],
                }),
            });
            while !patches.job.as_ref().is_some_and(Job::done) {
                thread::sleep(Duration::from_millis(10));
            }
            patches.applied = patches.baseline.modules.clone();
            patches.fresh = false;
            assert!(!patches.land(&serving));
            assert_eq!(patches.failed.is_some(), failed, "{code}");
            assert_eq!(
                patches.fresh && patches.applied.is_empty(),
                !failed,
                "{code}"
            );
        }
        // Failures are outcomes too, listed in order.
        let events: Vec<_> = patches
            .reloads
            .iter()
            .map(|outcome| outcome["event"].clone())
            .collect();
        assert_eq!(events, ["rebuild_failed", "patch_failed"]);
        // The warnings of the game that ends as a rebuild restarts it go with the rebuild before
        // the newest: the one that started that game.
        patches.outcome(json!({"event": "rebuilt", "build_ms": 5}));
        patches.outcome(json!({"event": "rebuilt", "build_ms": 6}));
        let line = json!({"level": "WARN", "code": "snapshot.changed", "message": "lives added"});
        let line = serde_json::value::RawValue::from_string(line.to_string()).expect("a line");
        patches.warned(&[(1, vec![line])]);
        let kept: Vec<_> = patches
            .reloads
            .iter()
            .map(|outcome| outcome.get("warnings"))
            .collect();
        assert_eq!(kept[..2], [None, None]);
        assert_eq!(
            kept[2],
            Some(&json!([{"code": "snapshot.changed", "message": "lives added"}]))
        );
        assert_eq!(kept[3], None);
        // A rebuild `gg rebuild` asks for waits for the job under way. The asks made meanwhile
        // become one, afresh if one was. The rebuild answers how it went: here, a failure.
        let (go, going) = std::sync::mpsc::channel::<()>();
        patches.job = Some(Job::Patch {
            pids: vec![7],
            files: vec![main.clone()],
            hashes: Hashes::new(),
            unreadable: None,
            prints: None,
            ran: Ran::new(),
            restart: None,
            thread: thread::spawn(move || {
                let _ = going.recv();
                Patching {
                    libs: Vec::new(),
                    built: Duration::ZERO,
                    outcomes: vec![(Some(7), Outcome::Superseded)],
                }
            }),
        });
        patches.ask(Asked {
            at: 5,
            fresh: false,
        });
        patches.ask(Asked { at: 3, fresh: true });
        let quiet = || Instant::now() + QUIET;
        assert!(!patches.tend(&serving, quiet()));
        assert_eq!(patches.state(&serving).phase, "patching");
        go.send(()).expect("sent");
        while !patches.job.as_ref().is_some_and(Job::done) {
            thread::sleep(Duration::from_millis(10));
        }
        // Only the worker saw the other edit. The original save still needs to be applied.
        assert!(!patches.land(&serving));
        assert_eq!(patches.seen, patches.looked);
        assert_eq!(patches.state(&serving).phase, "changed");
        assert!(!patches.tend(&serving, quiet()));
        let state = patches.state(&serving);
        assert_eq!(
            (state.phase, state.why.as_deref()),
            ("rebuilding", Some(ASKED_FRESH))
        );
        assert_eq!(patches.answered(), None);
        while !patches.job.as_ref().is_some_and(Job::done) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!patches.tend(&serving, quiet()));
        let answered = patches.answered();
        let answered = (answered.as_ref())
            .map(|(asked, failed)| (*asked, failed.as_ref().map(|failed| failed.code.as_str())));
        let one = Asked { at: 5, fresh: true };
        assert_eq!(answered, Some((one, Some(codes::GG_BUILD.as_str()))));
        assert_eq!(patches.answered(), None, "answered once");
        assert!(!patches.afresh(), "nothing to start afresh on");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_change_patches_a_game_that_serves_and_rebuilds_one_that_waits_or_cant_take_patches() {
        let module = |hash| Hashes::from([(PathBuf::from("game/src/main.rs"), hash)]);
        let (built, edited) = (module(1), module(2));
        let session = |aslr_reference| Session {
            app: "Sandbox".to_owned(),
            pid: 7,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference,
            player: None,
            project: None,
            protocol: Some(gg_api::PROTOCOL),
            hot: false,
            cold: None,
        };
        let (patchable, unpatchable) = (session(26064), session(0));
        let serving = |session| {
            vec![Process {
                pid: 7,
                session: Some(session),
                waiting: None,
            }]
        };
        let starting = vec![Process {
            pid: 7,
            session: None,
            waiting: None,
        }];
        let bodies = || Diff::Bodies(edited.clone(), None, None, Texts::new());
        // A change a patch can't carry rebuilds, no matter what the process is doing.
        let lock = PathBuf::from("Cargo.lock");
        for games in [vec![], starting.clone(), serving(&patchable)] {
            let rebuild = Diff::Rebuild(lock.clone(), OUTSIDE.to_owned());
            let acted = act(rebuild, &games, &built, false, true);
            assert_eq!(acted, Act::Rebuild(lock.clone(), OUTSIDE.to_owned()));
        }
        // An edit in function bodies patches a serving process with what changed since what it
        // runs (nothing, once patched). A process not yet serving gets the patch once it serves.
        let main = vec![PathBuf::from("game/src/main.rs")];
        let patch = Act::Patch(main.clone(), edited.clone(), None);
        assert_eq!(
            act(bodies(), &serving(&patchable), &built, false, true),
            patch
        );
        assert_eq!(
            act(bodies(), &serving(&patchable), &edited, false, true),
            Act::Nothing
        );
        assert_eq!(act(bodies(), &starting, &built, false, true), Act::Nothing);
        // Peers patch once both serve, and rebuild if either can't take one.
        let mut peers = serving(&patchable);
        peers.push(starting[0]);
        assert_eq!(act(bodies(), &peers, &built, false, true), Act::Nothing);
        peers[1].session = Some(&patchable);
        assert_eq!(act(bodies(), &peers, &built, false, true), patch);
        peers[1].session = Some(&unpatchable);
        let acted = act(bodies(), &peers, &built, false, true);
        assert!(matches!(acted, Act::Rebuild(..)), "{acted:?}");
        // What gg can't read goes with the patch.
        let unreadable = Diff::Bodies(edited.clone(), Some(main[0].clone()), None, Texts::new());
        let acted = act(unreadable, &serving(&patchable), &built, false, true);
        let carried = Act::Patch(main.clone(), edited.clone(), Some(main[0].clone()));
        assert_eq!(acted, carried);
        // A process that can't take patches rebuilds, like any process after a failed rebuild.
        for (session, stale) in [(&unpatchable, false), (&patchable, true)] {
            let acted = act(bodies(), &serving(session), &built, stale, true);
            assert!(matches!(acted, Act::Rebuild(..)), "{acted:?}");
        }
        // A game waiting for a rebuild gets one at a change since what it ran: an edit, or an
        // edit undone after a patch. It gets none for sources as it had them.
        for (now, ran) in [(&edited, &built), (&built, &edited)] {
            let waiting = act(
                Diff::Bodies(now.clone(), None, None, Texts::new()),
                &[],
                ran,
                false,
                true,
            );
            assert!(matches!(waiting, Act::Rebuild(..)), "{waiting:?}");
        }
        assert_eq!(act(bodies(), &[], &edited, false, true), Act::Nothing);
        // Without patches, an edit a patch would carry rebuilds, and sources as run don't.
        let acted = act(bodies(), &serving(&patchable), &built, false, false);
        assert_eq!(acted, Act::Rebuild(main[0].clone(), UNPATCHED.to_owned()));
        let acted = act(bodies(), &serving(&patchable), &edited, false, false);
        assert_eq!(acted, Act::Nothing);
        // A change a patch carries only with a restart in place restarts a lone game that can,
        // and lockstep peers that both can. It rebuilds a game that can't, peers one of which
        // can't (saying why), and a game waiting for a rebuild.
        let (field, why) = (
            main[0].clone(),
            "an edit outside function bodies".to_owned(),
        );
        let restart = || {
            let (field, why) = (field.clone(), why.clone());
            Diff::Restart(field, why, edited.clone(), None, None, Texts::new())
        };
        let hot = Session {
            hot: true,
            ..session(26064)
        };
        let acted = act(restart(), &serving(&hot), &built, false, true);
        let restarts = Act::Restart(
            field.clone(),
            why.clone(),
            main.clone(),
            edited.clone(),
            None,
        );
        assert_eq!(acted, restarts);
        let rebuild = Act::Rebuild(field.clone(), why.clone());
        assert_eq!(
            act(restart(), &serving(&patchable), &built, false, true),
            rebuild
        );
        let mut both = serving(&hot);
        both.push(both[0]);
        assert_eq!(act(restart(), &both, &built, false, true), restarts);
        both[1].session = Some(&patchable);
        assert_eq!(act(restart(), &both, &built, false, true), rebuild);
        let rollback = Session {
            cold: Some(Failure::new(
                gg_api::codes::API_RESTART,
                "the game can't restart in place: its peers roll back",
            )),
            ..session(26064)
        };
        let rolling = [
            both[0],
            Process {
                pid: 8,
                session: Some(&rollback),
                waiting: None,
            },
        ];
        let said = format!("{why}, and the game can't restart in place: its peers roll back");
        assert_eq!(
            act(restart(), &rolling, &built, false, true),
            Act::Rebuild(field.clone(), said)
        );
        let waiting = act(restart(), &[], &built, false, true);
        assert!(matches!(waiting, Act::Rebuild(..)), "{waiting:?}");
        let stale = act(restart(), &serving(&hot), &built, true, true);
        assert!(matches!(stale, Act::Rebuild(..)), "{stale:?}");
    }

    /// A module a restart in place removed counts as changed.
    #[test]
    fn a_module_removed_counts_as_changed() {
        let hashes = |paths: &[&str]| -> Hashes {
            (paths.iter())
                .map(|path| (PathBuf::from(path), 1))
                .collect()
        };
        let (was, now) = (hashes(&["a.rs", "b.rs"]), hashes(&["a.rs", "c.rs"]));
        let changed = changed(&was, &now);
        assert_eq!(changed, [PathBuf::from("b.rs"), PathBuf::from("c.rs")]);
    }

    /// A non-rustc patch refusal (`Outcome::NeedsRebuild`) triggers a full rebuild for both plain
    /// patches and in-place restarts, while a compile error (`Outcome::Failed`) stays
    /// `patch_failed` / `restart_failed`.
    #[test]
    fn patch_refusal_triggers_rebuild_while_rustc_error_stays_patch_failed() {
        let root = std::env::temp_dir().join(format!("gg-patch-refusal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("game/src")).expect("a directory");
        let main = root.join("game/src/main.rs");
        fs::write(&main, "fn main() {}\n").expect("written");
        let sources = Sources {
            modules: root.join("game/src"),
            game: root.join("game"),
            tests: root.join("game/tests"),
            dirs: Vec::new(),
            files: Vec::new(),
            lock: root.join("Cargo.lock"),
            target: root.join("target"),
            scripts: Vec::new(),
        };
        let mut patches = cargo_patches(&root, sources);
        let session = Session {
            app: "Game".to_owned(),
            pid: 7,
            address: "127.0.0.1:4000".parse().expect("an address"),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 26064,
            player: None,
            project: None,
            protocol: Some(gg_api::PROTOCOL),
            hot: true,
            cold: None,
        };
        let serving = [Process {
            pid: 7,
            session: Some(&session),
            waiting: None,
        }];
        let land_patch = |patches: &mut Patches, outcome: Outcome, restart: Option<Restarting>| {
            patches.job = Some(Job::Patch {
                pids: vec![7],
                files: vec![main.clone()],
                hashes: Hashes::new(),
                unreadable: None,
                prints: None,
                ran: Ran::new(),
                restart: restart.map(Box::new),
                thread: thread::spawn(move || Patching {
                    libs: Vec::new(),
                    built: Duration::ZERO,
                    outcomes: vec![(None, outcome)],
                }),
            });
            while !patches.job.as_ref().is_some_and(Job::done) {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(!patches.land(&serving));
        };

        // 1. Plain patch `NeedsRebuild` -> starts rebuild, not `patch_failed`.
        land_patch(
            &mut patches,
            Outcome::NeedsRebuild("patch references TLS symbol".to_owned()),
            None,
        );
        let state = patches.state(&serving);
        assert_eq!(state.phase, "rebuilding");
        assert!(
            state
                .why
                .as_deref()
                .is_some_and(|why| why.contains("patch references TLS symbol")),
            "{:?}",
            state.why
        );
        assert!(patches.failed.is_none());
        assert!(patches.reloads.is_empty());
        patches.finish();

        // 2. Plain patch rustc compile failure -> `patch_failed`, no rebuild started.
        patches.failed = None;
        land_patch(
            &mut patches,
            Outcome::Failed(Failure::new(codes::GG_BUILD, "error[E0308]")),
            None,
        );
        assert!(patches.job.is_none(), "no rebuild started on compile error");
        assert!(patches.failed.is_some());
        assert_eq!(
            patches.reloads.last().map(|event| &event["event"]),
            Some(&json!("patch_failed"))
        );

        // 3. Restart-in-place `NeedsRebuild` -> starts rebuild.
        patches.failed = None;
        let baseline = patches.baseline.clone();
        let restarting = || Restarting {
            file: main.clone(),
            why: "a type changed".to_owned(),
            layout: baseline.clone(),
            since: SystemTime::now(),
        };
        land_patch(
            &mut patches,
            Outcome::NeedsRebuild("stub refused".to_owned()),
            Some(restarting()),
        );
        let state = patches.state(&serving);
        assert_eq!(state.phase, "rebuilding");
        assert!(
            state
                .why
                .as_deref()
                .is_some_and(|why| why.contains("stub refused")),
            "{:?}",
            state.why
        );
        assert!(patches.failed.is_none());
        patches.finish();

        // 4. Restart-in-place rustc compile failure -> `restart_failed`, no rebuild started.
        patches.failed = None;
        land_patch(
            &mut patches,
            Outcome::Failed(Failure::new(codes::GG_BUILD, "error[E0425]")),
            Some(restarting()),
        );
        assert!(patches.job.is_none(), "no rebuild started on compile error");
        assert!(patches.failed.is_some());
        assert_eq!(
            patches.reloads.last().map(|event| &event["event"]),
            Some(&json!("restart_failed"))
        );

        let _ = fs::remove_dir_all(&root);
    }
}
