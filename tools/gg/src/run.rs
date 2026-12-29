//! Runs a game's development build under supervision until it exits.
//!
//! The run patches the game as its code changes, and restarts it from a snapshot after a crash, a
//! hang or a rebuild. It runs the game by itself, or as the two peers of a lockstep session. As a
//! check, it runs the game headless for a set number of frames.

use std::collections::VecDeque;
use std::fs::{self, TryLockError};
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use gg_api::events::{self, AcceptedEdit, EditsAtRisk};
use gg_api::{Client, Failure, Pulse, Session, Snapshot, Snapshotted};
use serde_json::{Value, json};

use crate::codes;
use crate::patch::{self, Patches, Process, Watcher};
use crate::runs::{self, Asked, State, Told};
use crate::{Scope, build, game, ops, settings};

/// What `gg run` runs.
///
/// `hang` is how long frames may stop before the game has hung, or `None` for as long as they stop.
/// `snapshot` is how often to snapshot, zero for never. `peers` is 1 for a lone game.
pub(crate) struct Run {
    pub(crate) package: String,
    pub(crate) project: Option<Scope>,
    pub(crate) release: bool,
    pub(crate) patches: bool,
    pub(crate) hang: Option<Duration>,
    pub(crate) snapshot: Duration,
    pub(crate) peers: usize,
    pub(crate) embedded: bool,
    pub(crate) args: Vec<String>,
}

impl Run {
    /// Why the run's options turn patches off, if they do. Restarts off turns them off too: an edit
    /// no patch carries restarts the game, and a recording would replay without the patches its
    /// run took.
    pub(crate) fn unpatched(&self) -> Option<&'static str> {
        let why = if !self.patches {
            "`--no-patch` turns them off"
        } else if self.release {
            "subsecond patches debug builds alone, and `--release` makes an optimized one"
        } else if !self.serves() {
            "the game doesn't serve the tool API, which patches go through"
        } else if self.given("--record") {
            "the recording would replay without the patches the run took"
        } else if self.snapshot.is_zero() {
            "an edit no patch carries restarts the game, which `--snapshot 0` turns off"
        } else {
            return None;
        };
        Some(why)
    }

    fn serves(&self) -> bool {
        !self.given("--no-api") && !self.given("--replay")
    }

    /// Whether the game restarts. It restarts only if snapshotted, which takes the API, and not
    /// recording, because a restart would truncate the recording.
    pub(crate) fn restarts(&self) -> bool {
        self.serves() && !self.given("--record") && !self.snapshot.is_zero()
    }

    /// Whether the arguments give `flag`, as `--flag` or `--flag=value`.
    pub(crate) fn given(&self, flag: &str) -> bool {
        self.args.iter().any(|arg| {
            (arg.strip_prefix(flag)).is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        })
    }

    pub(crate) fn dir(&self) -> Option<&Path> {
        self.project.as_ref().map(Scope::dir)
    }

    /// Whether the game restores from the file at `path`: the last `--restore` the arguments give,
    /// as `--restore PATH` or `--restore=PATH`, names it, as gg-engine reads them.
    fn restores(&self, path: &Path) -> bool {
        let restore = restore_arg(&self.args);
        // Relative to the directory gg and the game run in, or through a link, it's the same file.
        let same = |restore: &str| match (fs::canonicalize(restore), fs::canonicalize(path)) {
            (Ok(restore), Ok(path)) => restore == path,
            _ => false,
        };
        restore.is_some_and(same)
    }
}

/// The last `--restore PATH` or `--restore=PATH` passed to the game.
fn restore_arg(args: &[String]) -> Option<&str> {
    let mut args = args.iter().map(String::as_str);
    let mut restore = None;
    while let Some(arg) = args.next() {
        if arg == "--restore" {
            restore = args.next();
        } else if let Some(value) = arg.strip_prefix("--restore=") {
            restore = Some(value);
        }
    }
    restore
}

/// What `gg check` runs.
pub(crate) struct Check {
    pub(crate) package: String,
    pub(crate) project: Option<Scope>,
    pub(crate) release: bool,
    pub(crate) frames: u64,
    pub(crate) timeout: Duration,
    pub(crate) args: Vec<String>,
}

/// How long a game has to run its first frame before it's hung, unless it waits for the user.
///
/// A debug build that loads much takes a while. A later load, which `ping` reports as `loading`,
/// gets as long.
const STARTUP: Duration = Duration::from_secs(120);

/// What `ping` says while the game loads a scene file, a scene's assets or a model.
const LOADING: &str = "loading";

const PING: Duration = Duration::from_secs(1);

/// How long a turn of the supervising loop waits. A save is seen, and a patch's end acted on,
/// within one turn.
const TURN: Duration = Duration::from_millis(25);

/// A ping's answer comes from the connection's own thread.
const PULSE: Duration = Duration::from_secs(5);

/// The world is copied in a frame, but a thread writes it, slowly if large in a debug build.
const SNAPSHOT: Duration = Duration::from_secs(60);

/// The `closed` event's reason.
const CLOSED: &str = "gg's stdin closed, as the tool that started it ended";

/// Why the run keeps a snapshot for recovery.
const KEPT: &str = "this snapshot may hold unsaved edits to the game's scenes. Use `gg run -- \
                    --restore` with a compatible build to recover them";

/// Whether the tool wrote `discard` to gg's stdin before closing it, as [`closes`] read it.
/// A tool that crashed or was killed says nothing.
static DISCARDED: AtomicBool = AtomicBool::new(false);

/// The `quit` event's reason.
const QUIT_ASKED: &str = "`gg quit` asked, while no game ran";

/// How long a game asked to quit has to end before it's killed.
const QUIT: Duration = Duration::from_secs(10);

/// A changed executable must stay the same this long to count as rebuilt: cargo may be writing it.
const SETTLE: Duration = Duration::from_secs(1);

/// How long copying the executable, or removing the copy or a patch's library, is tried for.
/// Windows holds a file briefly after the process that ran or loaded it ends.
const COPYING: Duration = Duration::from_secs(5);

/// How long a game may take from its launch to serving, in ms, before `serving` says why on macOS.
///
/// A game serves within ~40 ms of `main`. macOS scans a new executable before `main`, about 3 s
/// for a 200 MB debug build, unless the launching app is one of its Developer Tools. Gatekeeper
/// also scans the bundle `dx` builds patches in as the first patch loads: 2.4 s for a new game on
/// an M3 Pro. The provenance Gatekeeper records spares the rest.
const SCANNED: u64 = 1500;

const SCAN_HINT: &str = "the game took this long to launch, as macOS scans each new build as it \
                         first launches: about 3 s a restart, and 2.4 s more for a new game's \
                         first patch. Adding the terminal, or the app running gg, under System \
                         Settings › Privacy & Security › Developer Tools skips it";

/// Prints `event`, a line of JSON.
pub(crate) fn event(event: &Value) {
    crate::print(&event.to_string());
}

pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// `event` with `queued_ms` if the build it tells of waited `queued` for dx's lock. The event's
/// `build_ms` leaves that wait out.
pub(crate) fn with_queued(mut event: Value, queued: Duration) -> Value {
    if !queued.is_zero() {
        event["queued_ms"] = json!(millis(queued));
    }
    event
}

/// Builds and supervises `run`'s game until it exits cleanly, printing a line per event.
///
/// It builds `run`'s package ([`Patches::new`]) and prints `built` with the time. It supervises a
/// copy of the executable, so the original can be rebuilt meanwhile. Returns whether the game
/// exited cleanly.
///
/// - With restarts on, it snapshots the game as it serves the API, and restarts it from a snapshot
///   after a crash, a hang or a rebuild ([`next`]). With restarts off, the game's first end ends
///   the run.
/// - With patches on, it patches or rebuilds the game as its sources change ([`Patches::tend`]).
/// - Two peers run as one game: the host (`--host`, at a loopback port the OS picks) and the
///   joiner (`--join` there). Each runs a copy of its own from its own snapshot. The joiner goes
///   on from the host's world as it joins. The peers are patched, stopped and restarted together,
///   so they always run the same code.
/// - Embedded, each game gets `--embedded`. The run ends cleanly, stopping its games, once gg's
///   stdin closes. A build under way finishes first. If the tool ended with edits unsaved, the run
///   keeps a snapshot of them for recovery.
/// - It lists the snapshots that earlier runs kept for recovery (`recoverable`), with the edits
///   that a killed run left ([`keep_left`]).
///
/// Each game gets `--supervised` and a stdin gg holds. That stdin closes as gg ends, however gg
/// ends, and its closing ends the game. A game still running as the run fails is killed.
///
/// # Errors
///
/// Fails like [`check_game`], and with:
/// - `gg.running` if another `gg run` of the package runs ([`lock`])
/// - `gg.build` if the package doesn't build
/// - `gg.cargo` if cargo can't say what the package is
/// - `gg.recovery` if the latest snapshot can't be kept for recovery
/// - `gg.run` if the game can't be copied, started or waited for, or no port is free for the
///   peers
pub(crate) fn run(run: &Run) -> Result<bool, Failure> {
    move_aside();
    check_game(&run.package, run.project.as_ref())?;
    let (_lock, target) = lock(&run.package, run.dir())?;
    let pid = std::process::id();
    // Before the build: gg's other commands find no game while it builds.
    let manifest = project_of(run);
    // As `Patches::new` builds and watches.
    let rebuilds = run.patches && run.restarts();
    let told = Told::start(
        runs::path(&target, &run.package),
        pid,
        &run.package,
        manifest.as_deref(),
        rebuilds,
        &State::new("building"),
    );
    // Before the build: the tool may end under way.
    let closed = run.embedded.then(closes);
    let building = Instant::now();
    let patches = match first_build(run, &told, closed.as_deref())? {
        First::Built(patches) => patches,
        First::Closed => {
            event(&json!({"event": "closed", "why": CLOSED}));
            return Ok(true);
        }
        First::Quit => {
            event(&json!({"event": "quit", "why": QUIT_ASKED}));
            return Ok(true);
        }
    };
    let exe = match &patches {
        Some(patches) => patches.exe().to_owned(),
        None => {
            let package = build::package(&run.package, run.dir())?;
            build::build(&package.binary, release(run.release), run.dir())?.exe
        }
    };
    // The wait for dx's lock isn't the build's time.
    let queued = patches
        .as_ref()
        .map_or(Duration::ZERO, |patches| patches.queued());
    let build_ms = millis(building.elapsed().saturating_sub(queued));
    event(&with_queued(
        json!({"event": "built", "exe": exe, "build_ms": build_ms}),
        queued,
    ));
    // Recipes rebuild as they're saved, beside the game. Dropped on exit to stop and join the
    // watcher thread cleanly.
    let _art_watch = (manifest.as_deref())
        .and_then(Path::parent)
        .map(|dir| crate::art::watch(dir.to_path_buf(), told.recipe_reports()));
    let dir = exe.parent().unwrap_or(Path::new(".")).to_owned();
    // A directory of its own, which the game's pruning of `snapshots` leaves alone.
    let snapshots = dir.join("snapshots").join("gg");
    let restarts = run.restarts();
    if restarts {
        // A snapshot that can't be written says why.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a snapshot that can't be written says why"
        )]
        let _ = fs::create_dir_all(&snapshots);
    }
    remove_leftovers(&exe, pid);
    keep_left(&snapshots, run);
    let mut restoring = None;
    for (at, path) in recoveries(&snapshots, &run.package) {
        if run.given("--restore") {
            if run.restores(&path) {
                restoring = Some(path);
                break;
            }
        } else {
            let kept = at.and_then(|at| at.elapsed().ok());
            let restore = format!("-- --restore {}", path.display());
            event(
                &json!({"event": "recoverable", "snapshot": path, "restore": restore,
                          "kept_s": kept.map(|kept| kept.as_secs()), "why": KEPT}),
            );
        }
    }
    let key = snapshots.join(format!("{}.key", run.package));
    let peers = peers_args(run.peers, &key)?.into_iter().enumerate();
    let peers = peers.map(|(peer, mut args)| {
        args.insert(0, "--supervised".to_owned());
        if run.embedded {
            args.insert(0, "--embedded".to_owned());
        }
        Peer {
            args,
            copy: running_copy(&exe, pid, peer),
            snapshot: snapshots.join(snapshot_name(&run.package, pid, peer)),
            latest: None,
        }
    });
    if closed
        .as_ref()
        .is_some_and(|closed| closed.load(Ordering::Acquire))
    {
        event(&json!({"event": "closed", "why": CLOSED}));
        return Ok(true);
    }
    let peers: Vec<Peer> = peers.collect();
    let mut patches = patches.map(|patches| *patches);
    // A lone game or a lockstep peer restarts in place into its own snapshot, which the run
    // restarts it from.
    if let Some(patches) = &mut patches
        && restarts
    {
        patches.restart_into(peers.iter().map(|peer| peer.snapshot.clone()).collect());
    }
    let mut supervisor = Supervisor {
        run,
        args: run.args.clone(),
        restoring,
        peers,
        exe,
        dir,
        serves: run.serves(),
        restarts,
        served: false,
        scan_told: false,
        failed: None,
        patches,
        closed,
        told: Some(told),
        crash: None,
        ended: Vec::new(),
    };
    let supervised = supervisor.supervise();
    if let Some(patches) = &mut supervisor.patches {
        patches.finish();
    }
    // Once its games have ended. A game still running keeps its copy and the libraries it loaded.
    let copies = supervisor.peers.iter();
    let kept = copies
        .filter(|peer| retrying(|| remove(&peer.copy)).is_err())
        .count();
    if kept == 0
        && let Some(patches) = &mut supervisor.patches
    {
        patches.remove_libs();
    }
    supervised
}

enum First {
    /// Built, with these patches if they're on.
    Built(Option<Box<Patches>>),
    /// The embedding tool ended while the run waited for a change.
    Closed,
    /// `gg quit` asked the run to end while it waited for a change.
    Quit,
}

/// Builds `run`'s game the first time ([`Patches::new`]), returning its patches.
///
/// While the run watches the sources (patches and restarts on), a failed build prints
/// `build_failed` and tells `waiting` with rustc's errors. It waits until the sources change or
/// `gg rebuild` asks ([`Told::asked_to_rebuild`]), then builds again and answers the ask. Returns
/// [`First::Closed`] if `closed` says the tool ended meanwhile, and [`First::Quit`] if `gg quit`
/// asked ([`Told::asked_to_quit`]).
///
/// # Errors
///
/// Fails like `Patches::new`, except not with `gg.build` while the run watches.
fn first_build(run: &Run, told: &Told, closed: Option<&AtomicBool>) -> Result<First, Failure> {
    let watches = run.patches && run.restarts();
    let mut asked = None;
    loop {
        let failure = match Patches::new(run) {
            Ok(patches) => {
                // The game's first start is afresh, as `gg rebuild --fresh` asks.
                if let Some(asked) = asked {
                    told.answer(
                        Asked {
                            fresh: true,
                            ..asked
                        },
                        None,
                    );
                }
                return Ok(First::Built(patches.map(Box::new)));
            }
            Err(failure) if watches && failure.code == codes::GG_BUILD.as_str() => failure,
            Err(failure) => return Err(failure),
        };
        if let Some(asked) = asked.take() {
            told.answer(asked, Some(&failure));
        }
        let error = json!({"code": failure.code, "message": failure.message});
        event(&json!({"event": "build_failed", "error": error}));
        let mut watcher = Watcher::new(run)?;
        let waiting = State {
            why: Some("its first build failed; a change to its sources builds it again".to_owned()),
            current: Some(false),
            error: Some(failure),
            ..State::new("waiting")
        };
        let changing = State {
            current: Some(false),
            ..State::new("changed")
        };
        loop {
            let (now, looked) = (Instant::now(), runs::now_ms());
            if closed.is_some_and(|closed| closed.load(Ordering::Acquire)) {
                return Ok(First::Closed);
            }
            if told.asked_to_quit() {
                return Ok(First::Quit);
            }
            asked = told.asked_to_rebuild();
            if asked.is_some() || watcher.changed(now) {
                break;
            }
            let state = if watcher.settling() {
                &changing
            } else {
                &waiting
            };
            told.tell(state, looked);
            thread::sleep(Duration::from_millis(100));
        }
        told.tell(&State::new("building"), runs::now_ms());
    }
}

/// Takes the lock of `package`'s `gg run`, held until the process ends.
///
/// The lock is a file in the target directory cargo builds into from `dir`
/// ([`build::target_dir`]). A second `gg run` is refused, because the two would build, patch and
/// restart the game over each other. Returns the lock with the target directory.
///
/// # Errors
///
/// - `gg.running` if another process holds it
/// - `gg.cargo` if cargo can't say where the target directory is
/// - `gg.run` if the file can't be opened or locked
fn lock(package: &str, dir: Option<&Path>) -> Result<(fs::File, PathBuf), Failure> {
    let target = build::target_dir(dir)?;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "locking the file next fails the same way, and says why"
    )]
    let _ = fs::create_dir_all(&target);
    let lock = lock_at(&target.join(format!("gg-run-{package}.lock")), package)?;
    Ok((lock, target))
}

fn lock_at(path: &Path, package: &str) -> Result<fs::File, Failure> {
    let failed = |error: &dyn std::fmt::Display| {
        let message = format!("can't lock {}: {error}", path.display());
        Failure::new(codes::GG_RUN, message)
    };
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|error| failed(&error))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Failure::new(
            codes::GG_RUNNING,
            format!(
                "another `gg run` runs {package}, holding {}, and one run builds, patches and \
                 restarts a game; end it, or reach its game with gg's other commands",
                path.display()
            ),
        )),
        Err(TryLockError::Error(error)) => Err(failed(&error)),
    }
}

/// Watches gg's stdin on a thread. The thread sets the result once stdin closes (the embedding
/// tool ended).
///
/// A line `discard` before the close says the tool's user chose to drop unsaved edits
/// ([`DISCARDED`]). Other lines are ignored.
fn closes() -> Arc<AtomicBool> {
    let closed = Arc::new(AtomicBool::new(false));
    let setting = closed.clone();
    thread::spawn(move || {
        for line in io::stdin().lines() {
            let Ok(line) = line else {
                break;
            };
            if line.trim() == "discard" {
                DISCARDED.store(true, Ordering::Relaxed);
            }
        }
        setting.store(true, Ordering::Release);
    });
    closed
}

/// Each peer's arguments beside the run's.
///
/// A lone game gets none. Two peers get `--host` and `--join` at a free loopback port, and
/// `--key` naming the host's key, which gg makes at `key` ([`make_key`]). The host takes
/// connections with the key, and the joiner finds the session's code from it. The file keeps the
/// code the same as the peers restart.
///
/// # Errors
///
/// - `gg.run` if no port is free, or the key can't be made
fn peers_args(peers: usize, key: &Path) -> Result<Vec<Vec<String>>, Failure> {
    if peers == 1 {
        return Ok(vec![Vec::new()]);
    }
    let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|free| free.local_addr());
    let address = free.map_err(|error| {
        Failure::new(
            codes::GG_RUN,
            format!("no port of the loopback is free for the peers: {error}"),
        )
    })?;
    let (address, file) = (address.to_string(), key.to_str());
    let file = file.ok_or_else(|| {
        let why = format!("the peers' key's path isn't UTF-8: {}", key.display());
        Failure::new(codes::GG_RUN, why)
    })?;
    make_key(key)?;
    let session = |flag: &str| [flag, &address, "--key", file].map(str::to_owned).to_vec();
    Ok(vec![session("--host"), session("--join")])
}

/// Makes a host's key at `path`, in place of any there: 64 hex digits from the OS's secure
/// randomness, as gg-engine's `--key` reads them.
///
/// The key keeps the session apart from this machine's other runs. On Unix, only the user reads
/// its file (0600).
///
/// # Errors
///
/// - `gg.run` if the OS gives no random numbers, or the file can't be written
fn make_key(path: &Path) -> Result<(), Failure> {
    let mut drawn = [0; 32];
    getrandom::fill(&mut drawn).map_err(|error| {
        Failure::new(
            codes::GG_RUN,
            format!("the OS gave no random numbers for the peers' key: {error}"),
        )
    })?;
    let mut text: String = drawn.iter().map(|byte| format!("{byte:02x}")).collect();
    text.push('\n');
    write_new(path, text.as_bytes()).map_err(|error| {
        let why = format!("can't write the peers' key in {}: {error}", path.display());
        Failure::new(codes::GG_RUN, why)
    })
}

/// Writes `data` to a file made anew at `path`, in place of any there, and makes its directory.
///
/// Made anew, the file takes the mode it's opened with: on Unix, only the user reads it (0600).
fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    io::Write::write_all(&mut options.open(path)?, data)
}

/// Unanswered snapshots of this package, newest first: those [`keep`] and [`keep_left`] keep. The
/// old editor moved a selected snapshot to `.restoring` before launching gg. An interrupted restore
/// there is still recoverable.
fn recoveries(dir: &Path, package: &str) -> Vec<(Option<SystemTime>, PathBuf)> {
    let prefix = format!("{package}.");
    let mut kept = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
            continue;
        };
        let numbered = rest
            .strip_suffix(".recovery")
            .is_some_and(|slot| !slot.is_empty() && slot.bytes().all(|byte| byte.is_ascii_digit()));
        if (numbered || matches!(rest, "recovery" | "left.recovery" | "restoring"))
            && let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            kept.push((meta.modified().ok(), entry.path()));
        }
    }
    kept.sort_unstable_by(|a, b| b.cmp(a));
    kept
}

/// Only this package's supervisor holds its lock. Pick an empty slot before moving the complete
/// snapshot there, so another interruption can't replace a recovery or leave one half written.
fn keep(snapshot: &Path, package: &str) -> io::Result<PathBuf> {
    let mut path = snapshot.with_file_name(format!("{package}.recovery"));
    let mut slot = 1;
    while path.try_exists()? {
        path = snapshot.with_file_name(format!("{package}.{slot}.recovery"));
        slot += 1;
    }
    retrying(|| fs::rename(snapshot, &path))?;
    Ok(path)
}

/// A snapshot's file name, like `sandbox-42.snapshot`, or `shards-42-1.snapshot` for a joiner.
fn snapshot_name(package: &str, pid: u32, peer: usize) -> String {
    match peer {
        0 => format!("{package}-{pid}.snapshot"),
        peer => format!("{package}-{pid}-{peer}.snapshot"),
    }
}

/// What `gg run` keeps across the game's restarts.
struct Supervisor<'a> {
    run: &'a Run,
    /// Game arguments passed to each launch; any initial `--restore` flags are stripped after the
    /// first launch so `gg rebuild --fresh` and `Happened::Refused` start cleanly afresh.
    args: Vec<String>,
    /// Only a snapshot chosen from this package's recoveries. Leave it in place until a clean
    /// exit, so a failed launch or another interruption still offers it.
    restoring: Option<PathBuf>,
    exe: PathBuf,
    peers: Vec<Peer>,
    /// Where the game writes its logs and session files.
    dir: PathBuf,
    serves: bool,
    restarts: bool,
    /// Whether a process of the game has served the API.
    served: bool,
    /// Whether a `serving` event has said why its launch was slow ([`SCANNED`]).
    scan_told: bool,
    /// The code of the last snapshot failure printed, until one succeeds.
    failed: Option<String>,
    patches: Option<Patches>,
    /// Set once gg's stdin closes, while embedded.
    closed: Option<Arc<AtomicBool>>,
    /// For gg's other commands to read while no game answers.
    told: Option<Told>,
    /// The `crashed` or `hung` event of the process that just ended so, until the run knows what
    /// follows and notes it as an outcome ([`ended_outcome`]).
    crash: Option<Value>,
    /// Crashes, hangs and external builds `wait` lists with patches off, each with `at`, the latest
    /// [`runs::MOST_KEPT`]. With patches on, [`Patches`] keeps them among its outcomes.
    ended: Vec<Value>,
}

/// A peer, or the lone game.
struct Peer {
    args: Vec<String>,
    copy: PathBuf,
    snapshot: PathBuf,
    latest: Option<Snapshotted>,
}

/// A game's process, and what's known of it. Killed as it drops, if it hasn't ended.
struct Game {
    /// Its stdin closes as gg ends, ending a `--supervised` game.
    child: Child,
    pid: u32,
    restored: Option<Snapshotted>,
    session: Option<Session>,
    client: Option<Client>,
    frames: u64,
    launched: Instant,
    moved: Instant,
    pinged: Instant,
    /// What frames had paused for at the last ping answered.
    waiting: Option<String>,
    /// When the game was first seen loading, while it still loads ([`going_on`]).
    loading: Option<Instant>,
    /// When the game was last asked for a snapshot, or its first frame was seen.
    ///
    /// The first snapshot comes an interval of running after the start. So a game that soon ends
    /// the same way doesn't restart from a snapshot of that end.
    snapped: Instant,
    snapshotted: bool,
    /// On a thread, so pings go on meanwhile.
    snapshotting: Option<JoinHandle<Result<Snapshotted, Failure>>>,
}

impl Supervisor<'_> {
    /// Runs the game until it exits cleanly, or with restarts off, until it ends at all.
    ///
    /// Peers go together: as one ends, the others stop. What [`next`] says of the one that ended
    /// is what all do.
    fn supervise(&mut self) -> Result<bool, Failure> {
        // Taken before the first copy, so a rebuild made during the copy shows.
        let mut watch = Watch::new(stamp(&self.exe), Instant::now());
        // Empty while it waits for a rebuild.
        let mut games = self.start(vec![None; self.peers.len()])?;
        // Until the game restarts from the new build.
        let mut rebuilt = false;
        let mut external_failure = None;
        let mut waits = None;
        loop {
            let (now, mut looked) = (Instant::now(), runs::now_ms());
            // With patches on, the run makes the builds itself, and `gg rebuild` may ask for one.
            if let Some(patches) = &mut self.patches {
                let told = self.told.as_ref();
                if let Some(asked) = told.and_then(Told::asked_to_rebuild) {
                    patches.ask(asked);
                }
                patches.hold_edits(told.is_some_and(Told::held));
                let processes: Vec<Process> = games.iter().map(Game::process).collect();
                rebuilt |= patches.tend(&processes, now);
                looked = patches.scanned_ms(now, looked);
                if let (Some(told), Some((asked, failure))) = (told, patches.answered()) {
                    told.answer(asked, failure.as_ref());
                }
                // Each peer's newest snapshot, from a restart in place or a rebuild.
                for (peer, taken) in patches.taken() {
                    self.peers[peer].latest = Some(taken);
                    if let Some(game) = games.get_mut(peer) {
                        game.snapshotted = true;
                    }
                }
            } else if self.restarts && watch.rebuilt(stamp(&self.exe), now) {
                rebuilt = true;
            }
            self.tell(&games, waits, looked, external_failure.as_ref());
            if self.asked_to_quit(&games) {
                self.quit_waiting()?;
                return Ok(true);
            }
            let mut happened = None;
            for (peer, game) in games.iter_mut().enumerate() {
                if let Some(what) = self.tend(peer, game, rebuilt)? {
                    happened = Some((peer, what));
                    break;
                }
            }
            let discard = self.patches.as_ref().is_some_and(Patches::discards);
            if (self.closed.as_ref()).is_some_and(|closed| closed.load(Ordering::Acquire)) {
                event(&json!({"event": "closed", "why": CLOSED}));
                happened = Some((0, Happened::Closed));
            } else if happened.is_none() && rebuilt {
                let fresh = self
                    .patches
                    .as_ref()
                    .is_some_and(|patches| patches.afresh());
                // A periodic snapshot already in flight must land before the final one.
                if discard
                    || games
                        .iter()
                        .all(|game| game.session.is_some() && game.snapshotting.is_none())
                {
                    happened = Some((0, Happened::Rebuilt { fresh }));
                }
            }
            let Some((ended, happened)) = happened else {
                thread::sleep(TURN);
                continue;
            };
            // A restart in place that failed ends the game, with its world in the snapshot.
            if let Some(patches) = &mut self.patches {
                patches.settle();
                for (peer, taken) in patches.taken() {
                    self.peers[peer].latest = Some(taken);
                    if let Some(game) = games.get_mut(peer) {
                        game.snapshotted = true;
                    }
                }
            }
            // Snapshot and quit together. Asking for status first would let another agent make an
            // edit after the game reported nothing unsaved.
            let closed = matches!(happened, Happened::Closed);
            let all = matches!(happened, Happened::Rebuilt { .. }) || closed;
            let afresh = matches!(happened, Happened::Rebuilt { fresh: true });
            let snapshot = !(afresh || closed && DISCARDED.load(Ordering::Relaxed));
            let stopping = if matches!(happened, Happened::Rebuilt { .. }) {
                "restarting"
            } else {
                "stopping"
            };
            self.told(State {
                pids: games.iter().map(|game| game.pid).collect(),
                ..State::new(stopping)
            });
            let switching = matches!(happened, Happened::Rebuilt { .. });
            // A crash while a periodic save drains must not silently consume the pending build.
            if rebuilt
                && !switching
                && !closed
                && let Some(patches) = &mut self.patches
            {
                let failure = Failure::new(
                    codes::GG_BUILD,
                    "a game ended before it could save for the rebuild",
                );
                patches.handoff(&[], Err(failure));
                rebuilt = false;
            }
            if switching {
                let warnings = self.warnings(&games);
                let result = if discard {
                    Ok(())
                } else {
                    self.handoff(&mut games, afresh)
                };
                if let Some(patches) = &mut self.patches {
                    let processes: Vec<_> = games.iter().map(Game::process).collect();
                    patches.handoff(&processes, result.clone());
                    if result.is_ok() {
                        patches.warned(&warnings);
                    }
                } else {
                    external_failure = result.as_ref().err().cloned();
                    let outcome = match &external_failure {
                        Some(failure) => json!({"event": "rebuild_failed", "error": failure}),
                        None => json!({"event": "rebuilt", "exe": self.exe}),
                    };
                    event(&outcome);
                    self.note_external(outcome);
                }
                if result.is_err() {
                    rebuilt = false;
                    continue;
                }
            }
            for (peer, game) in games.iter_mut().enumerate() {
                if switching && !discard {
                    // The commit already asked this process to quit.
                    wait(&mut game.child, QUIT)
                        .map_err(|error| failed(&self.peers[peer].copy, error))?;
                    self.forget(game.pid);
                } else if all || peer != ended {
                    self.stop(peer, game, snapshot)?;
                }
            }
            games.clear();
            if closed && snapshot {
                self.recover()?;
            }
            self.before_restart(&happened, discard)?;
            let failed = matches!(happened, Happened::Failed { .. });
            let mut next = next(happened, self.peers[ended].latest.as_ref(), self.restarts);
            // Its build would restore a snapshot of layouts it lacks.
            if failed
                && matches!(next, Next::Start(_))
                && (self.patches.as_mut()).is_some_and(|patches| patches.outdated())
            {
                next = Next::Wait(patch::OUTDATED);
            }
            if let Some(crash) = self.crash.take() {
                self.note_ended(&crash, &next);
            }
            match next {
                Next::Start(from) => {
                    // An initial restore that never ran to a snapshot must stay offered. A new
                    // game starting afresh can't vouch for it on exit.
                    if from.is_none() && !afresh {
                        self.restoring = None;
                    }
                    let froms = (self.peers.iter().enumerate()).map(|(peer, them)| {
                        if peer == ended {
                            from.clone()
                        } else {
                            them.latest.clone()
                        }
                    });
                    games = self.start(froms.collect())?;
                    rebuilt = false;
                    waits = None;
                }
                Next::Wait(why) => {
                    event(&json!({"event": "waiting", "for": "rebuild", "why": why}));
                    waits = Some(why);
                    if let Some(patches) = &mut self.patches {
                        patches.waiting();
                    }
                }
                Next::End(clean) => {
                    self.finish_end(clean);
                    return Ok(clean);
                }
            }
        }
    }

    /// Tells what the run is doing, as of a look at the sources at `looked`.
    ///
    /// With patches on, that is [`Patches::state`]. Otherwise it is starting until every process
    /// serves, then running. `games` is empty while the run waits for a rebuild, for `waits`.
    fn tell(
        &self,
        games: &[Game],
        waits: Option<&'static str>,
        looked: u64,
        external_failure: Option<&Failure>,
    ) {
        let Some(told) = &self.told else {
            return;
        };
        let state = match &self.patches {
            Some(patches) => {
                let processes: Vec<Process> = games.iter().map(Game::process).collect();
                patches.state(&processes)
            }
            None => {
                let serving = games.iter().all(|game| game.session.is_some());
                let phase = match games {
                    [] => "waiting",
                    _ if serving => "running",
                    _ => "starting",
                };
                State {
                    pids: games.iter().map(|game| game.pid).collect(),
                    reloads: self.ended.clone(),
                    current: external_failure.map(|_| false),
                    error: external_failure.cloned(),
                    ..State::new(phase)
                }
            }
        };
        let why = match (state.phase, &state.why) {
            ("waiting", None) => waits.map(str::to_owned),
            (_, why) => why.clone(),
        };
        told.tell(&State { why, ..state }, looked);
    }

    /// Notes the `crash` of a process, `crashed` or `hung` as printed, as an outcome for `wait`,
    /// with what follows it, `next`.
    fn note_ended(&mut self, crash: &Value, next: &Next) {
        // How much play the restart loses: the time since its snapshot was written.
        let lost = match next {
            Next::Start(Some(from)) => fs::metadata(&from.path)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|written| SystemTime::now().duration_since(written).ok()),
            _ => None,
        };
        let outcome = ended_outcome(crash, next, lost);
        match &mut self.patches {
            Some(patches) => patches.ended(outcome),
            None => self.note_external(outcome),
        }
    }

    fn note_external(&mut self, mut outcome: Value) {
        outcome["at"] = json!(runs::now_ms());
        if self.ended.len() == runs::MOST_KEPT {
            self.ended.remove(0);
        }
        self.ended.push(outcome);
    }

    /// No game ends until all final snapshots have succeeded. Neither a tick nor another
    /// author's edit can slip between a save and its quit.
    fn handoff(&mut self, games: &mut [Game], fresh: bool) -> Result<(), Failure> {
        if games.is_empty() {
            return self.check_fresh(fresh);
        }
        // Before revision 10 a single game could save and quit atomically. Peers need all
        // saves to succeed first. A fresh start needs the final unsaved check before quitting.
        if !fresh
            && let [game] = games
            && let Some(session) = &game.session
            && session.protocol.is_none_or(|revision| revision < 10)
        {
            let saved = snapshot(session, &self.peers[0].snapshot, true)?;
            self.note(0, game, Ok(saved));
            return Ok(());
        }
        let processes: Vec<_> = games.iter().map(Game::process).collect();
        let paths: Vec<_> = self
            .peers
            .iter()
            .map(|peer| peer.snapshot.clone())
            .collect();
        let mut saved = Vec::new();
        let prepared = prepare(&processes, &paths, &mut saved);
        // A deliberate wait for a large snapshot doesn't count toward a hang on failure.
        for game in games.iter_mut() {
            game.moved = Instant::now();
        }
        // A successful write replaced that peer's recovery file even if another peer failed.
        for (peer, taken) in saved {
            self.note(peer, &mut games[peer], Ok(taken));
        }
        let prepared = prepared?;
        self.check_fresh(fresh)?;
        // An unanswered quit may have ended the game already. Send both decisions before
        // resolving any lost answers. A committed exit must never trigger clean-exit cleanup.
        for peer in commit(prepared) {
            self.finish_quit(peer, &mut games[peer]);
        }
        Ok(())
    }

    fn check_fresh(&self, fresh: bool) -> Result<(), Failure> {
        let mut saved = self.peers.iter().filter_map(|peer| peer.latest.as_ref());
        if fresh && saved.any(|saved| saved.unsaved != Some(false)) {
            let message = "the game may have unsaved edits at restart. Save them with \
                           `gg scene save` or drop them with `gg rebuild --fresh --discard`";
            return Err(Failure::new(gg_api::codes::SCENE_UNSAVED, message));
        }
        Ok(())
    }

    /// A disconnect may have released a frame before its quit arrived. A peer still running
    /// must save again with its quit. An exited peer already has its prepared snapshot.
    fn finish_quit(&mut self, peer: usize, game: &mut Game) {
        let session = game.session.clone().expect("prepared a snapshot");
        let started = Instant::now();
        while let Ok(None) = game.child.try_wait() {
            let taken = snapshot(&session, &self.peers[peer].snapshot, true);
            if taken.is_ok() {
                self.note(peer, game, taken);
                break;
            }
            if !matches!(game.child.try_wait(), Ok(None)) {
                break;
            }
            // Only the ordinary hang policy can end an unresponsive process. If the game
            // answers but storage is unavailable, leave it running until it can save.
            let unresponsive = self
                .run
                .hang
                .is_some_and(|limit| started.elapsed() >= limit)
                && ping(&mut game.client, &session).is_none();
            self.note(peer, game, taken);
            if unresponsive {
                break;
            }
            thread::sleep(PING);
        }
    }

    /// A restart hides what the old processes warned of. Keep it for [`Patches::warned`].
    fn warnings(&self, games: &[Game]) -> Vec<(u32, Vec<Box<serde_json::value::RawValue>>)> {
        if self.patches.is_none() {
            return Vec::new();
        }
        let mut events = Vec::new();
        for game in games {
            if let Some(session) = &game.session
                && let Ok(mut client) = Client::connect(session, "gg", PULSE)
            {
                let warned = runs::read_events(&mut client, json!({"level": "warn"}));
                events.push((game.pid, warned));
            }
        }
        events
    }

    /// Whether `gg quit` asked the run to end ([`Told::asked_to_quit`]) as it waits for a rebuild.
    ///
    /// It counts only with no game and no build under way. A build under way would hold the quit
    /// until the build ends.
    fn asked_to_quit(&self, games: &[Game]) -> bool {
        let waits = games.is_empty()
            && (self.patches.as_ref()).is_none_or(|patches| patches.state(&[]).phase == "waiting");
        waits && (self.told.as_ref()).is_some_and(Told::asked_to_quit)
    }

    /// Ends the run as `gg quit` asked while it waits. No game is left to save the scene, so its
    /// unsaved edits are kept.
    fn quit_waiting(&mut self) -> Result<(), Failure> {
        event(&json!({"event": "quit", "why": QUIT_ASKED}));
        self.recover()?;
        self.finish_end(true);
        Ok(())
    }

    fn told(&self, state: State) {
        if let Some(told) = &self.told {
            told.tell(&state, runs::now_ms());
        }
    }

    /// Starts each peer from its snapshot in `froms`, or afresh. Copies the executable if it may
    /// have been rebuilt (without patches, always).
    fn start(&mut self, froms: Vec<Option<Snapshotted>>) -> Result<Vec<Game>, Failure> {
        let afresh = froms.iter().all(Option::is_none);
        let built = (self.patches.as_mut()).is_none_or(|patches| patches.starting(afresh));
        let games: Result<Vec<Game>, Failure> = froms
            .into_iter()
            .enumerate()
            .map(|(peer, from)| self.start_peer(peer, from, built))
            .collect();
        let games = games?;
        self.args = strip_restore(&self.args);
        Ok(games)
    }

    /// The arguments passed to peer `peer` when launching from `from`, if any.
    fn peer_args(&self, peer: usize, from: Option<&Snapshotted>) -> Vec<std::ffi::OsString> {
        let mut args: Vec<std::ffi::OsString> = self
            .args
            .iter()
            .chain(&self.peers[peer].args)
            .map(std::ffi::OsString::from)
            .collect();
        if let Some(from) = from {
            args.push(std::ffi::OsString::from("--restore"));
            args.push(from.path.as_os_str().to_owned());
        }
        args
    }

    /// Starts peer `peer` from `from`, or afresh. Copies the executable if `built`, runs the copy
    /// and prints `started`.
    fn start_peer(
        &mut self,
        peer: usize,
        from: Option<Snapshotted>,
        built: bool,
    ) -> Result<Game, Failure> {
        let them = &self.peers[peer];
        if built {
            copy(&self.exe, &them.copy)?;
        }
        let mut command = Command::new(&them.copy);
        command
            .args(self.peer_args(peer, from.as_ref()))
            .stdin(Stdio::piped())
            // gg's stdout is only JSON lines, so the game's own output goes to stderr.
            .stdout(io::stderr());
        let child = command.spawn().map_err(|error| failed(&them.copy, error))?;
        let pid = child.id();
        let restored =
            (from.as_ref()).map(|from| json!({"snapshot": from.path, "ticks": from.ticks}));
        let mut started = json!({
            "event": "started",
            "pid": pid,
            "exe": self.exe,
            "copy": them.copy,
            "restored": restored,
        });
        if self.peers.len() > 1 {
            started["player"] = json!(peer);
        }
        event(&started);
        let now = Instant::now();
        Ok(Game {
            child,
            pid,
            restored: from,
            session: None,
            client: None,
            frames: 0,
            launched: now,
            moved: now,
            pinged: now,
            waiting: None,
            loading: None,
            snapped: now,
            snapshotted: false,
            snapshotting: None,
        })
    }

    /// Looks after `game` for a turn of the loop.
    ///
    /// It finds the game's session once the game serves, warning if its API revision isn't gg's.
    /// It snapshots the game and pings it. Returns what happened, printed, if the game ended, or
    /// hung and was killed.
    fn tend(
        &mut self,
        peer: usize,
        game: &mut Game,
        rebuilt: bool,
    ) -> Result<Option<Happened>, Failure> {
        let ended = game.child.try_wait();
        if let Some(status) = ended.map_err(|error| failed(&self.peers[peer].copy, error))? {
            return Ok(Some(self.ended(peer, game, status)));
        }
        // A game started afresh refuses a snapshot until its first tick, which may come late if it
        // started paused. The next asks again, quietly. A restart's refused snapshot is still told.
        if let Some(taking) = &game.snapshotting
            && taking.is_finished()
            && let Some(taken) = game.landed()
            && !matches!(&taken, Err(failure) if failure.code == gg_api::codes::API_NOT_TICKED.as_str())
        {
            self.note(peer, game, taken);
        }
        if self.serves && game.session.is_none() {
            let pid = game.pid;
            let mut found = Session::list(&Session::dir(&self.dir)).into_iter();
            let found = found.find(|(_, session)| session.pid == pid);
            if let Some((file, session)) = found {
                let ms = millis(game.launched.elapsed());
                let mut serving = json!({
                    "event": "serving",
                    "pid": pid,
                    "app": session.app,
                    "address": session.address,
                    "session": file,
                    "project": session.project,
                    "log": session.log,
                    "ms": ms,
                });
                if cfg!(target_os = "macos") && ms >= SCANNED && !self.scan_told {
                    self.scan_told = true;
                    serving["hint"] = json!(SCAN_HINT);
                }
                event(&serving);
                game::warn_protocol(&file, &session);
                if peer == 0
                    && let Some(manifest) = session.project.clone()
                {
                    let session = session.clone();
                    thread::spawn(move || write_luau(&session, &manifest));
                }
                game.session = Some(session);
                self.served = true;
            }
        }
        let Some(session) = &game.session else {
            return Ok(None);
        };
        if self.restarts
            && !rebuilt
            && game.frames > 0
            && game.snapshotting.is_none()
            // A snapshot in a load waits for it: a game streaming as it plays may load often.
            && (game.waiting.as_deref()).is_none_or(|waiting| waiting == LOADING)
            && game.snapped.elapsed() >= self.run.snapshot
        {
            game.snapped = Instant::now();
            let (session, path) = (session.clone(), self.peers[peer].snapshot.clone());
            game.snapshotting = Some(thread::spawn(move || snapshot(&session, &path, false)));
        }
        if game.pinged.elapsed() < PING {
            return Ok(None);
        }
        game.pinged = Instant::now();
        // A ping that fails counts as frames that stopped.
        if let Some(pulse) = ping(&mut game.client, session) {
            let most = self.run.hang.map_or(STARTUP, |hang| STARTUP.max(hang));
            if going_on(&pulse, game.frames, &mut game.loading, most, Instant::now()) {
                if game.frames == 0 {
                    game.snapped = Instant::now();
                }
                game.frames = pulse.frames;
                game.moved = Instant::now();
            }
            game.waiting = pulse.waiting;
        }
        // `--hang 0` turns off hangs, including for a run that never runs a frame.
        let Some(hang) = self.run.hang else {
            return Ok(None);
        };
        let limit = hang_limit(game.frames, hang);
        if game.moved.elapsed() <= limit {
            return Ok(None);
        }
        let stacks = self.exe.with_file_name(format!("hung-{}.txt", game.pid));
        let stacks = sample_stacks(game.pid, &stacks).then_some(stacks);
        ops::kill_and_wait(&mut game.child);
        let (log, report) = self.remains(peer, game);
        let mut hung = json!({
            "event": "hung",
            "pid": game.pid,
            "frames": game.frames,
            "seconds": limit.as_secs(),
            "log": log,
            "errors": report.errors,
            "stacks": stacks,
        });
        if let Some(risk) = report.risk {
            hung["edits_at_risk"] = json!(risk);
        }
        event(&hung);
        self.crash = Some(hung);
        Ok(Some(game.failed(self.served)))
    }

    /// What happened as the process ended with `status`, printed.
    ///
    /// The game exited, crashed, or refused the snapshot it started from with a `snapshot.` error.
    /// A game that came to its own end logs `engine.perf`, and counts as exited at any status (1 if
    /// validation reported anything).
    fn ended(&mut self, peer: usize, game: &mut Game, status: ExitStatus) -> Happened {
        let (log, report) = self.remains(peer, game);
        let errors = report.errors;
        let refusal = |error: &Value| {
            (error["code"].as_str()).is_some_and(|code| code.starts_with("snapshot."))
        };
        if let Some(restored) = &game.restored
            && !status.success()
            && errors.iter().any(refusal)
        {
            event(&json!({
                "event": "refused",
                "pid": game.pid,
                "snapshot": restored.path,
                "log": log,
                "errors": errors,
            }));
            return Happened::Refused;
        }
        let own = status.success() || report.own_perf;
        let mut ended = json!({
            "event": if own { "exited" } else { "crashed" },
            "pid": game.pid,
            "status": status.code(),
            "log": log,
            "errors": errors,
        });
        if !own && let Some(risk) = report.risk {
            ended["edits_at_risk"] = json!(risk);
        }
        event(&ended);
        if own {
            Happened::Exited {
                clean: status.success(),
            }
        } else {
            self.crash = Some(ended);
            game.failed(self.served)
        }
    }

    /// Reads the ended game's log and removes its session file.
    ///
    /// A snapshot in flight counts if it was written first. If it failed, the end is why.
    fn remains(&mut self, peer: usize, game: &mut Game) -> (Option<PathBuf>, Report) {
        if let Some(Ok(taken)) = game.landed() {
            self.note(peer, game, Ok(taken));
        }
        let log = log(&self.dir, game.pid, game.session.as_ref());
        let report = log
            .as_deref()
            .map(|log| scan_log(log, game.pid, &self.peers[peer].snapshot))
            .unwrap_or_default();
        self.forget(game.pid);
        (log, report)
    }

    /// Removes the ended process `pid`'s session files. A process killed or aborted leaves its own,
    /// and a later process given its PID would be mistaken for it.
    fn forget(&self, pid: u32) {
        for (path, session) in Session::list(&Session::dir(&self.dir)) {
            if session.pid == pid {
                ops::remove_if_present(&path);
            }
        }
    }

    /// Starts all peers afresh after a refused restore or a requested fresh start.
    ///
    /// The next periodic snapshot would overwrite a refused world. Even a fresh start may have
    /// edits to keep if a peer resumed while its quit was retried.
    fn before_restart(&mut self, happened: &Happened, discard: bool) -> Result<(), Failure> {
        match happened {
            Happened::Rebuilt { fresh: true } if discard => {}
            Happened::Refused | Happened::Rebuilt { fresh: true } => self.recover()?,
            _ => return Ok(()),
        }
        for peer in &mut self.peers {
            peer.latest = None;
            ops::remove_if_present(&peer.snapshot);
        }
        Ok(())
    }

    /// Saves the latest unsaved world separately from every unanswered recovery.
    ///
    /// Only a final snapshot's answer says whether it has unsaved edits. For any other, its file
    /// does ([`holds_edits`]). Keep it when in doubt. A write failure must also bypass
    /// [`finish_end`](Self::finish_end), which removes snapshots on a clean exit.
    fn recover(&mut self) -> Result<(), Failure> {
        if self.peers.iter().all(|peer| peer.latest.is_none()) {
            // An interrupted restore with no replacement. Keep offering the original.
            self.restoring = None;
        }
        for peer in &self.peers {
            if let Some(latest) = &peer.latest {
                let read = || {
                    fs::read(&latest.path)
                        .ok()
                        .and_then(|file| holds_edits(&file))
                };
                if latest.unsaved.or_else(read) != Some(false) {
                    self.keep_peer(peer, latest)?;
                }
            }
        }
        Ok(())
    }

    fn keep_peer(&self, peer: &Peer, latest: &Snapshotted) -> Result<(), Failure> {
        let kept = keep(&peer.snapshot, &self.run.package).map_err(|error| {
            let message = format!(
                "can't keep the snapshot {} for recovery: {error}",
                peer.snapshot.display()
            );
            Failure::new(codes::GG_RECOVERY, message)
        })?;
        let restore = format!("-- --restore {}", kept.display());
        event(
            &json!({"event": "kept", "snapshot": kept, "ticks": latest.ticks,
                      "restore": restore, "why": KEPT}),
        );
        Ok(())
    }

    /// Stops `game`.
    ///
    /// - If the game serves, it asks the game to end once a snapshot in flight is done, snapshotted
    ///   first if `snapshot` ([`end`]). It kills the game if it hasn't ended within [`QUIT`].
    /// - If the game doesn't serve yet, it kills the game.
    /// - A game [`holding`] before it's asked, or while the snapshots wait, is killed at once. That
    ///   prints `killed` with the snapshot it restarts from, if any. What changed since is lost.
    fn stop(&mut self, peer: usize, game: &mut Game, snapshot: bool) -> Result<(), Failure> {
        let mut asked = None;
        match game.session.clone() {
            Some(session) => match self.ask_to_end(peer, game, &session, snapshot) {
                Ok(ended) => asked = ended,
                Err(waiting) => {
                    ops::kill_if_running(&mut game.child);
                    // Its connection closes as it ends, which ends the snapshot in flight too.
                    if let Some(Ok(taken)) = game.landed() {
                        self.note(peer, game, Ok(taken));
                    }
                    event(&killed(
                        game.pid,
                        &waiting,
                        self.peers[peer].latest.as_ref(),
                    ));
                }
            },
            None => {
                ops::kill_if_running(&mut game.child);
            }
        }
        let waited = wait(&mut game.child, QUIT);
        waited.map_err(|error| failed(&self.peers[peer].copy, error))?;
        // A snapshot whose answer didn't come or came too late may have been written before the
        // game ended.
        if let Some((taken, sent)) = asked {
            let path = &self.peers[peer].snapshot;
            let taken = taken.or_else(|failure| {
                let unanswered = [gg_api::codes::API_CLOSED, gg_api::codes::API_TIMEOUT]
                    .iter()
                    .any(|&code| code == *failure.code);
                (unanswered.then(|| written_since(path, sent)).flatten()).ok_or(failure)
            });
            self.note(peer, game, taken);
        }
        self.forget(game.pid);
        Ok(())
    }

    /// Asks `game` to end once the snapshot in flight is done, snapshotted first if `snapshot`
    /// ([`end`]).
    ///
    /// Returns what that snapshot gave, if asked, with when it was asked. The caller notes it once
    /// the game has ended.
    ///
    /// # Errors
    ///
    /// - What the game waits for, if [`holding`] before it's asked or while either snapshot waits.
    fn ask_to_end(
        &mut self,
        peer: usize,
        game: &mut Game,
        session: &Session,
        snapshot: bool,
    ) -> Result<Option<SnapshotAsked>, String> {
        if let Some(waiting) = holding(&mut game.client, session) {
            return Err(waiting);
        }
        if let Some(taking) = game.snapshotting.take() {
            let taken =
                awaiting(taking, &mut game.client, session).map_err(|(waiting, taking)| {
                    // Joined once the game's killed, which ends it.
                    game.snapshotting = Some(taking);
                    waiting
                })?;
            if let Some(taken) = taken {
                self.note(peer, game, taken);
            }
        }
        let path = snapshot.then(|| self.peers[peer].snapshot.clone());
        let (ending, sent) = (session.clone(), SystemTime::now());
        let ended = thread::spawn(move || end(&ending, path.as_deref()));
        let ended = awaiting(ended, &mut game.client, session).map_err(|(waiting, _)| waiting)?;
        Ok(ended.flatten().map(|taken| (taken, sent)))
    }

    /// A clean end removes the peers' snapshots and only the recovery this run took. Closing
    /// before any game serves, even with a `discard`, doesn't mean recovery succeeded.
    fn finish_end(&mut self, clean: bool) {
        if clean {
            for peer in &self.peers {
                ops::remove_if_present(&peer.snapshot);
            }
            if self.served
                && let Some(path) = self.restoring.take()
            {
                ops::remove_if_present(&path);
            }
        }
    }

    /// Notes a snapshot, which restarts start from, or its failure. A failure is printed unless
    /// the last failure had its code.
    fn note(&mut self, peer: usize, game: &mut Game, taken: Result<Snapshotted, Failure>) {
        match taken {
            Ok(taken) => {
                game.snapshotted = true;
                self.peers[peer].latest = Some(taken);
                self.failed = None;
            }
            Err(failure) => {
                if self.failed.as_ref() != Some(&failure.code) {
                    let error = json!({"code": failure.code, "message": failure.message});
                    event(&json!({"event": "snapshot_failed", "pid": game.pid, "error": error}));
                    self.failed = Some(failure.code);
                }
            }
        }
    }
}

impl Game {
    fn process(&self) -> Process<'_> {
        Process {
            pid: self.pid,
            session: self.session.as_ref(),
            waiting: self.waiting.as_deref(),
        }
    }

    /// The snapshot in flight's result, waiting for it. `None` if there's none, or its thread
    /// panicked.
    fn landed(&mut self) -> Option<Result<Snapshotted, Failure>> {
        self.snapshotting.take()?.join().ok()
    }

    fn failed(&self, served: bool) -> Happened {
        Happened::Failed {
            snapshotted: self.snapshotted,
            restored: self.restored.is_some(),
            served,
        }
    }
}

impl Drop for Game {
    /// Kills its process, so a run that fails while games run leaves none behind.
    ///
    /// For example, the joiner can't start after the host has. A reaped process is left alone,
    /// because std signals none.
    fn drop(&mut self) {
        ops::kill_and_wait(&mut self.child);
    }
}

/// `args` without `--restore <path>` or `--restore=<path>`, so restarts after the initial launch
/// don't silently reload a snapshot passed on the command line.
fn strip_restore(args: &[String]) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--restore" {
            iter.next();
        } else if arg.starts_with("--restore=") {
            continue;
        } else {
            kept.push(arg.clone());
        }
    }
    kept
}

/// What happened to a game. [`next`] says what follows.
enum Happened {
    /// It came to its own end (window closed, `quit` asked, frames ran out). `clean` if it exited
    /// cleanly, not with what validation reported.
    Exited { clean: bool },
    /// It crashed or hung. `snapshotted` if a snapshot was taken, `restored` if it started from
    /// one, `served` if a process of the run has served the API.
    Failed {
        snapshotted: bool,
        restored: bool,
        served: bool,
    },
    /// It refused the snapshot it started from.
    Refused,
    /// Its executable was rebuilt, and its process, if any, stopped. `fresh` if
    /// `gg rebuild --fresh` asked to start it afresh, without restoring a snapshot.
    Rebuilt { fresh: bool },
    /// gg's stdin closed (the embedding tool ended), and its processes stopped.
    Closed,
}

/// A snapshot asked of a game as it ended, and when it was asked.
///
/// The time tells a file written before the end from an older one, if the answer didn't come.
type SnapshotAsked = (Result<Snapshotted, Failure>, SystemTime);

/// What `gg run` does next.
#[derive(Debug, PartialEq)]
enum Next {
    /// Restarts from the snapshot, or afresh.
    Start(Option<Snapshotted>),
    /// Waits for a rebuild, for the reason given.
    Wait(&'static str),
    /// Ends, returning whether the game exited cleanly.
    End(bool),
}

/// What `gg run` does after `happened`, given the last successful snapshot, `latest`.
///
/// - A crash or hang restarts from the latest snapshot if one was taken (an interval of running
///   past the start). Otherwise the game would likely end the same way, so the run waits for a
///   rebuild.
/// - The run ends if none of the game's processes has served the API. Such a game can't be
///   snapshotted, nor told from one that never will, such as one given an argument it doesn't
///   take, which no rebuild changes.
/// - A rebuild restarts from the latest snapshot: the one taken as the game stopped, if that
///   succeeded. A rebuild `gg rebuild --fresh` asked for starts afresh.
/// - A refused snapshot starts afresh.
fn next(happened: Happened, latest: Option<&Snapshotted>, restarts: bool) -> Next {
    match happened {
        Happened::Exited { clean } => Next::End(clean),
        Happened::Closed => Next::End(true),
        Happened::Failed { served: false, .. } => Next::End(false),
        Happened::Failed { .. } if !restarts => Next::End(false),
        Happened::Failed { snapshotted, .. } if snapshotted => Next::Start(latest.cloned()),
        Happened::Failed { restored, .. } if restored => {
            Next::Wait("restored from a snapshot, it ended before taking another")
        }
        Happened::Failed { .. } => Next::Wait("it ended before its first snapshot"),
        Happened::Rebuilt { fresh: true } => Next::Start(None),
        Happened::Rebuilt { fresh: false } => Next::Start(latest.cloned()),
        Happened::Refused => Next::Start(None),
    }
}

/// The most errors of a crashed or hung process that its outcome keeps, the first logged.
const MOST_ERRORS: usize = 5;

/// The outcome `wait` lists for a process that crashed or hung, from its printed event `ended`.
///
/// It keeps the event's `event`, `pid`, `status` or `seconds`, `log`, `stacks`, and its first
/// [`MOST_ERRORS`] errors, with `errors_more` for the rest. It adds what follows, from `next`:
/// - `restored`: the snapshot the game restarts from, with its `ticks` and `lost_ms`, the play
///   since it was written, which is lost (`lost`). `null` if the game starts afresh.
/// - `waits`: why the run waits for a change to rebuild the game instead.
/// - `ended`: true if the run ends.
fn ended_outcome(ended: &Value, next: &Next, lost: Option<Duration>) -> Value {
    let mut outcome = json!({"event": ended["event"], "pid": ended["pid"], "log": ended["log"]});
    for field in ["status", "seconds", "stacks", "edits_at_risk"] {
        if let Some(value) = ended.get(field).filter(|value| !value.is_null()) {
            outcome[field] = value.clone();
        }
    }
    let errors = ended["errors"].as_array().map_or(&[][..], Vec::as_slice);
    outcome["errors"] = json!(&errors[..errors.len().min(MOST_ERRORS)]);
    if errors.len() > MOST_ERRORS {
        outcome["errors_more"] = json!(errors.len() - MOST_ERRORS);
    }
    match next {
        Next::Start(Some(from)) => {
            let lost_ms = lost.map(millis);
            outcome["restored"] =
                json!({"snapshot": from.path, "ticks": from.ticks, "lost_ms": lost_ms});
        }
        Next::Start(None) => outcome["restored"] = Value::Null,
        Next::Wait(why) => outcome["waits"] = json!(why),
        Next::End(_) => outcome["ended"] = json!(true),
    }
    outcome
}

/// A file's modified time and length. `None` while unreadable, such as while cargo replaces it.
pub(crate) type Stamp = Option<(SystemTime, u64)>;

fn stamp(exe: &Path) -> Stamp {
    fs::metadata(exe).ok().and_then(stamped)
}

pub(crate) fn stamped(metadata: fs::Metadata) -> Stamp {
    Some((metadata.modified().ok()?, metadata.len()))
}

/// Tells when an executable was rebuilt: once its stamp differs from the build's and has stayed
/// the same for [`SETTLE`].
struct Watch {
    /// The build last told of, or the first.
    built: Stamp,
    /// The stamp last seen, and when it was first seen.
    seen: Stamp,
    since: Instant,
}

impl Watch {
    fn new(built: Stamp, now: Instant) -> Self {
        Self {
            built,
            seen: built,
            since: now,
        }
    }

    /// Takes the executable's `stamp` at `now`, and returns whether it was rebuilt since it last
    /// said so. An unreadable stamp (a removed executable) isn't a build.
    fn rebuilt(&mut self, stamp: Stamp, now: Instant) -> bool {
        if stamp != self.seen {
            (self.seen, self.since) = (stamp, now);
        }
        let settled = now.duration_since(self.since) >= SETTLE;
        let rebuilt = stamp.is_some() && stamp != self.built && settled;
        if rebuilt {
            self.built = stamp;
        }
        rebuilt
    }
}

/// Where process `pid`'s `gg run` copies `exe` to run peer `peer` (the lone game is 0).
///
/// The copy sits beside `exe`, so what the game writes there stays put. It is named for the
/// process and peer, so each has its own: `gg-sandbox-running-42.exe`, or
/// `gg-shards-running-42-1.exe` for a joiner.
fn running_copy(exe: &Path, pid: u32, peer: usize) -> PathBuf {
    let mut name = exe.file_stem().unwrap_or_default().to_owned();
    name.push(format!("-running-{pid}"));
    if peer > 0 {
        name.push(format!("-{peer}"));
    }
    if let Some(extension) = exe.extension() {
        name.push(".");
        name.push(extension);
    }
    exe.with_file_name(name)
}

/// Removes the copies of `exe` that other processes' runs left, such as a killed run. A copy a
/// game runs from stays on Windows. Elsewhere, its run copies it again first.
fn remove_leftovers(exe: &Path, pid: u32) {
    let Some(dir) = exe.parent() else {
        return;
    };
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
    let prefix = format!("{stem}-running-");
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
            continue;
        };
        let theirs = rest
            .split(['.', '-'])
            .next()
            .and_then(|pid| pid.parse().ok());
        if let Some(theirs) = theirs.filter(|&theirs| theirs != pid)
            && (0..2).any(|peer| running_copy(exe, theirs, peer) == entry.path())
        {
            ops::remove_if_present(&entry.path());
        }
    }
}

/// On Windows, moves the executable this process runs from to `gg-running-<pid>.exe` beside it,
/// and puts a copy at its path, so cargo can rebuild gg meanwhile. Call it once per process.
///
/// Windows refuses to replace a running executable, but lets it be renamed. Does nothing on other
/// systems, or outside a cargo profile, as for an installed gg. First removes what other processes
/// moved aside and no longer run. If the move fails, warns `gg.aside` and runs on from the path.
///
/// `current_exe` still names the old path afterwards. Nothing needs the moved one: on Windows, dx
/// links patches, not gg ([`crate::dx::own_patches`]).
pub(crate) fn move_aside() {
    if !cfg!(windows) {
        return;
    }
    let (exe, moved) = match std::env::current_exe() {
        Ok(exe) => {
            let moved = move_aside_in(&exe, std::process::id());
            (exe, moved)
        }
        Err(error) => (PathBuf::new(), Err(error)),
    };
    if let Err(error) = moved {
        let message = format!(
            "can't move gg's executable aside, so cargo can't build gg while this gg runs: {error}"
        );
        crate::warn(codes::GG_ASIDE, &message, &exe);
    }
}

/// [`move_aside`]'s work for `exe` and `pid`. Moves nothing outside a cargo profile.
fn move_aside_in(exe: &Path, pid: u32) -> io::Result<()> {
    if game::own_target(exe).is_none() {
        return Ok(());
    }
    remove_leftovers(exe, pid);
    let (copying, moved) = (
        exe.with_file_name(format!("gg-copying-{pid}.exe")),
        running_copy(exe, pid, 0),
    );
    if let Err(error) = fs::copy(exe, &copying) {
        ops::remove_if_present(&copying);
        return Err(error);
    }
    if let Err(error) = fs::rename(exe, &moved) {
        ops::remove_if_present(&copying);
        return Err(error);
    }
    // Linked, not renamed: a rename replaces, so it could put this gg back over one cargo has just
    // built. gg's path is empty only until the link.
    let linked = match fs::hard_link(&copying, exe) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    };
    ops::remove_if_present(&copying);
    let Err(error) = linked else {
        return Ok(());
    };
    // Moved back, so gg isn't missing.
    match fs::rename(&moved, exe) {
        Ok(()) => Err(error),
        Err(back) => Err(io::Error::other(format!(
            "{error}, and gg is missing because it can't move back from {}: {back}",
            moved.display()
        ))),
    }
}

/// Keeps the newest edits that an earlier `gg run` of `run`'s package left in a snapshot in `dir`,
/// such as a killed run, for [`recoveries`] to list. Removes the other snapshots left.
///
/// They take the place of those kept so before, so they don't pile up. No snapshot is another run's
/// to start from, because no other run holds the lock. What `run` restores from stays where it is.
///
/// Warns `gg.recovery` if they can't be kept, and leaves them for the next run.
fn keep_left(dir: &Path, run: &Run) {
    let package = &run.package;
    let prefix = format!("{package}-");
    let mut edited = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let (name, path) = (entry.file_name(), entry.path());
        let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
            continue;
        };
        let theirs = rest
            .split(['.', '-'])
            .next()
            .and_then(|pid| pid.parse().ok());
        let peer = theirs.and_then(|theirs| {
            (0..2).find(|&peer| dir.join(snapshot_name(package, theirs, peer)) == path)
        });
        let Some(peer) = peer.filter(|_| !run.restores(&path)) else {
            continue;
        };
        let Ok(file) = fs::read(&path) else {
            continue;
        };
        if holds_edits(&file) == Some(true) {
            let written = entry.metadata().and_then(|meta| meta.modified()).ok();
            // A joiner's snapshot lacks the undo history that its host's has.
            edited.push((peer == 0, written, path));
        } else {
            ops::remove_if_present(&path);
        }
    }
    edited.sort_unstable();
    let Some((.., newest)) = edited.pop() else {
        return;
    };
    let left = dir.join(format!("{package}.left.recovery"));
    let kept = if run.restores(&left) {
        keep(&newest, package).map(drop)
    } else {
        retrying(|| fs::rename(&newest, &left))
    };
    if let Err(error) = kept {
        let message = format!("can't keep the edits an earlier run left for recovery: {error}");
        crate::warn(codes::GG_RECOVERY, &message, &newest);
        return;
    }
    for (.., older) in edited {
        ops::remove_if_present(&older);
    }
}

/// Whether the snapshot `file` may hold edits that its scenes' files lack. `None` if it isn't a
/// whole snapshot, which no game restores.
///
/// An edit marks its scene's `open` line until a save. The last such line is the world's as edited,
/// after a playing copy's. A scene that the game left with edits has a `kept` line, which doesn't
/// say whether it was saved since.
fn holds_edits(file: &[u8]) -> Option<bool> {
    if !file.starts_with(b"gg-snapshot ") || !file.ends_with(b"\nend\n") {
        return None;
    }
    let (mut rest, mut edited) = (file, false);
    while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
        let line = std::str::from_utf8(&rest[..end]).ok()?;
        rest = &rest[end + 1..];
        if line.starts_with("kept ") {
            return Some(true);
        }
        if line.starts_with("open ") {
            edited = line.ends_with(", Bool(true)])");
        }
        // A world's bytes and a line break follow its line. They may hold what reads as lines.
        if let Some(counts) = line.strip_prefix("world ") {
            let bytes: usize = counts.split(' ').next()?.parse().ok()?;
            rest = rest.get(bytes.checked_add(1)?..)?;
        }
    }
    Some(edited)
}

/// Copies executable `exe` to `to`, trying again for [`COPYING`] while it fails.
///
/// # Errors
///
/// - `gg.run` if it still can't
fn copy(exe: &Path, to: &Path) -> Result<(), Failure> {
    // Removed first, so the copy is a new file: macOS keeps the code signature it checked for a
    // file that ran, and kills what runs from it once it's written over
    // (https://golang.org/issue/54132).
    retrying(|| remove(to).and_then(|()| fs::copy(exe, to).map(drop))).map_err(|error| {
        let message = format!("can't copy {} to {}: {error}", exe.display(), to.display());
        Failure::new(codes::GG_RUN, message)
    })
}

/// Removes the file at `path`, if there's one.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// Does `what` until it succeeds, for at most [`COPYING`].
pub(crate) fn retrying(mut what: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let start = Instant::now();
    loop {
        match what() {
            Err(_) if start.elapsed() < COPYING => thread::sleep(Duration::from_millis(100)),
            done => return done,
        }
    }
}

/// Writes the Luau definitions of `session`'s game beside its project's `manifest`, as `gg types
/// --luau` does, telling only a failure.
fn write_luau(session: &Session, manifest: &Path) {
    let written = Client::connect(session, "gg", SNAPSHOT)
        .and_then(|mut client| crate::luau::write(&mut client, manifest));
    if let Err(error) = written {
        let error = json!({"code": error.code, "message": error.message});
        event(&json!({"event": "luau_failed", "pid": session.pid, "error": error}));
    }
}

/// Saves the game, ending it only after the write succeeds if `quit`.
fn snapshot(session: &Session, path: &Path, quit: bool) -> Result<Snapshotted, Failure> {
    let path = Some(path.to_owned());
    Client::connect(session, "gg", SNAPSHOT)?.call_as(
        "snapshot",
        Snapshot {
            path,
            quit,
            prepare: false,
        },
    )
}

fn prepare_peer(
    game: Process<'_>,
    path: &Path,
    start: Instant,
) -> Result<(Client, Snapshotted), Failure> {
    let Some(session) = game.session else {
        return Err(Failure::new(codes::GG_BUILD, "the game isn't serving yet"));
    };
    if game.waiting.is_some_and(blocks_snapshot) {
        return Err(Failure::new(
            codes::GG_BUILD,
            "the game is waiting for the user and can't take a snapshot",
        ));
    }
    let mut client = Client::connect(session, "gg", PULSE)?;
    let left = SNAPSHOT.saturating_sub(start.elapsed());
    if left.is_zero() {
        return Err(Failure::new(
            gg_api::codes::API_TIMEOUT,
            "the peers took too long to connect for a snapshot",
        ));
    }
    client.set_timeout(Some(left))?;
    let params = Snapshot {
        path: Some(path.to_owned()),
        quit: false,
        prepare: true,
    };
    let saved: Snapshotted = client.call_as("snapshot", params)?;
    if saved.path != path {
        return Err(Failure::new(
            gg_api::codes::API_PROTOCOL,
            "the game saved a different snapshot",
        ));
    }
    client.set_timeout(Some(PULSE))?;
    Ok((client, saved))
}

/// Saves every peer in parallel. Each holds its frame until this connection asks it to quit.
/// Dropping the connections on any failure releases the peers with their worlds intact.
pub(crate) fn prepare(
    games: &[Process],
    paths: &[PathBuf],
    saved: &mut Vec<(usize, Snapshotted)>,
) -> Result<Vec<Client>, Failure> {
    if games.len() != paths.len() {
        return Err(Failure::new(codes::GG_BUILD, "missing peer snapshot paths"));
    }
    let start = Instant::now();
    let prepared = thread::scope(|scope| {
        let saving: Vec<_> = games
            .iter()
            .zip(paths)
            .map(|(&game, path)| scope.spawn(move || prepare_peer(game, path, start)))
            .collect();
        let mut clients = Vec::new();
        let mut failed = None;
        for (peer, job) in saving.into_iter().enumerate() {
            match job.join().unwrap_or_else(|_| {
                Err(Failure::new(
                    codes::GG_BUILD,
                    "the snapshot thread panicked",
                ))
            }) {
                Ok((client, taken)) => {
                    saved.push((peer, taken));
                    clients.push(client);
                }
                Err(error) => {
                    failed.get_or_insert(error);
                }
            }
        }
        failed.map_or(Ok(clients), Err)
    })?;
    // Each peer holds for 75 seconds after writing. Leave room to deliver both decisions.
    if start.elapsed() > SNAPSHOT {
        return Err(Failure::new(
            gg_api::codes::API_TIMEOUT,
            "the peers took too long to prepare their snapshots",
        ));
    }
    Ok(prepared)
}

/// Returns the peers whose exits need confirmation.
fn commit(prepared: Vec<Client>) -> Vec<usize> {
    prepared
        .into_iter()
        .enumerate()
        .filter_map(|(peer, mut client)| client.call("quit", Value::Null).is_err().then_some(peer))
        .collect()
}

/// Asks the game to end, snapshotted at `path` first if given, as one request.
///
/// A request in between would apply and be lost as the game restarts from the snapshot. Returns
/// the snapshot's result, if asked. A snapshot the game didn't take (before its first tick) leaves
/// it running, so it's then asked only to quit.
fn end(session: &Session, path: Option<&Path>) -> Option<Result<Snapshotted, Failure>> {
    let taken = path.map(|path| snapshot(session, path, true));
    if !matches!(taken, Some(Ok(_)))
        && let Ok(mut client) = Client::connect(session, "gg", PULSE)
    {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the game may have gone, and stop kills it if it stays"
        )]
        let _ = client.call("quit", Value::Null);
    }
    taken
}

/// What `taking`, a thread asking the game for something, gives, or `None` if it panicked.
///
/// Pings the game through `client` every [`PING`] meanwhile.
///
/// # Errors
///
/// - What the game waits for, with the thread, if the game comes to be [`holding`]. The thread
///   would only wait it out.
fn awaiting<T>(
    taking: JoinHandle<T>,
    client: &mut Option<Client>,
    session: &Session,
) -> Result<Option<T>, (String, JoinHandle<T>)> {
    let mut pinged = Instant::now();
    while !taking.is_finished() {
        if pinged.elapsed() >= PING {
            pinged = Instant::now();
            if let Some(waiting) = holding(client, session) {
                return Err((waiting, taking));
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(taking.join().ok())
}

/// The `killed` event of process `pid`, killed as it waited for `waiting`. It restarts from
/// `latest`, or afresh without one.
fn killed(pid: u32, waiting: &str, latest: Option<&Snapshotted>) -> Value {
    let from = latest.map(|latest| json!({"snapshot": latest.path, "ticks": latest.ticks}));
    let lost = match latest {
        Some(_) => "what changed in it after its last snapshot, `from`, is lost",
        None => "it has no snapshot, so what changed in it is lost, and it starts afresh",
    };
    json!({
        "event": "killed",
        "pid": pid,
        "waiting": waiting,
        "from": from,
        "why": format!(
            "it waits where it can't answer a snapshot or a quit, which would only wait out their \
             time; {lost}"
        ),
    })
}

/// The snapshot at `path`, if written whole since `since`, such as by a game that ended without
/// answering.
///
/// Its living entities are its first `world` line's count, or for a file whose worlds are text
/// (`gg-snapshot 2`), its `row` lines before what follows the world.
pub(crate) fn written_since(path: &Path, since: SystemTime) -> Option<Snapshotted> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.modified().ok()? < since {
        return None;
    }
    let file = fs::read(path).ok()?;
    if !file.starts_with(b"gg-snapshot ") || !file.ends_with(b"\nend\n") {
        return None;
    }
    let (mut ticks, mut rows, mut counted) = (None, 0, None);
    let mut rest = &file[..];
    while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
        let line = std::str::from_utf8(&rest[..end]).ok()?;
        rest = &rest[end + 1..];
        if ["stopped", "paused", "end"].contains(&line) || line.starts_with("edited ") {
            break;
        }
        if let Some(count) = line.strip_prefix("ticks ") {
            ticks = Some(count.parse().ok()?);
        }
        rows += usize::from(line.starts_with("row "));
        // The run's world line: `world`, its byte count and its living entities' count.
        if let Some(counts) = line.strip_prefix("world ") {
            let (_, entities) = counts.split_once(' ')?;
            counted = Some(entities.parse().ok()?);
            break;
        }
    }
    Some(Snapshotted {
        path: path.to_owned(),
        ticks: ticks?,
        entities: counted.unwrap_or(rows),
        bytes: metadata.len(),
        unsaved: None,
    })
}

/// What the game waits for, if it holds its main thread so only its connections' threads answer.
///
/// That is a breakpoint, a file dialog, or the window menu Windows runs. `None` for anything else,
/// such as a minimized window, which answers between frames.
fn holding(client: &mut Option<Client>, session: &Session) -> Option<String> {
    let waiting = ping(client, session)?.waiting?;
    blocks_snapshot(&waiting).then_some(waiting)
}

pub(crate) fn blocks_snapshot(waiting: &str) -> bool {
    matches!(waiting, "breakpoint" | "dialog" | "menu")
}

/// Whether `pulse`, answered at `now`, shows a game that had run `frames` frames going on.
///
/// The game goes on if it runs more frames, waits for the user, or loads for at most `most` since
/// `loading`. `loading` is when it was first seen loading, which this keeps. A load isn't the
/// user's doing: one that outlasts `most` counts as stopped frames, and so as a hang once they
/// outlast [`hang_limit`]. Each pulse while it loads counts as a move, so the frame that follows
/// has the whole limit.
fn going_on(
    pulse: &Pulse,
    frames: u64,
    loading: &mut Option<Instant>,
    most: Duration,
    now: Instant,
) -> bool {
    let loads = pulse.waiting.as_deref() == Some(LOADING);
    *loading = loads.then(|| loading.unwrap_or(now));
    let waits = pulse.waiting.is_some() && !loads;
    let within = loading.is_some_and(|since| now.duration_since(since) <= most);
    pulse.frames != frames || waits || within
}

/// How long frames may stop before a game is hung, given `hang`. Before its first frame (`frames`
/// 0), the limit is [`STARTUP`] if that is longer.
fn hang_limit(frames: u64, hang: Duration) -> Duration {
    if frames == 0 { STARTUP.max(hang) } else { hang }
}

/// The game's pulse through `client`, reconnected once it breaks. `None` if no answer in time.
fn ping(client: &mut Option<Client>, session: &Session) -> Option<Pulse> {
    if client.is_none() {
        *client = Client::connect(session, "gg", PULSE).ok();
    }
    let pulse = client.as_mut()?.call_as("ping", Value::Null);
    if pulse.is_err() {
        *client = None;
    }
    pulse.ok()
}

/// Process `pid`'s JSON log: its session's, if it served the API, else the one named for it.
fn log(dir: &Path, pid: u32, session: Option<&Session>) -> Option<PathBuf> {
    let named = session.and_then(|session| session.log.clone());
    named.or_else(|| game::log_of(&dir.join("logs"), pid))
}

/// What a game's log says about its end. Only a run that ended itself logs `engine.perf`.
#[derive(Default)]
struct Report {
    errors: Vec<Value>,
    own_perf: bool,
    risk: Option<EditsAtRisk>,
}

/// Scans `log` in one pass. Only writes of the supervisor's own `snapshot` cover its edits.
///
/// The game can accept edits while the snapshot writes, even at the same tick. Compare each
/// edit's number with what the snapshot took, regardless of when the write finished.
fn scan_log(log: &Path, pid: u32, snapshot: &Path) -> Report {
    let mut report = Report::default();
    let mut latest = VecDeque::new();
    let mut through = 0;
    game::each_event(
        log,
        |line| {
            line.contains("ERROR")
                || line.contains(events::ENGINE_PERF)
                || line.contains(events::API_APPLIED)
                || line.contains(events::API_SNAPSHOTTED)
                || line.contains("\\u")
        },
        |event| {
            let code = event.get("code").and_then(Value::as_str);
            if code == Some(events::ENGINE_PERF) {
                report.own_perf = true;
            }
            if event.get("level").and_then(Value::as_str) == Some("ERROR") {
                report.errors.push(game::trimmed(event));
            } else if code == Some(events::API_SNAPSHOTTED)
                && event.get("path").and_then(Value::as_str).map(Path::new) == Some(snapshot)
                && let Some(n) = event.get("through").and_then(Value::as_u64)
            {
                through = n;
            } else if code == Some(events::API_APPLIED)
                && let Ok(edit) = serde_json::from_value::<AcceptedEdit>(Value::Object(event))
            {
                if latest.len() == 20 {
                    latest.pop_front();
                }
                latest.push_back(edit);
            }
        },
    );
    if let Some(last) = latest.back().map(|edit| edit.edit)
        && last > through
    {
        report.risk = Some(EditsAtRisk {
            pid,
            first: through + 1,
            last,
            latest: latest
                .into_iter()
                .filter(|edit| edit.edit > through)
                .collect(),
        });
    }
    report
}

fn failed(exe: &Path, error: std::io::Error) -> Failure {
    Failure::new(
        codes::GG_RUN,
        format!("can't run {}: {error}", exe.display()),
    )
}

/// Builds `check`'s package, runs it headless for its frames without the tool API, and prints a
/// line of JSON.
///
/// The line holds the exit status, warnings, errors and `engine.perf`'s frame times. Returns
/// whether the game passed: exited cleanly, in time, with no error and a complete log.
/// [`warn_settings`] warns first, without failing.
///
/// # Errors
///
/// Fails like [`check_game`] and [`warn_settings`], and with:
/// - `gg.build` if the package doesn't build
/// - `gg.run` if the game can't start or be waited for
pub(crate) fn check(check: &Check) -> Result<bool, Failure> {
    check_game(&check.package, check.project.as_ref())?;
    let dir = check.project.as_ref().map(Scope::dir);
    let package = build::package(&check.package, dir)?;
    warn_settings(&package, dir)?;
    let exe = build::build(&package.binary, release(check.release), dir)?.exe;
    let frames = check.frames.to_string();
    let logs = exe.parent().unwrap_or(Path::new(".")).join("logs");
    let before = game::logs_in(&logs);
    // Its console repeats its JSON log, read below. Its stdin closes as gg ends, ending it.
    let mut child = Command::new(&exe)
        .args([
            "--headless",
            "--frames",
            &frames,
            "--no-api",
            "--supervised",
        ])
        .args(&check.args)
        // A filter could hide an error but still pass the frame times.
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| failed(&exe, error))?;
    let pid = child.id();
    let status = wait(&mut child, check.timeout).map_err(|error| failed(&exe, error))?;
    let code = status.and_then(|status| status.code());
    let report = CheckLog::read(game::new_log(&logs, before, pid));
    let passed = report.passed(code);
    let checked = json!({
        "package": check.package,
        "bin": package.binary.name,
        "exe": exe,
        "pid": pid,
        "requested_frames": check.frames,
        "passed": passed,
        "status": code,
        "timed_out": status.is_none(),
        "log": report.path,
        "log_issue": report.issue,
        "perf": report.perf,
        "warnings": report.warnings,
        "errors": report.errors,
    });
    event(&checked);
    Ok(passed)
}

/// A check keeps diagnostics even if the log is incomplete.
#[derive(Default)]
struct CheckLog {
    path: Option<PathBuf>,
    issue: Option<String>,
    perf: Value,
    warnings: Vec<Value>,
    errors: Vec<Value>,
}

impl CheckLog {
    fn read(log: Result<PathBuf, String>) -> Self {
        let mut report = Self::default();
        let path = match log {
            Ok(path) => path,
            Err(issue) => {
                report.issue = Some(issue);
                return report;
            }
        };
        let intact = game::each_event(
            &path,
            |_| true,
            |event| {
                let code = event.get("code").and_then(Value::as_str);
                if code == Some(gg_core::codes::LOG_FULL.as_str()) {
                    report.issue = Some("the log reached its size limit".to_owned());
                }
                match event.get("level").and_then(Value::as_str) {
                    Some("ERROR") => report.errors.push(game::trimmed(event)),
                    Some("WARN") => report.warnings.push(game::trimmed(event)),
                    Some("INFO") if code == Some(events::ENGINE_PERF) => {
                        if !report.perf.is_null() {
                            report.issue = Some("several engine.perf events".to_owned());
                        }
                        report.perf = game::trimmed(event);
                    }
                    Some("INFO" | "DEBUG" | "TRACE") => {}
                    _ => report.issue = Some("invalid log event level".to_owned()),
                }
            },
        );
        report.path = Some(path);
        if !intact {
            report.issue = Some("unreadable, invalid or incomplete log".to_owned());
        } else if report.issue.is_none() && !report.perf["frames"].is_u64() {
            report.issue = Some("missing engine.perf frame count".to_owned());
        }
        report
    }

    fn passed(&self, code: Option<i32>) -> bool {
        code == Some(0) && self.issue.is_none() && self.errors.is_empty()
    }
}

/// Warns `gg.settings`, on stderr, of each setting of `package` that isn't the engine's.
///
/// The engine is the one the package builds against ([`settings::drifts`]). It finds clippy.toml
/// like clippy does (`CLIPPY_CONF_DIR`, else the package's directory), and rust-toolchain.toml
/// like rustup does (the directory cargo runs in). A package against no engine has nothing to warn
/// of.
///
/// # Errors
///
/// - `gg.run` if gg can't tell its working directory
fn warn_settings(package: &build::Package, dir: Option<&Path>) -> Result<(), Failure> {
    let Some(engine) = &package.engine else {
        return Ok(());
    };
    let crate_dir = (package.manifest.parent()).expect("cargo names a manifest by its file's path");
    let clippy_from =
        std::env::var_os("CLIPPY_CONF_DIR").map_or(crate_dir.to_owned(), PathBuf::from);
    let cargo_dir = match dir {
        Some(dir) => dir.to_owned(),
        None => std::env::current_dir().map_err(|error| {
            Failure::new(
                codes::GG_RUN,
                format!("can't tell gg's working directory: {error}"),
            )
        })?,
    };
    for drift in settings::drifts(&clippy_from, &cargo_dir, engine) {
        crate::warn(codes::GG_SETTINGS, &drift.message, &drift.path);
    }
    Ok(())
}

fn release(release: bool) -> &'static [&'static str] {
    if release { &["--release"] } else { &[] }
}

/// The manifest of the project whose game `run` runs.
///
/// The run's state names it for gg's other commands to find. It is the scope's manifest, if the
/// scope's game is the package. Otherwise it is the one beside the package's own manifest, if that
/// project's game is the package, such as for `gg run <game>` from the workspace's root.
fn project_of(run: &Run) -> Option<PathBuf> {
    project_of_in(run, run.dir())
}

/// [`project_of`], running cargo in `dir` when `run` names no matching scope.
fn project_of_in(run: &Run, dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(scope) = &run.project
        && scope.game == run.package
    {
        return Some(scope.manifest.clone());
    }
    let package = build::package(&run.package, dir).ok()?;
    let dir = package.manifest.parent()?;
    let project = gg_api::Project::read(dir).ok()?;
    (project.game == run.package).then(|| dir.join(gg_api::Project::FILE))
}

/// Checks that `package`, if it's `project`'s game, is the package beside the project's manifest.
pub(crate) fn check_game(package: &str, project: Option<&Scope>) -> Result<(), Failure> {
    match project {
        Some(scope) if scope.game == package => build::check_project(scope),
        _ => Ok(()),
    }
}

/// Waits at most `timeout` for `child` to end. Past that, it kills `child` and returns `None`.
fn wait(child: &mut Child, timeout: Duration) -> std::io::Result<Option<ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if start.elapsed() > timeout {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// The longest a hung game's stacks take to sample before it's killed anyway.
const SAMPLING: Duration = Duration::from_secs(10);

/// Writes where each of process `pid`'s threads is to `path`, as the platform's sampler sees it.
///
/// The sampler is `sample` on macOS, and `gdb` on Linux where it's installed and may attach.
/// Returns whether it wrote the stacks. A hang's stacks say what it waits on, which its log can't.
fn sample_stacks(pid: u32, path: &Path) -> bool {
    let pid = pid.to_string();
    let mut command = if cfg!(target_os = "macos") {
        let mut sample = Command::new("/usr/bin/sample");
        sample
            .args([pid.as_str(), "1", "-mayDie", "-file"])
            .arg(path);
        sample.stdout(Stdio::null());
        sample
    } else if cfg!(target_os = "linux") {
        let Ok(file) = fs::File::create(path) else {
            return false;
        };
        let mut gdb = Command::new("gdb");
        gdb.args(["-p", &pid, "-batch", "-ex", "thread apply all bt"]);
        gdb.stdout(file);
        gdb
    } else {
        return false;
    };
    let Ok(mut sampler) = command.stdin(Stdio::null()).stderr(Stdio::null()).spawn() else {
        ops::remove_if_present(path);
        return false;
    };
    let started = Instant::now();
    let done = loop {
        match sampler.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() < SAMPLING => thread::sleep(Duration::from_millis(50)),
            _ => {
                ops::kill_and_wait(&mut sampler);
                break false;
            }
        }
    };
    let written = done && fs::metadata(path).is_ok_and(|file| file.len() > 0);
    if !written {
        ops::remove_if_present(path);
    }
    written
}

#[cfg(test)]
pub(crate) use tests::faking;

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str], snapshot: u64) -> Run {
        Run {
            package: "sandbox".to_owned(),
            project: None,
            release: false,
            patches: true,
            hang: Some(Duration::from_secs(10)),
            snapshot: Duration::from_secs(snapshot),
            peers: 1,
            embedded: false,
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
        }
    }

    /// A temporary folder removed as it drops.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("gg-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("a temp folder");
            Self(dir)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
            fs::write(path, text).expect("the file");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A run names the project whose game it runs, for gg's other commands run there to find.
    ///
    /// Given by package from outside, such as from the workspace's root, the project is the one
    /// beside the package's manifest. A package that's no project's game names none.
    #[test]
    fn a_run_names_its_games_project_wherever_it_starts() {
        let workspace = TempDir::new("project-of");
        workspace.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"lantern\", \"tool\"]\nresolver = \"2\"\n",
        );
        workspace.write(
            "lantern/Cargo.toml",
            "[package]\nname = \"lantern\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        workspace.write("lantern/src/main.rs", "fn main() {}\n");
        workspace.write(
            "lantern/project.ron",
            "(\n    game: \"lantern\",\n    assets: \".\",\n    scenes: [\"scenes\"],\n    \
             start: \"scenes/main.ron\",\n)\n",
        );
        workspace.write(
            "tool/Cargo.toml",
            "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        workspace.write("tool/src/main.rs", "fn main() {}\n");

        let lantern = Run {
            package: "lantern".to_owned(),
            ..run(&[], 5)
        };
        let manifest = project_of_in(&lantern, Some(&workspace.0)).expect("the fixture's project");
        assert!(
            manifest.ends_with(Path::new("lantern").join(gg_api::Project::FILE)),
            "{manifest:?}"
        );
        assert_eq!(
            fs::canonicalize(&manifest).expect("manifest"),
            fs::canonicalize(workspace.0.join("lantern/project.ron")).expect("expected"),
        );

        let inside = Run {
            project: Some(Scope {
                manifest: manifest.clone(),
                game: "lantern".to_owned(),
            }),
            ..lantern
        };
        assert_eq!(project_of(&inside), Some(manifest.clone()));

        let from_tool = Run {
            package: "lantern".to_owned(),
            project: Some(Scope {
                manifest: workspace.0.join("tool/project.ron"),
                game: "other".to_owned(),
            }),
            ..run(&[], 5)
        };
        assert_eq!(project_of(&from_tool), Some(manifest));

        let tool = Run {
            package: "tool".to_owned(),
            ..run(&[], 5)
        };
        assert_eq!(project_of_in(&tool, Some(&workspace.0)), None);
    }

    /// Two peers are given one host's key, a file of its own for each `gg run`, which only the user
    /// reads. A lone game is given none.
    #[test]
    fn two_peers_are_given_their_host_s_key() {
        let dir = std::env::temp_dir().join(format!("gg-peers-key-{}", std::process::id()));
        let key = dir.join("shards.key");
        assert_eq!(
            peers_args(1, &key).expect("a game's"),
            [Vec::<String>::new()]
        );
        assert!(!key.exists(), "a lone game's key");
        let [host, join] =
            <[_; 2]>::try_from(peers_args(2, &key).expect("the peers'")).expect("two");
        assert_eq!((host[0].as_str(), join[0].as_str()), ("--host", "--join"));
        assert_eq!(&host[1..], &join[1..]);
        assert_eq!(host[2..], ["--key", key.to_str().expect("UTF-8")]);
        let read = || fs::read_to_string(&key).expect("the key");
        let made = read();
        let digits = made.strip_suffix('\n').expect("a line");
        assert!(digits.len() == 64 && digits.bytes().all(|digit| digit.is_ascii_hexdigit()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&key).expect("the key").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        }
        peers_args(2, &key).expect("the peers'");
        assert_ne!(read(), made, "a run's own");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A game goes on while its frames count, while it waits for the user, and while it loads.
    ///
    /// Once a load outlasts its most, the game's stopped frames count toward a hang. A pulse after
    /// a load, with frames not yet counted on, finds the game went on a moment ago. Before its
    /// first frame it has [`STARTUP`], or `--hang`'s if longer.
    #[test]
    fn a_game_goes_on_while_it_loads_for_as_long_as_a_start() {
        let pulse = |frames, waiting: Option<&str>| Pulse {
            frames,
            waiting: waiting.map(str::to_owned),
        };
        let (start, most) = (Instant::now(), STARTUP);
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut loading = None;
        let mut going = |frames, waiting, seconds| {
            going_on(&pulse(frames, waiting), 10, &mut loading, most, at(seconds))
        };
        assert!(going(11, None, 0));
        assert!(!going(10, None, 1));
        assert!(going(10, Some("dialog"), 2));
        assert!(going(10, Some("breakpoint"), 3));
        assert!(going(10, Some(LOADING), 4));
        assert!(going(10, Some(LOADING), 4 + 120));
        assert!(
            !going(10, Some(LOADING), 4 + 121),
            "the load outlasted its most"
        );
        assert!(!going(10, None, 130));
        assert!(going(10, Some(LOADING), 131), "a new load");
        assert!(
            !going(10, None, 132),
            "the frame after it hasn't counted yet"
        );
        assert_eq!(loading, None);
        let hang = Duration::from_secs(10);
        assert_eq!(hang_limit(10, hang), hang);
        assert_eq!(hang_limit(0, hang), STARTUP);
        assert_eq!(
            hang_limit(0, Duration::from_secs(300)),
            Duration::from_secs(300)
        );
    }

    #[test]
    fn restarts_are_off_for_runs_without_snapshots_or_the_api_or_that_record() {
        assert!(run(&["--vsync", "--recorded"], 5).restarts());
        assert!(!run(&[], 0).restarts());
        for args in [
            &["--record", "run.recording"][..],
            &["--record=run.recording"],
            &["--replay", "run.recording"],
            &["--no-api"],
        ] {
            assert!(!run(args, 5).restarts(), "{args:?}");
        }
        assert!(!run(&["--replay=run.recording"], 5).serves());
    }

    #[test]
    fn patches_are_off_for_release_builds_and_runs_without_restarts() {
        assert_eq!(run(&["--vsync"], 5).unpatched(), None);
        let unpatched = [
            Run {
                patches: false,
                ..run(&[], 5)
            },
            Run {
                release: true,
                ..run(&[], 5)
            },
            run(&[], 0),
            run(&["--no-api"], 5),
            run(&["--record", "run.recording"], 5),
        ];
        for run in unpatched {
            assert!(run.unpatched().is_some(), "{:?}", run.args);
        }
    }

    #[test]
    fn the_copy_that_runs_is_beside_the_executable() {
        let copy = running_copy(Path::new("target/debug/gg-sandbox.exe"), 42, 0);
        assert_eq!(copy, Path::new("target/debug/gg-sandbox-running-42.exe"));
        let copy = running_copy(Path::new("target/debug/gg-sandbox"), 42, 0);
        assert_eq!(copy, Path::new("target/debug/gg-sandbox-running-42"));
        let copy = running_copy(Path::new("target/debug/gg-shards.exe"), 42, 1);
        assert_eq!(copy, Path::new("target/debug/gg-shards-running-42-1.exe"));
        assert_eq!(snapshot_name("shards", 42, 1), "shards-42-1.snapshot");
    }

    #[test]
    fn a_game_dropped_kills_its_process() {
        // Runs for a minute regardless of its stdin, so closing stdin wouldn't end it.
        #[cfg(windows)]
        let mut command = Command::new("ping");
        #[cfg(windows)]
        command.args(["-n", "60", "127.0.0.1"]);
        #[cfg(not(windows))]
        let mut command = Command::new("sleep");
        #[cfg(not(windows))]
        command.arg("60");
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().expect("it starts");
        let mut output = child.stdout.take().expect("piped");
        let (pid, now) = (child.id(), Instant::now());
        drop(Game {
            child,
            pid,
            restored: None,
            session: None,
            client: None,
            frames: 0,
            launched: now,
            moved: now,
            pinged: now,
            waiting: None,
            loading: None,
            snapped: now,
            snapshotted: false,
            snapshotting: None,
        });
        let _ = io::copy(&mut output, &mut io::sink());
        assert!(now.elapsed() < Duration::from_secs(30), "it ran on");
    }

    #[test]
    fn a_check_needs_its_complete_log_even_when_the_game_exits_cleanly() {
        let path =
            std::env::temp_dir().join(format!("gg-check-report-{}.jsonl", std::process::id()));
        let _ = fs::remove_file(&path);
        assert!(!CheckLog::read(Err("missing".into())).passed(Some(0)));
        assert!(!CheckLog::read(Ok(path.clone())).passed(Some(0)));
        let perf = "{\"level\":\"INFO\",\"code\":\"engine.perf\",\"frames\":1}\n";
        let read = |text: &str| {
            fs::write(&path, text).expect("log");
            CheckLog::read(Ok(path.clone()))
        };
        let clean = read(&format!("{{\"level\":\"WARN\"}}\n{perf}"));
        assert!(clean.passed(Some(0)));
        assert!(!clean.passed(None));
        assert!(!clean.passed(Some(1)));
        assert_eq!(clean.warnings.len(), 1);
        let error = read(&format!("{{\"level\":\"ERROR\"}}\n{perf}"));
        assert!(!error.passed(Some(0)));
        assert_eq!(error.errors.len(), 1);
        assert!(!read("").passed(Some(0)));
        for broken in [
            "not JSON\n",
            "{}",
            "{}\n",
            "{\"level\":\"WARN\",\"code\":\"log.full\"}\n",
            perf,
        ] {
            let report = read(&format!("{perf}{broken}"));
            assert!(!report.passed(Some(0)), "{broken}");
            assert!(report.issue.is_some());
        }
        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_run_that_logged_its_frame_times_ended_itself() {
        let dir = std::env::temp_dir().join(format!("gg-ended-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        let (ended, crashed) = (dir.join("ended.jsonl"), dir.join("crashed.jsonl"));
        let info = r#"{"timestamp":"t","level":"INFO","message":"frame"}"#;
        let error = r#"{"timestamp":"t","level":"ERROR","code":"engine.validation","fields":{}}"#;
        let perf = r#"{"timestamp":"t","level":"INFO","code":"engine.perf","fields":{}}"#;
        fs::write(&ended, format!("{info}\n{perf}\n{error}\n")).expect("written");
        fs::write(&crashed, format!("{info}\n{error}\n{{\"level\":\"ERROR\"")).expect("written");
        let ended = scan_log(&ended, 1, &dir);
        let crashed = scan_log(&crashed, 2, &dir);
        let _ = fs::remove_dir_all(&dir);
        assert!(ended.own_perf && !crashed.own_perf);
        let want = vec![json!({"level": "ERROR", "code": "engine.validation", "fields": {}})];
        assert_eq!(ended.errors, want);
        assert_eq!(crashed.errors, want);
    }

    #[test]
    fn a_crash_reports_edits_since_the_supervised_snapshot_even_at_the_same_tick() {
        let path = std::env::temp_dir().join(format!("gg-receipts-{}.jsonl", std::process::id()));
        let edit = |edit: u64, author: &str| {
            json!({"code": events::API_APPLIED, "edit": edit, "author": author, "ticks": 42,
                "operation": "set `Spin.speed` of 1122334455667788", "count": 1, "play": false})
        };
        let saved = |path: &str, through: u64| json!({"code": events::API_SNAPSHOTTED, "path": path, "through": through});
        let snapshot = "game.snapshot";
        let read = |lines: &[Value]| {
            let lines: String = lines.iter().map(|line| format!("{line}\n")).collect();
            fs::write(&path, lines).expect("log written");
            scan_log(&path, 7, Path::new(snapshot)).risk
        };
        let mut lines = vec![
            edit(1, "one"),
            edit(2, "two"),
            // The first snapshot's write finished after the second edit applied.
            saved(snapshot, 1),
            saved("manual.snapshot", 2),
            edit(3, "one"),
            json!({"level": "ERROR", "code": "snapshot.file", "path": snapshot}),
        ];
        let risk = read(&lines).expect("edits may be lost");
        assert_eq!((risk.pid, risk.first, risk.last), (7, 2, 3));
        assert_eq!(risk.latest.len(), 2);
        assert_eq!(risk.latest[0].author, "two");
        assert_eq!(risk.latest[1].author, "one");
        let crash = json!({"event": "crashed", "pid": 7, "edits_at_risk": risk});
        let outcome = ended_outcome(&crash, &Next::Wait("rebuilding"), None);
        assert_eq!(outcome["edits_at_risk"], crash["edits_at_risk"]);
        lines.push(saved(snapshot, 3));
        assert!(read(&lines).is_none());
        lines.extend((4..=40).map(|n| edit(n, "one")));
        let risk = read(&lines).expect("new edits");
        assert_eq!((risk.first, risk.last, risk.latest.len()), (4, 40, 20));
        assert_eq!(risk.latest[0].edit, 21);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_run_removes_the_copies_others_left() {
        let dir = std::env::temp_dir().join(format!("gg-leftovers-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        let exe = dir.join("gg-sandbox.exe");
        let names = [
            "gg-sandbox-running-7.exe",
            "gg-sandbox-running-7-1.exe",
            "gg-sandbox-running-42.exe",
            "gg-sandbox-running-42-1.exe",
            "gg-editor-running-7.exe",
            "gg-sandbox-running-7.exe.bak",
            "gg-sandbox.exe",
        ];
        for name in names {
            fs::write(dir.join(name), b"").expect("written");
        }
        remove_leftovers(&exe, 42);
        let left: Vec<bool> = names.iter().map(|name| dir.join(name).exists()).collect();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(left, [false, false, true, true, true, true, true]);
    }

    #[test]
    fn moving_aside_frees_a_profile_executable_only() {
        let dir = std::env::temp_dir().join(format!("gg-aside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (debug, installed) = (dir.join("target").join("debug"), dir.join("bin"));
        for folder in [&debug.join("deps"), &installed] {
            fs::create_dir_all(folder).expect("a directory");
        }
        let outside = installed.join("gg.exe");
        fs::write(&outside, b"installed").expect("written");
        move_aside_in(&outside, 42).expect("nothing moved");
        assert_eq!(fs::read_dir(&installed).expect("listed").count(), 1);

        let exe = debug.join("gg.exe");
        fs::write(&exe, b"old").expect("written");
        fs::write(debug.join("gg-running-7.exe"), b"older").expect("written");
        move_aside_in(&exe, 42).expect("moved");
        let copied = fs::read(&exe).expect("copied");
        // Written in place, so a hard link to the moved file would change it too.
        fs::write(&exe, b"rebuilt").expect("written");
        let kept = fs::read(debug.join("gg-running-42.exe")).expect("moved");
        let mut left: Vec<String> = (fs::read_dir(&debug).expect("listed").flatten())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!((copied, kept), (b"old".to_vec(), b"old".to_vec()));
        assert_eq!(left, ["deps", "gg-running-42.exe", "gg.exe"]);
    }

    /// A killed run's edits are offered, the newest ones alone. A snapshot without edits goes, and
    /// takes the place of none. The one this run restores stays for it.
    #[test]
    fn a_run_offers_the_newest_edits_that_others_left() {
        let dir = TempDir::new("snapshots-left");
        let left = |name: &str, ticks: u64, edits: &str| {
            let kept = if edits == "kept" { "kept {}\n" } else { "" };
            let edited = if edits == "open" { ", Bool(true)" } else { "" };
            // The playing copy's scene stays marked after a save. Its world's bytes may read as a
            // line that says so.
            let copy = "open List([None, List([]), Bool(true)])\n";
            let text = format!(
                "gg-snapshot 3\napp Sandbox\nticks {ticks}\n{kept}{copy}world 1 1\n\x01\n\
                 edited 9 0 0\nopen List([None, List([]){edited}])\nworld {} 1\n{copy}\nend\n",
                copy.len()
            );
            dir.write(name, &text);
            let file = fs::File::options().write(true).open(dir.0.join(name));
            let at = SystemTime::UNIX_EPOCH + Duration::from_secs(ticks);
            file.and_then(|file| file.set_modified(at)).expect("dated");
        };
        let offered = || -> Vec<String> {
            let texts = recoveries(&dir.0, "sandbox").into_iter();
            let texts = texts.map(|(_, path)| fs::read_to_string(path).expect("offered"));
            texts
                .map(|text| text.lines().nth(2).expect("its ticks").to_owned())
                .collect()
        };
        let exists = |name: &str| dir.0.join(name).exists();
        dir.write("foxball-7.snapshot", "another game");
        dir.write("sandbox-7.snapshot.tmp", "partial");
        dir.write("sandbox-notes.txt", "notes");
        left("sandbox-7.snapshot", 10, "open");
        left("sandbox-42.snapshot", 20, "open");
        // A joiner's snapshot lacks its host's undo history.
        left("sandbox-42-1.snapshot", 21, "open");
        left("sandbox-50.snapshot", 30, "none");
        dir.write("sandbox-51.snapshot", "gg-snapshot 3\ncut short");
        keep_left(&dir.0, &run(&[], 5));
        assert_eq!(offered(), ["ticks 20"]);
        for gone in ["7", "42", "42-1", "50", "51"] {
            assert!(!exists(&format!("sandbox-{gone}.snapshot")), "{gone}");
        }
        for other in [
            "foxball-7.snapshot",
            "sandbox-7.snapshot.tmp",
            "sandbox-notes.txt",
        ] {
            assert!(exists(other), "{other}");
        }

        left("sandbox-60.snapshot", 40, "none");
        keep_left(&dir.0, &run(&[], 5));
        assert_eq!(offered(), ["ticks 20"], "no edits take no edits' place");
        left("sandbox-61.snapshot", 50, "kept");
        keep_left(&dir.0, &run(&[], 5));
        assert_eq!(offered(), ["ticks 50"], "they don't pile up");

        let chosen = recoveries(&dir.0, "sandbox").remove(0).1;
        let restore = |path: &Path| run(&["--restore", path.to_str().expect("UTF-8")], 5);
        left("sandbox-62.snapshot", 60, "open");
        keep_left(&dir.0, &restore(&chosen));
        assert_eq!(offered(), ["ticks 60", "ticks 50"]);
        left("sandbox-63.snapshot", 70, "open");
        keep_left(&dir.0, &restore(&dir.0.join("sandbox-63.snapshot")));
        assert!(exists("sandbox-63.snapshot"));
    }

    /// No game is left to save the scene, so its edits outlast a quit. A recovery that never ran
    /// to a snapshot does too.
    #[test]
    fn a_quit_while_the_run_waits_keeps_unsaved_edits() {
        let dir = TempDir::new("quit-waiting");
        let plain = run(&[], 5);
        let mut waiting = embedded(&plain, &dir.0);
        latest(&mut waiting, "edits", None);
        waiting.quit_waiting().expect("kept");
        assert!(!waiting.peers[0].snapshot.exists());
        let kept = recoveries(&dir.0, "sandbox");
        assert_eq!(kept.len(), 1);
        let path = &kept[0].1;
        assert_eq!(fs::read_to_string(path).unwrap(), "edits");
        let given = run(&["--restore", path.to_str().unwrap()], 5);
        embedded(&given, &dir.0).quit_waiting().expect("ended");
        assert!(path.exists());

        let mut waiting = embedded(&plain, &dir.0);
        let unedited = "gg-snapshot 3\nopen List([None, List([])])\nworld 1 0\n\x01\nend\n";
        latest(&mut waiting, unedited, None);
        waiting.quit_waiting().expect("ended");
        assert_eq!(recoveries(&dir.0, "sandbox").len(), 1, "it had no edits");
    }

    /// An embedded run with at most one snapshot, before the editor's interruption.
    fn embedded<'a>(run: &'a Run, dir: &Path) -> Supervisor<'a> {
        let restoring = recoveries(dir, &run.package)
            .into_iter()
            .map(|(_, path)| path)
            .find(|path| run.restores(path));
        Supervisor {
            run,
            args: run.args.clone(),
            restoring,
            exe: dir.join("gg-sandbox"),
            peers: vec![Peer {
                args: Vec::new(),
                copy: dir.join("gg-sandbox-running"),
                snapshot: dir.join("sandbox-1.snapshot"),
                latest: None,
            }],
            dir: dir.to_owned(),
            serves: true,
            restarts: true,
            served: true,
            scan_told: false,
            failed: None,
            patches: None,
            closed: None,
            told: None,
            crash: None,
            ended: Vec::new(),
        }
    }

    fn latest(supervisor: &mut Supervisor, edits: &str, unsaved: Option<bool>) {
        let peer = &mut supervisor.peers[0];
        fs::write(&peer.snapshot, edits).expect("snapshot");
        peer.latest = Some(Snapshotted {
            path: peer.snapshot.clone(),
            ticks: 300,
            entities: 7,
            bytes: edits.len() as u64,
            unsaved,
        });
    }

    /// A second crash can come during play, before the first ping or while rebuilding with no
    /// game to answer. All unanswered edits stay separately recoverable.
    #[test]
    fn successive_interruptions_keep_each_unsaved_world() {
        let dir = TempDir::new("recovery");
        let run = run(&[], 5);
        let kept = || recoveries(&dir.0, "sandbox");
        for (edits, unsaved) in [
            ("first", Some(true)),
            ("during a rebuild", None),
            ("answered", Some(true)),
            ("already saved", Some(false)),
        ] {
            let mut supervisor = embedded(&run, &dir.0);
            latest(&mut supervisor, edits, unsaved);
            supervisor.recover().expect("kept");
            supervisor.finish_end(true);
        }
        dir.write("sandbox2.recovery", "another game");
        dir.write("sandbox.notes.recovery", "notes");
        dir.write("sandbox.1.recovery.tmp", "partial");
        dir.write("sandbox.restoring", "interrupted by the old editor");
        let mut offered: Vec<_> = kept()
            .iter()
            .map(|(_, path)| fs::read_to_string(path).expect("offered"))
            .collect();
        offered.sort();
        assert_eq!(
            offered,
            [
                "answered",
                "during a rebuild",
                "first",
                "interrupted by the old editor"
            ]
        );
        assert!(kept().is_sorted_by(|a, b| a.0 >= b.0));
        keep_left(&dir.0, &run);
        assert_eq!(kept().len(), 4);
    }

    #[test]
    fn a_refused_world_survives_the_next_snapshot_and_clean_exit() {
        let dir = TempDir::new("refused");
        let run = run(&[], 5);
        let mut supervisor = embedded(&run, &dir.0);
        latest(&mut supervisor, "unpublished", Some(true));
        supervisor
            .before_restart(&Happened::Refused, false)
            .unwrap();
        assert!(supervisor.peers[0].latest.is_none());
        latest(&mut supervisor, "new build", Some(false));
        supervisor.finish_end(true);
        let kept = recoveries(&dir.0, "sandbox");
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read_to_string(&kept[0].1).unwrap(), "unpublished");
    }

    /// An interrupted recovery leaves the selected world in place. Once a replacement is safe,
    /// only the selected recovery is consumed, including for a noncanonical path.
    #[test]
    fn only_a_successful_restore_consumes_a_selected_recovery() {
        let dir = TempDir::new("restored");
        dir.write("sandbox.recovery", "older");
        dir.write("sandbox.1.recovery", "chosen");
        dir.write("other.snapshot", "manual");
        let chosen = dir.0.join("sandbox.1.recovery");
        let older = dir.0.join("sandbox.recovery");
        let manual = dir.0.join("other.snapshot");
        let path = dir
            .0
            .join("..")
            .join(dir.0.file_name().unwrap())
            .join("sandbox.1.recovery");
        let joined = format!("--restore={}", path.display());
        let given = run(&["--restore", older.to_str().unwrap(), &joined], 5);
        let mut restoring = embedded(&given, &dir.0);
        assert_eq!(restoring.restoring, Some(chosen.clone()));
        restoring.served = false;
        restoring.finish_end(true);
        assert!(chosen.exists(), "closed during launch");
        let mut restoring = embedded(&given, &dir.0);
        restoring.recover().expect("interrupted before a snapshot");
        restoring.finish_end(true);
        assert!(chosen.exists());
        let mut restoring = embedded(&given, &dir.0);
        latest(&mut restoring, "during restore", Some(true));
        restoring.finish_end(false);
        assert!(chosen.exists(), "abnormal exit");
        restoring.recover().expect("new recovery");
        restoring.finish_end(true);
        assert!(!chosen.exists());
        assert_eq!(fs::read_to_string(&older).unwrap(), "older");
        let kept = recoveries(&dir.0, "sandbox");
        assert_eq!(kept.len(), 2);
        assert!(
            kept.iter()
                .any(|(_, path)| fs::read_to_string(path).unwrap() == "during restore")
        );

        let other = run(&[&joined, "--restore", manual.to_str().unwrap()], 5);
        let mut unrelated = embedded(&other, &dir.0);
        unrelated.finish_end(true);
        assert!(manual.exists(), "a manual snapshot stays");
        let given = run(&["--restore", older.to_str().unwrap()], 5);
        let mut discarded = embedded(&given, &dir.0);
        discarded.finish_end(true);
        assert!(!older.exists(), "discard after restore");
        assert_eq!(recoveries(&dir.0, "sandbox").len(), 1);
    }

    #[test]
    fn an_executable_is_rebuilt_once_its_change_has_settled() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let stamp =
            |modified, len| Some((SystemTime::UNIX_EPOCH + Duration::from_secs(modified), len));
        let mut watch = Watch::new(stamp(1, 100), start);
        assert!(!watch.rebuilt(stamp(1, 100), at(5000)), "unchanged");
        // Settled a second after its last change, and told of once.
        assert!(!watch.rebuilt(stamp(2, 50), at(5100)));
        assert!(!watch.rebuilt(stamp(2, 120), at(5600)));
        assert!(!watch.rebuilt(stamp(2, 120), at(6500)));
        assert!(watch.rebuilt(stamp(2, 120), at(6600)));
        assert!(!watch.rebuilt(stamp(2, 120), at(9000)));
        // Missing while replaced isn't a build, however long.
        assert!(!watch.rebuilt(None, at(10_000)));
        assert!(!watch.rebuilt(None, at(12_000)));
        assert!(!watch.rebuilt(stamp(3, 120), at(12_100)));
        assert!(watch.rebuilt(stamp(3, 120), at(13_100)));
    }

    #[test]
    fn a_second_run_of_a_game_is_refused_until_the_first_ends() {
        let dir = std::env::temp_dir().join(format!("gg-run-lock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gg-run-shards.lock");
        let first = lock_at(&path, "shards").expect("the first run's lock");
        let refused = lock_at(&path, "shards").err().map(|failure| failure.code);
        assert_eq!(refused.as_deref(), Some(codes::GG_RUNNING.as_str()));
        drop(first);
        // Another test's spawn holds copies of every open file, `first`'s too, until it execs
        // (posix_spawn on macOS and Linux): the lock comes free then.
        let deadline = Instant::now() + Duration::from_secs(10);
        let again = loop {
            let again = lock_at(&path, "shards").map(drop);
            let held = matches!(&again, Err(failure) if failure.code == codes::GG_RUNNING.as_str());
            if !held || Instant::now() >= deadline {
                break again;
            }
            thread::sleep(Duration::from_millis(10));
        };
        let _ = fs::remove_dir_all(&dir);
        again.expect("the lock, once the first run has ended");
    }

    /// Each request a fake game was asked: method and parameters.
    type Asked = Arc<std::sync::Mutex<Vec<(String, Value)>>>;

    /// What a fake game says it waits for; a test may change it.
    type Waits = Arc<std::sync::Mutex<Option<&'static str>>>;

    /// How a fake game answers `snapshot`.
    #[derive(Clone, Copy)]
    enum Snapshots {
        Taken,
        LostQuit,
        /// With `api.not_ticked`.
        Refused,
        /// Never, like a game whose main thread a breakpoint holds.
        Never,
    }

    /// Like [`faking_with`], waiting for `waiting` for good.
    pub(crate) fn faking(waiting: Option<&'static str>, snapshots: bool) -> (Session, Asked) {
        let snapshots = if snapshots {
            Snapshots::Taken
        } else {
            Snapshots::Refused
        };
        faking_with(Arc::new(waiting.into()), snapshots)
    }

    /// Serves the tool API on the loopback as a game would, a thread per connection.
    ///
    /// It answers `ping` with what `waits` says at the time, `snapshot` as `snapshots` says, and
    /// anything else with `{}`. Returns its session and what it's asked.
    fn faking_with(waits: Waits, snapshots: Snapshots) -> (Session, Asked) {
        use std::io::{BufReader, Write as _};

        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("its address");
        let asked = Asked::default();
        let noting = asked.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (noting, waits) = (noting.clone(), waits.clone());
                thread::spawn(move || {
                    let mut writer = stream.try_clone().expect("a writer");
                    let mut reader = BufReader::new(stream);
                    while let Ok(Some(line)) = gg_api::read_line(&mut reader) {
                        let request: gg_api::Request =
                            serde_json::from_str(&line).expect("a request");
                        let (method, params) = (request.method.as_str(), &request.params);
                        noting
                            .lock()
                            .expect("noted")
                            .push((method.to_owned(), params.clone()));
                        let refused =
                            Failure::new(gg_api::codes::API_NOT_TICKED, "it hasn't ticked");
                        let answer = match method {
                            "hello" => {
                                let nonce = params["nonce"].as_str().expect("a nonce");
                                let challenge =
                                    gg_api::Challenge::new("t", nonce).expect("a challenge");
                                Ok(serde_json::to_string(&challenge).expect("JSON"))
                            }
                            "prove" => {
                                Ok(r#"{"app":"Sandbox","pid":1,"engine":"0.1.0","log":null}"#
                                    .to_owned())
                            }
                            "ping" => {
                                let waiting = *waits.lock().expect("set");
                                Ok(json!({"frames": 3, "waiting": waiting}).to_string())
                            }
                            "snapshot" => match snapshots {
                                Snapshots::Taken | Snapshots::LostQuit => Ok(json!({
                                    "path": params["path"],
                                    "ticks": 3,
                                    "entities": 1,
                                    "bytes": 10,
                                })
                                .to_string()),
                                Snapshots::Refused => Err(&refused),
                                Snapshots::Never => {
                                    thread::sleep(Duration::from_secs(120));
                                    return;
                                }
                            },
                            "quit" if matches!(snapshots, Snapshots::LostQuit) => return,
                            _ => Ok("{}".to_owned()),
                        };
                        let answer = answer
                            .as_ref()
                            .map(String::as_str)
                            .map_err(|&failure| failure);
                        let line = gg_api::answer_line(request.id, answer);
                        if writer.write_all(line.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let session = Session {
            app: "Sandbox".to_owned(),
            pid: 1,
            address,
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0,
            player: None,
            project: None,
            protocol: Some(gg_api::PROTOCOL),
            hot: false,
            cold: None,
        };
        (session, asked)
    }

    /// The methods asked, except `hello` and `prove`, each with whether it asked to quit.
    fn methods(asked: &Asked) -> Vec<(String, bool)> {
        let asked = asked.lock().expect("noted");
        let asked =
            (asked.iter()).filter(|(method, _)| !matches!(method.as_str(), "hello" | "prove"));
        let quits = |params: &Value| params["quit"].as_bool().unwrap_or(false);
        asked
            .map(|(method, params)| (method.clone(), quits(params)))
            .collect()
    }

    /// The first peer can close after receiving its quit. The second must still commit.
    #[test]
    fn a_lost_quit_answer_does_not_cancel_the_other_peers_restart() {
        let (host, first) = faking_with(Arc::default(), Snapshots::LostQuit);
        let (joiner, second) = faking(None, true);
        let games = [&host, &joiner].map(|session| Process {
            pid: session.pid,
            session: Some(session),
            waiting: None,
        });
        let paths = ["host", "joiner"].map(|file| std::env::temp_dir().join(file));
        let prepared = prepare(&games, &paths, &mut Vec::new()).expect("both saved");
        assert_eq!(commit(prepared), [0]);
        for asked in [first, second] {
            assert_eq!(
                methods(&asked),
                [("snapshot".into(), false), ("quit".into(), false)]
            );
            let asked = asked.lock().unwrap();
            assert!(
                asked
                    .iter()
                    .any(|(method, params)| method == "snapshot" && params["prepare"] == true)
            );
        }
    }

    /// A fresh start must recheck the snapshot even if the CLI saw a clean scene before building.
    #[test]
    fn a_fresh_restart_refuses_unsaved_or_unknown_changes_at_handoff() {
        let dir = TempDir::new("fresh-at-handoff");
        let run = run(&[], 5);
        let mut supervisor = embedded(&run, &dir.0);
        for unsaved in [Some(true), None, Some(false)] {
            latest(&mut supervisor, "after the request", unsaved);
            let checked = supervisor
                .handoff(&mut [], true)
                .map_err(|error| error.code);
            if unsaved == Some(false) {
                checked.expect("the scene was saved");
            } else {
                assert_eq!(checked.unwrap_err(), "scene.unsaved");
            }
            supervisor
                .handoff(&mut [], false)
                .expect("restores the world");
            assert!(supervisor.peers[0].snapshot.exists());
        }
    }

    /// Snapshot and quit are one request, so no edit lands between them to be lost. A refused
    /// snapshot is followed by only a quit, and so is a stop without a snapshot.
    #[test]
    fn a_game_is_snapshotted_and_quits_in_one_request() {
        let path = std::env::temp_dir().join("gg-ends.snapshot");
        let (session, asked) = faking(None, true);
        let taken = end(&session, Some(&path)).map(|taken| taken.map(|taken| taken.path));
        assert_eq!(taken, Some(Ok(path.clone())));
        assert_eq!(methods(&asked), [("snapshot".to_owned(), true)]);
        let (session, asked) = faking(None, false);
        let refused = end(&session, Some(&path)).map(|taken| taken.map_err(|failure| failure.code));
        assert_eq!(
            refused,
            Some(Err(gg_api::codes::API_NOT_TICKED.as_str().to_owned()))
        );
        let both = [("snapshot".to_owned(), true), ("quit".to_owned(), false)];
        assert_eq!(methods(&asked), both);
        let (session, asked) = faking(None, true);
        assert!(end(&session, None).is_none());
        assert_eq!(methods(&asked), [("quit".to_owned(), false)]);
    }

    /// A breakpoint, file dialog or window menu holds the main thread, which answers neither a
    /// snapshot nor a quit. A minimized or idle game doesn't hold it.
    #[test]
    fn a_game_waiting_where_it_cant_answer_is_told_apart() {
        for (waiting, holds) in [
            (Some("breakpoint"), true),
            (Some("dialog"), true),
            (Some("menu"), true),
            (Some("minimized"), false),
            (None, false),
        ] {
            let (session, _) = faking(waiting, true);
            let held = holding(&mut None, &session);
            assert_eq!(held.is_some(), holds, "{waiting:?}");
        }
        // A game that doesn't answer a ping, such as an ended one, isn't held.
        let (mut gone, _) = faking(None, true);
        gone.address = "127.0.0.1:1".parse().expect("an address");
        assert_eq!(holding(&mut None, &gone), None);
    }

    #[test]
    fn a_breakpoint_hit_while_a_snapshot_waits_ends_the_wait() {
        let waits = Waits::default();
        let (session, _) = faking_with(waits.clone(), Snapshots::Never);
        let path = std::env::temp_dir().join("gg-held.snapshot");
        let ending = session.clone();
        let asked = thread::spawn(move || end(&ending, Some(&path)));
        let start = Instant::now();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            *waits.lock().expect("set") = Some("breakpoint");
        });
        let held = awaiting(asked, &mut None, &session)
            .err()
            .map(|(waiting, _)| waiting);
        assert_eq!(held.as_deref(), Some("breakpoint"));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "it waited it out"
        );
    }

    /// The snapshot in flight is joined and noted as the one it restarts from, which `killed`
    /// names.
    #[test]
    fn a_game_held_at_a_breakpoint_is_killed_as_its_stopped() {
        let dir = std::env::temp_dir().join(format!("gg-killed-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        #[cfg(windows)]
        let mut command = Command::new("ping");
        #[cfg(windows)]
        command.args(["-n", "60", "127.0.0.1"]);
        #[cfg(not(windows))]
        let mut command = Command::new("sleep");
        #[cfg(not(windows))]
        command.arg("60");
        let child = command.stdin(Stdio::piped()).spawn().expect("it starts");
        let (session, asked) = faking(Some("breakpoint"), true);
        let latest = Snapshotted {
            unsaved: None,
            path: dir.join("sandbox-1.snapshot"),
            ticks: 300,
            entities: 7,
            bytes: 4096,
        };
        let taken = latest.clone();
        let (pid, now) = (child.id(), Instant::now());
        let mut game = Game {
            child,
            pid,
            restored: None,
            session: Some(session),
            client: None,
            frames: 3,
            launched: now,
            moved: now,
            pinged: now,
            waiting: None,
            loading: None,
            snapped: now,
            snapshotted: false,
            snapshotting: Some(thread::spawn(move || Ok(taken))),
        };
        let run = run(&[], 5);
        let mut supervisor = Supervisor {
            run: &run,
            args: run.args.clone(),
            restoring: None,
            exe: dir.join("gg-sandbox"),
            peers: vec![Peer {
                args: Vec::new(),
                copy: dir.join("gg-sandbox-running"),
                snapshot: latest.path.clone(),
                latest: None,
            }],
            dir: dir.clone(),
            serves: true,
            restarts: true,
            served: true,
            scan_told: false,
            failed: None,
            patches: None,
            closed: None,
            told: None,
            crash: None,
            ended: Vec::new(),
        };
        let stopped = supervisor.stop(0, &mut game, true);
        let ended = game.child.try_wait().expect("waited for");
        let _ = fs::remove_dir_all(&dir);
        stopped.expect("stopped");
        assert!(ended.is_some(), "killed");
        assert!(
            now.elapsed() < Duration::from_secs(20),
            "it waited out its time"
        );
        assert!(game.snapshotting.is_none() && game.snapshotted);
        assert_eq!(supervisor.peers[0].latest.as_ref(), Some(&latest));
        let calls = methods(&asked);
        let pings = calls.iter().all(|(method, _)| method == "ping");
        assert!(!calls.is_empty() && pings, "expected pings, got {calls:?}");
        let event = killed(pid, "breakpoint", Some(&latest));
        assert_eq!(
            event["from"],
            json!({"snapshot": latest.path, "ticks": 300})
        );
        assert_eq!(killed(pid, "menu", None)["from"], Value::Null);
    }

    #[test]
    fn a_snapshot_written_since_it_was_asked_counts_unanswered() {
        let dir = std::env::temp_dir().join(format!("gg-written-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a directory");
        let path = dir.join("sandbox-1.snapshot");
        let before = SystemTime::now() - Duration::from_secs(60);
        let text = "gg-snapshot 2\napp Sandbox\nengine 0.1.0\nlayers\nticks 42\nhash 0 0\n\
                    table Transform\nrow 1 a ()\nrow 2 b ()\nstopped\npaused\nend\n";
        fs::write(&path, text).expect("written");
        let whole = written_since(&path, before);
        let late = written_since(&path, SystemTime::now() + Duration::from_secs(60));
        fs::write(&path, &text[..text.len() - 4]).expect("written");
        let cut = written_since(&path, before);
        // A world's bytes may hold what reads as lines, which aren't counted.
        let mut packed = b"gg-snapshot 3\napp Sandbox\nticks 43\nworld 11 3\n".to_vec();
        packed.extend_from_slice(b"\x01\nrow 5\nend\n\nedited 9 0 0\nworld 1 7\n\x00\nend\n");
        fs::write(&path, &packed).expect("written");
        let bytes = written_since(&path, before);
        let _ = fs::remove_dir_all(&dir);
        let whole = whole.expect("whole");
        assert_eq!((whole.ticks, whole.entities), (42, 2));
        assert!(late.is_none() && cut.is_none());
        let bytes = bytes.expect("whole");
        assert_eq!((bytes.ticks, bytes.entities), (43, 3));
    }

    #[test]
    fn a_game_starts_again_from_its_latest_snapshot_or_waits_for_a_rebuild() {
        let latest = Snapshotted {
            unsaved: None,
            path: PathBuf::from("sandbox-1.snapshot"),
            ticks: 300,
            entities: 7,
            bytes: 4096,
        };
        let from_latest = Next::Start(Some(latest.clone()));
        let failed = |snapshotted, restored| Happened::Failed {
            snapshotted,
            restored,
            served: true,
        };
        // Its own end ends the run, clean or not. A crash or hang ends it only with restarts off,
        // or if no process ever served.
        for (restarts, clean) in [(true, true), (true, false), (false, true)] {
            assert_eq!(
                next(Happened::Exited { clean }, Some(&latest), restarts),
                Next::End(clean)
            );
        }
        assert_eq!(
            next(failed(true, false), Some(&latest), false),
            Next::End(false)
        );
        let unserved = Happened::Failed {
            snapshotted: false,
            restored: false,
            served: false,
        };
        assert_eq!(next(unserved, None, true), Next::End(false));
        // After a snapshot of it, from the latest.
        assert_eq!(next(failed(true, true), Some(&latest), true), from_latest);
        // Before one, it waits for a rebuild, regardless of what an earlier process took.
        for restored in [false, true] {
            let waits = next(failed(false, restored), Some(&latest), true);
            assert!(matches!(waits, Next::Wait(_)), "{waits:?}");
        }
        // The end of the tool an embedded run is for ends the run cleanly.
        assert_eq!(next(Happened::Closed, Some(&latest), true), Next::End(true));
        // A rebuild starts from the latest, or afresh if none or asked to. A refusal starts afresh.
        let rebuilt = |fresh| Happened::Rebuilt { fresh };
        assert_eq!(next(rebuilt(false), Some(&latest), true), from_latest);
        assert_eq!(next(rebuilt(false), None, true), Next::Start(None));
        assert_eq!(next(rebuilt(true), Some(&latest), true), Next::Start(None));
        assert_eq!(
            next(Happened::Refused, Some(&latest), true),
            Next::Start(None)
        );
    }

    /// A crash's outcome keeps its first errors and says what follows: the snapshot it restarts
    /// from and the play that's lost, or why the run waits.
    #[test]
    fn a_crash_is_an_outcome_with_its_errors_and_what_it_lost() {
        let panic = json!({"level": "ERROR", "code": gg_core::codes::LOG_PANIC.as_str(), "message": "boost 6 is too high",
                           "location": "src/main.rs:133:13"});
        let crashed = json!({
            "event": "crashed",
            "pid": 42,
            "status": 101,
            "log": "logs/game-42.jsonl",
            "errors": vec![panic.clone(); MOST_ERRORS + 2],
        });
        let latest = Snapshotted {
            unsaved: None,
            path: PathBuf::from("dogfood-1.snapshot"),
            ticks: 300,
            entities: 7,
            bytes: 4096,
        };
        let from = Next::Start(Some(latest));
        let outcome = ended_outcome(&crashed, &from, Some(Duration::from_millis(2400)));
        assert_eq!(
            outcome,
            json!({
                "event": "crashed",
                "pid": 42,
                "status": 101,
                "log": "logs/game-42.jsonl",
                "errors": vec![panic; MOST_ERRORS],
                "errors_more": 2,
                "restored": {"snapshot": "dogfood-1.snapshot", "ticks": 300, "lost_ms": 2400},
            })
        );
        let hung = json!({"event": "hung", "pid": 42, "frames": 9, "seconds": 10, "log": null,
                          "errors": [], "stacks": "hung-42.txt"});
        let waits = ended_outcome(
            &hung,
            &Next::Wait("it ended before its first snapshot"),
            None,
        );
        assert_eq!(
            waits,
            json!({"event": "hung", "pid": 42, "seconds": 10, "log": null, "errors": [],
                   "stacks": "hung-42.txt", "waits": "it ended before its first snapshot"})
        );
    }

    /// `--restore` flags from the initial command line are stripped after the first launch so
    /// `gg rebuild --fresh` and `Happened::Refused` start cleanly afresh without reloading a stale
    /// snapshot.
    #[test]
    fn strip_restore_removes_initial_restore_flags_for_fresh_and_refused_restarts() {
        let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            strip_restore(&to_vec(&[
                "--stopped",
                "--restore",
                "a.snapshot",
                "--vsync",
                "--restore=b.snapshot",
                "--restored",
                "--restore",
            ])),
            ["--stopped", "--vsync", "--restored"]
        );

        let dir = std::env::temp_dir().join(format!("gg-strip-restore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a directory");
        let run = run(
            &[
                "--stopped",
                "--restore",
                "stale.snapshot",
                "--restore=older.snapshot",
                "--vsync",
            ],
            5,
        );
        let mut supervisor = Supervisor {
            run: &run,
            args: run.args.clone(),
            restoring: None,
            exe: dir.join("gg-sandbox"),
            peers: vec![Peer {
                args: vec!["--supervised".to_owned()],
                copy: dir.join("gg-sandbox-running"),
                snapshot: dir.join("sandbox-1.snapshot"),
                latest: None,
            }],
            dir: dir.clone(),
            serves: true,
            restarts: true,
            served: true,
            scan_told: false,
            failed: None,
            patches: None,
            closed: None,
            told: None,
            crash: None,
            ended: Vec::new(),
        };
        let initial: Vec<String> = supervisor
            .peer_args(0, None)
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            initial,
            [
                "--stopped",
                "--restore",
                "stale.snapshot",
                "--restore=older.snapshot",
                "--vsync",
                "--supervised",
            ]
        );

        // After the first launch strips `--restore`, fresh rebuilds and refused-snapshot restarts
        // pass `from = None` and launch without any `--restore`.
        supervisor.args = strip_restore(&supervisor.args);
        let latest = Snapshotted {
            unsaved: None,
            path: dir.join("sandbox-1.snapshot"),
            ticks: 10,
            entities: 1,
            bytes: 10,
        };
        for happened in [Happened::Rebuilt { fresh: true }, Happened::Refused] {
            let Next::Start(from) = next(happened, Some(&latest), true) else {
                panic!("expected fresh Start");
            };
            assert!(from.is_none());
            let launched: Vec<String> = supervisor
                .peer_args(0, from.as_ref())
                .into_iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(launched, ["--stopped", "--vsync", "--supervised"]);
        }

        // A normal snapshot restart passes only the fresh snapshot's `--restore`.
        let rebuilt = Happened::Rebuilt { fresh: false };
        let Next::Start(from) = next(rebuilt, Some(&latest), true) else {
            panic!("expected snapshot Start");
        };
        let launched: Vec<String> = supervisor
            .peer_args(0, from.as_ref())
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            launched,
            [
                "--stopped",
                "--vsync",
                "--supervised",
                "--restore",
                latest.path.to_str().expect("UTF-8"),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
